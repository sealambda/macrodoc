// SPDX-License-Identifier: MPL-2.0

//! Lossless `PDF/A-3u -> PDF/A-2u` clean-share metadata scrubber (`hayro-syntax -> pdf-writer`).
//!
//! Strictly scoped to Macrodoc-generated scans (`origin = 'scan'`) in v1:
//! - Copies every reachable stream's raw compressed bytes verbatim (zero JBIG2 / JPEG / Flate recompression).
//! - Omits `/Info` and strips `/AF`, `/Names`, `/Metadata`, `/PieceInfo`, `/Thumb`, `/AA`,
//!   `/OpenAction`, `/Annots`, `/AcroForm`, `/Outlines`, `/StructTreeRoot`, and `/MarkInfo`.
//! - Writes a minimal `~310 B` predefined-only `PDF/A-2u` XMP packet (`pdfaid:part=2`,
//!   `pdfaid:conformance=U`, zero `CreateDate`/`ModifyDate`/`Producer`/`CreatorTool`/`dc:title`).
//! - Emits a fresh content-only `/ID` derived strictly from the scrubbed objects.
//! - Fails closed on encrypted or malformed PDFs.

use std::collections::{HashMap, VecDeque};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::Arc;

use hayro_syntax::object::{Array, Dict, MaybeRef, Name as HayroName, Object, ObjectIdentifier};
use hayro_syntax::{LoadPdfError, Pdf as HayroPdf};
use pdf_writer::{Finish, Name, Obj, Pdf as PdfWriter, Ref, Str};
use sha2::{Digest, Sha256};
use thiserror::Error;
use zeroize::Zeroizing;

use crate::pdf_import::MAX_IMPORT_PDF_BYTES;

const MINIMAL_PDFA_2U_XMP: &[u8] = concat!(
    "<?xpacket begin=\"\u{FEFF}\" id=\"W5M0MpCehiHzreSzNTczkc9d\"?>\n",
    "<x:xmpmeta xmlns:x=\"adobe:ns:meta/\">\n",
    " <rdf:RDF xmlns:rdf=\"http://www.w3.org/1999/02/22-rdf-syntax-ns#\">\n",
    "  <rdf:Description rdf:about=\"\" xmlns:pdfaid=\"http://www.aiim.org/pdfa/ns/id/\">\n",
    "   <pdfaid:part>2</pdfaid:part>\n",
    "   <pdfaid:conformance>U</pdfaid:conformance>\n",
    "  </rdf:Description>\n",
    " </rdf:RDF>\n",
    "</x:xmpmeta>\n",
    "<?xpacket end=\"w\"?>\n"
)
.as_bytes();

const KEPT_CATALOG_KEYS: &[&[u8]] = &[
    b"Type",
    b"Pages",
    b"OutputIntents",
    b"Lang",
    b"ViewerPreferences",
    b"PageLayout",
    b"PageMode",
];

const STRIPPED_PAGE_KEYS: &[&[u8]] = &[
    b"Metadata",
    b"PieceInfo",
    b"Thumb",
    b"AA",
    b"OpenAction",
    b"Annots",
    b"LastModified",
];

const STRIPPED_GENERIC_KEYS: &[&[u8]] = &[b"Metadata", b"PieceInfo"];

const MAX_SCRUB_DEPTH: usize = 64;
const MAX_SCRUB_OBJECTS: usize = 65_536;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PdfScrubMode {
    OriginalVerbatim,
    CleanShare2u,
}

#[derive(Debug, Error, PartialEq, Eq)]
pub enum PdfScrubError {
    #[error("PDF exceeds 64 MiB scrub ceiling ({0} bytes)")]
    FileTooLarge(usize),
    #[error("encrypted PDFs cannot be scrubbed")]
    EncryptedPdf,
    #[error("malformed or unsupported PDF structure: {0}")]
    MalformedPdf(String),
    #[error("PDF object graph exceeded safety limit")]
    GraphLimitExceeded,
}

struct ScrubState {
    next_id: i32,
    id_map: HashMap<ObjectIdentifier, Ref>,
    queue: VecDeque<ObjectIdentifier>,
    hasher: Sha256,
}

impl ScrubState {
    fn new(root_id: ObjectIdentifier) -> (Self, Ref, Ref) {
        let root_ref = Ref::new(1);
        let xmp_ref = Ref::new(2);
        let mut id_map = HashMap::new();
        id_map.insert(root_id, root_ref);
        let mut queue = VecDeque::new();
        queue.push_back(root_id);
        let state = Self {
            next_id: 3,
            id_map,
            queue,
            hasher: Sha256::new(),
        };
        (state, root_ref, xmp_ref)
    }

    fn intern(&mut self, id: ObjectIdentifier) -> Result<Ref, PdfScrubError> {
        if let Some(&existing) = self.id_map.get(&id) {
            return Ok(existing);
        }
        if self.id_map.len() >= MAX_SCRUB_OBJECTS {
            return Err(PdfScrubError::GraphLimitExceeded);
        }
        let r = Ref::new(self.next_id);
        self.next_id = self
            .next_id
            .checked_add(1)
            .ok_or(PdfScrubError::GraphLimitExceeded)?;
        self.id_map.insert(id, r);
        self.queue.push_back(id);
        Ok(r)
    }
}

fn is_page_dict(dict: &Dict<'_>) -> bool {
    dict.get::<HayroName<'_>>(b"Type")
        .is_some_and(|n| n.as_ref() == b"Page")
}

fn should_skip_dict_key(key: &[u8], is_root: bool, is_page: bool, is_stream: bool) -> bool {
    if is_root {
        return !KEPT_CATALOG_KEYS.contains(&key);
    }
    if is_stream && key == b"Length" {
        return true;
    }
    if is_page && STRIPPED_PAGE_KEYS.contains(&key) {
        return true;
    }
    STRIPPED_GENERIC_KEYS.contains(&key)
}

fn write_maybe_ref(
    obj: Obj<'_>,
    val: MaybeRef<Object<'_>>,
    state: &mut ScrubState,
    depth: usize,
) -> Result<(), PdfScrubError> {
    if depth >= MAX_SCRUB_DEPTH {
        return Err(PdfScrubError::GraphLimitExceeded);
    }
    match val {
        MaybeRef::Ref(r) => {
            let target_ref = state.intern(ObjectIdentifier::from(r))?;
            state.hasher.update(b"R");
            state.hasher.update(target_ref.get().to_le_bytes());
            obj.primitive(target_ref);
        }
        MaybeRef::NotRef(inner) => write_object(obj, inner, state, depth + 1)?,
    }
    Ok(())
}

fn write_number(obj: Obj<'_>, num: hayro_syntax::object::Number, state: &mut ScrubState) {
    let v = num.as_f64();
    if v.is_finite() && v.fract() == 0.0 && (f64::from(i32::MIN)..=f64::from(i32::MAX)).contains(&v)
    {
        let iv = v as i32;
        state.hasher.update(b"I");
        state.hasher.update(iv.to_le_bytes());
        obj.primitive(iv);
    } else {
        let fv = v as f32;
        state.hasher.update(b"F");
        state.hasher.update(fv.to_bits().to_le_bytes());
        obj.primitive(fv);
    }
}

fn write_array(
    obj: Obj<'_>,
    arr: Array<'_>,
    state: &mut ScrubState,
    depth: usize,
) -> Result<(), PdfScrubError> {
    state.hasher.update(b"[");
    let mut writer = obj.array();
    for item in arr.raw_iter() {
        write_maybe_ref(writer.push(), item, state, depth + 1)?;
    }
    writer.finish();
    state.hasher.update(b"]");
    Ok(())
}

fn write_dict_entries(
    dict_writer: &mut pdf_writer::Dict<'_>,
    dict: &Dict<'_>,
    state: &mut ScrubState,
    depth: usize,
    is_root: bool,
    is_stream: bool,
) -> Result<(), PdfScrubError> {
    let is_page = !is_root && !is_stream && is_page_dict(dict);
    let mut entries: Vec<(Vec<u8>, MaybeRef<Object<'_>>)> = Vec::new();
    for (k, v) in dict.entries() {
        let key_bytes = k.as_ref();
        if should_skip_dict_key(key_bytes, is_root, is_page, is_stream) {
            continue;
        }
        entries.push((key_bytes.to_vec(), v));
    }
    entries.sort_by(|a, b| a.0.cmp(&b.0));

    state.hasher.update(b"<<");
    for (k, v) in entries {
        state.hasher.update(b"/");
        state.hasher.update(&k);
        write_maybe_ref(dict_writer.insert(Name(&k)), v, state, depth + 1)?;
    }
    state.hasher.update(b">>");
    Ok(())
}

fn write_object(
    obj: Obj<'_>,
    val: Object<'_>,
    state: &mut ScrubState,
    depth: usize,
) -> Result<(), PdfScrubError> {
    if depth >= MAX_SCRUB_DEPTH {
        return Err(PdfScrubError::GraphLimitExceeded);
    }
    match val {
        Object::Null(_) => {
            state.hasher.update(b"null");
            obj.primitive(pdf_writer::Null);
        }
        Object::Boolean(b) => {
            state.hasher.update(if b {
                b"true".as_slice()
            } else {
                b"false".as_slice()
            });
            obj.primitive(b);
        }
        Object::Number(n) => write_number(obj, n, state),
        Object::String(s) => {
            let bytes = s.as_bytes();
            state.hasher.update(b"S");
            state.hasher.update((bytes.len() as u64).to_le_bytes());
            state.hasher.update(bytes);
            obj.primitive(Str(bytes));
        }
        Object::Name(n) => {
            let bytes = n.as_ref();
            state.hasher.update(b"N");
            state.hasher.update(bytes);
            obj.primitive(Name(bytes));
        }
        Object::Array(arr) => write_array(obj, arr, state, depth)?,
        Object::Dict(dict) => {
            let mut dw = obj.dict();
            write_dict_entries(&mut dw, &dict, state, depth, false, false)?;
            dw.finish();
        }
        Object::Stream(_) => {
            return Err(PdfScrubError::MalformedPdf(
                "unexpected inline stream inside object".to_owned(),
            ));
        }
    }
    Ok(())
}

fn raw_trailer_has_encrypt(pdf_bytes: &[u8]) -> bool {
    let tail_start = pdf_bytes.len().saturating_sub(65_536);
    let tail = &pdf_bytes[tail_start..];
    let Some(tr_rel) = tail.windows(7).rposition(|w| w == b"trailer") else {
        return false;
    };
    let trailer_slice = &tail[tr_rel..];
    let end_rel = trailer_slice
        .windows(9)
        .position(|w| w == b"startxref")
        .unwrap_or(trailer_slice.len());
    trailer_slice[..end_rel]
        .windows(8)
        .any(|w| w == b"/Encrypt")
}

/// Losslessly rewrites a Macrodoc-generated `PDF/A-3u` scan into a clean, metadata-free
/// `PDF/A-2u` file suitable for external OS sharing (`AGENTS.md §11`).
///
/// Never recompresses JBIG2, JPEG, or Flate image/content streams; copies raw stream bytes
/// verbatim, strips `/Info`, `/AF`, `/Names`, `/Metadata`, `/PieceInfo`, `/Thumb`, `/AA`,
/// `/OpenAction`, and `/Annots`, and stamps minimal `PDF/A-2u` XMP + fresh content-only `/ID`.
/// The parser's copy and the returned file are plaintext, so both are wiped on drop.
pub fn scrub_macrodoc_pdf_to_2u(pdf_bytes: &[u8]) -> Result<Zeroizing<Vec<u8>>, PdfScrubError> {
    if pdf_bytes.len() > MAX_IMPORT_PDF_BYTES {
        return Err(PdfScrubError::FileTooLarge(pdf_bytes.len()));
    }
    if raw_trailer_has_encrypt(pdf_bytes) {
        return Err(PdfScrubError::EncryptedPdf);
    }

    let data = Arc::new(Zeroizing::new(pdf_bytes.to_vec()));
    let parsed = match catch_unwind(AssertUnwindSafe(|| HayroPdf::new(Arc::clone(&data)))) {
        Ok(Ok(pdf)) => pdf,
        Ok(Err(LoadPdfError::Decryption(_))) => return Err(PdfScrubError::EncryptedPdf),
        Ok(Err(LoadPdfError::Invalid)) | Err(_) => {
            return Err(PdfScrubError::MalformedPdf(
                "failed to parse PDF".to_owned(),
            ));
        }
    };

    if parsed.pages().is_empty() {
        return Err(PdfScrubError::MalformedPdf("zero pages".to_owned()));
    }

    let root_id = parsed.xref().root_id();
    let (mut state, root_ref, xmp_ref) = ScrubState::new(root_id);
    // Room for the whole output, because a growing buffer leaves unwiped plaintext copies behind.
    let mut writer = PdfWriter::with_capacity(pdf_bytes.len() + 4096);
    writer.set_version(1, 7);

    // Reserve object 2 for minimal predefined-only PDF/A-2u XMP packet.
    {
        let mut xmp = writer.stream(xmp_ref, MINIMAL_PDFA_2U_XMP);
        xmp.pair(Name(b"Type"), Name(b"Metadata"));
        xmp.pair(Name(b"Subtype"), Name(b"XML"));
        xmp.finish();
    }
    state.hasher.update(MINIMAL_PDFA_2U_XMP);

    while let Some(src_id) = state.queue.pop_front() {
        let Some(&dst_ref) = state.id_map.get(&src_id) else {
            continue;
        };
        let Some(src_obj) = parsed.xref().get::<Object<'_>>(src_id) else {
            return Err(PdfScrubError::MalformedPdf(format!(
                "dangling indirect object {src_id:?}"
            )));
        };

        if src_id == root_id {
            let Object::Dict(cat_dict) = src_obj else {
                return Err(PdfScrubError::MalformedPdf(
                    "catalog root is not a dictionary".to_owned(),
                ));
            };
            let mut cat = writer.catalog(root_ref);
            write_dict_entries(&mut cat, &cat_dict, &mut state, 0, true, false)?;
            cat.insert(Name(b"Metadata")).primitive(xmp_ref);
            cat.finish();
            continue;
        }

        match src_obj {
            Object::Stream(stream) => {
                if stream.dict().contains_key(b"Encrypt") {
                    return Err(PdfScrubError::EncryptedPdf);
                }
                let raw = stream.raw_data();
                state.hasher.update(b"STREAM");
                state.hasher.update((raw.len() as u64).to_le_bytes());
                state.hasher.update(&raw);
                let mut sw = writer.stream(dst_ref, &raw);
                write_dict_entries(&mut sw, stream.dict(), &mut state, 0, false, true)?;
                sw.finish();
            }
            Object::Dict(dict) => {
                if dict.contains_key(b"Encrypt") {
                    return Err(PdfScrubError::EncryptedPdf);
                }
                let mut dw = writer.indirect(dst_ref).dict();
                write_dict_entries(&mut dw, &dict, &mut state, 0, false, false)?;
                dw.finish();
            }
            other => {
                write_object(writer.indirect(dst_ref), other, &mut state, 0)?;
            }
        }
    }

    let digest = state.hasher.finalize();
    let id_half = digest[..16].to_vec();
    writer.set_file_id((id_half.clone(), id_half));
    Ok(Zeroizing::new(writer.finish()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use macrodoc_imaging::{
        CaptureProfile, PdfAttachment, PdfAttachmentRelationship, PdfPageInput, PdfTextSpan,
        build_pdfa_3u_document_with_attachments,
    };

    fn collect_image_stream_hashes(pdf_bytes: &[u8]) -> Vec<[u8; 32]> {
        let parsed = HayroPdf::new(Arc::new(pdf_bytes.to_vec())).unwrap();
        let mut hashes = Vec::new();
        for obj in parsed.objects() {
            if let Object::Stream(s) = obj
                && s.dict()
                    .get::<HayroName<'_>>(b"Subtype")
                    .is_some_and(|n| n.as_ref() == b"Image")
            {
                let h: [u8; 32] = Sha256::digest(s.raw_data()).into();
                hashes.push(h);
            }
        }
        hashes.sort_unstable();
        hashes
    }

    fn assert_scrubbed_pdf_has_no_metadata_leaks(scrubbed: &[u8]) {
        let scrubbed_str = String::from_utf8_lossy(scrubbed);
        for forbidden in [
            "macrodoc.json",
            "01JSECRET999",
            "Private Medical Receipt",
            "Macrodoc",
            "CreateDate",
            "ModifyDate",
            "CreatorTool",
            "Producer",
            "/CreationDate",
            "/ModDate",
            "/Creator",
            "/Producer",
            "/Title",
            "/AF",
            "/EmbeddedFiles",
        ] {
            assert!(
                !scrubbed_str.contains(forbidden),
                "scrubbed PDF leaked forbidden token '{forbidden}'"
            );
        }
        // Trailer must omit the document `/Info` dictionary (`/OutputIntent` carries standard
        // `/Info (sRGB IEC61966-2.1)` required by ISO 19005-2, which is NOT a trailer `/Info` ref).
        let trailer_tail = scrubbed_str.rsplit("trailer").next().unwrap_or("");
        assert!(
            !trailer_tail.contains("/Info"),
            "scrubbed PDF trailer must omit /Info: {trailer_tail}"
        );
        assert!(scrubbed_str.contains("<pdfaid:part>2</pdfaid:part>"));
        assert!(scrubbed_str.contains("<pdfaid:conformance>U</pdfaid:conformance>"));
    }

    #[test]
    fn lossless_3u_to_2u_scrub_preserves_streams_pixels_strips_metadata_and_is_idempotent() {
        let (w, h) = (256u32, 256u32);
        let mut rgb = vec![248u8; (w * h * 3) as usize];
        let mut mask = vec![0u8; (w * h) as usize];
        for y in 40..120 {
            for x in 32..220 {
                if (x % 6) < 2 {
                    mask[(y * w + x) as usize] = 1;
                    let off = ((y * w + x) * 3) as usize;
                    rgb[off] = 15;
                    rgb[off + 1] = 15;
                    rgb[off + 2] = 18;
                }
            }
        }
        let page = PdfPageInput {
            width: w,
            height: h,
            dpi: 300,
            profile: CaptureProfile::ProfileAMrc,
            rgb8: rgb,
            mrc_mask: mask,
            max_bg_residual: 0.01,
            achromatic_fraction: 1.0,
            colored_text_present: false,
            text_spans: vec![PdfTextSpan {
                text: "Total 42.50 EUR 請求書".to_owned(),
                bbox_norm: [0.1, 0.15, 0.85, 0.25],
            }],
            fault_flip_jbig2_byte: None,
        };
        let att = PdfAttachment {
            filename: "macrodoc.json".to_owned(),
            mime_type: "application/json".to_owned(),
            description: "Macrodoc grounded capture metadata v1".to_owned(),
            relationship: PdfAttachmentRelationship::Supplement,
            bytes: br#"{"schema":"macrodoc.record.v1","secret_ulid":"01JSECRET999"}"#.to_vec(),
        };
        let orig = build_pdfa_3u_document_with_attachments(
            "Private Medical Receipt 01JSECRET999",
            std::slice::from_ref(&page),
            std::slice::from_ref(&att),
        )
        .unwrap();

        let scrubbed = scrub_macrodoc_pdf_to_2u(&orig).unwrap();
        let scrubbed_twice = scrub_macrodoc_pdf_to_2u(&scrubbed).unwrap();
        assert_eq!(scrubbed, scrubbed_twice, "scrubber must be idempotent");

        // Zero raw image stream recompression!
        assert_eq!(
            collect_image_stream_hashes(&orig),
            collect_image_stream_hashes(&scrubbed),
            "JBIG2/JPEG/Flate image streams must match bit-for-bit"
        );

        // Zero leaked metadata strings!
        assert_scrubbed_pdf_has_no_metadata_leaks(&scrubbed);

        // Pixel-exact visual parity via desktop hayro render.
        #[cfg(not(any(target_os = "ios", target_os = "android")))]
        {
            let p1 = HayroPdf::new(Arc::new(orig)).unwrap();
            let p2 = HayroPdf::new(Arc::new(scrubbed.clone())).unwrap();
            let r1 = hayro::render_pdf(
                &p1,
                1.0,
                hayro::hayro_interpret::InterpreterSettings::default(),
                &hayro::RenderSettings::default(),
                None,
            )
            .unwrap();
            let r2 = hayro::render_pdf(
                &p2,
                1.0,
                hayro::hayro_interpret::InterpreterSettings::default(),
                &hayro::RenderSettings::default(),
                None,
            )
            .unwrap();
            assert_eq!(r1.len(), 1);
            assert_eq!(r2.len(), 1);
            assert_eq!(r1[0].data_as_u8_slice(), r2[0].data_as_u8_slice());
        }

        // Strict veraPDF --flavour 2u validation whenever `verapdf` is installed in Nix devshell.
        if let Ok(out) = std::process::Command::new("verapdf")
            .arg("--version")
            .output()
            && out.status.success()
        {
            let tmp_pdf =
                std::env::temp_dir().join(format!("macrodoc_scrub_2u_{}.pdf", std::process::id()));
            std::fs::write(&tmp_pdf, &scrubbed).unwrap();
            let vp = std::process::Command::new("verapdf")
                .args(["--flavour", "2u"])
                .arg(&tmp_pdf)
                .output()
                .unwrap();
            std::fs::remove_file(&tmp_pdf).ok();
            let stdout = String::from_utf8_lossy(&vp.stdout);
            assert!(
                vp.status.success()
                    && stdout.contains("isCompliant=\"true\"")
                    && stdout.contains("failedRules=\"0\"")
                    && stdout.contains("failedChecks=\"0\""),
                "veraPDF 2u failed on scrubbed PDF:\n{stdout}"
            );
        }
    }

    #[test]
    fn scrubber_fails_closed_on_malformed_or_encrypted_input() {
        assert!(matches!(
            scrub_macrodoc_pdf_to_2u(b"not a pdf"),
            Err(PdfScrubError::MalformedPdf(_))
        ));
        let fake_enc = b"%PDF-1.7\n1 0 obj\n<< /Type /Catalog /Pages 2 0 R >>\nendobj\ntrailer\n<< /Root 1 0 R /Encrypt 3 0 R >>\nstartxref\n0\n%%EOF\n";
        assert_eq!(
            scrub_macrodoc_pdf_to_2u(fake_enc),
            Err(PdfScrubError::EncryptedPdf)
        );
    }
}
