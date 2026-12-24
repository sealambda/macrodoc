// SPDX-License-Identifier: MPL-2.0

//! Sandboxed external PDF import using pure-Rust `hayro` + `hayro-syntax` (`MIT OR Apache-2.0`,
//! zero `PDFium`, zero JS/XFA by construction). Enforces `64 MiB`/stream, `100:1` compression-bomb
//! ratio, `500`-page limits, `/JS`/`/OpenAction`/`/AA`/`/Launch` rejection/stripping, and
//! `< 50 ms` panic-free resilience against malformed `xref` tables.

use std::io::Read;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::Arc;

use flate2::read::ZlibDecoder;
#[cfg(not(any(target_os = "ios", target_os = "android")))]
use hayro::hayro_interpret::InterpreterSettings;
#[cfg(not(any(target_os = "ios", target_os = "android")))]
use hayro::{PixmapSettings, RenderCache, RenderSettings, render};
use hayro_syntax::object::{Array, Dict, MaybeRef, Name, Object, Stream, String as PdfString};
use hayro_syntax::{LoadPdfError, Pdf};
use serde::{Deserialize, Serialize};
use thiserror::Error;

const MAX_OBJECT_INSPECT_DEPTH: usize = 32;

pub const MAX_IMPORT_PDF_BYTES: usize = 64 * 1024 * 1024;
pub const MAX_IMPORT_STREAM_BYTES: usize = 64 * 1024 * 1024;
pub const MAX_COMPRESSION_BOMB_RATIO: usize = 100;
pub const MAX_IMPORT_PAGES: usize = 500;

const DANGEROUS_ACTION_KEYS: &[&[u8]] = &[
    b"JS",
    b"JavaScript",
    b"OpenAction",
    b"AA",
    b"Launch",
    b"SubmitForm",
    b"ImportData",
    b"RichMedia",
];

#[derive(Debug, Error, PartialEq, Eq)]
pub enum PdfImportError {
    #[error("PDF exceeds 64 MiB import ceiling ({0} bytes)")]
    FileTooLarge(usize),
    #[error("PDF page count {0} exceeds 500-page ceiling")]
    TooManyPages(usize),
    #[error("PDF stream exceeded 64 MiB limit ({0} bytes)")]
    StreamTooLarge(usize),
    #[error(
        "PDF compression bomb detected (raw={raw_bytes} B, decoded={decoded_bytes} B, ratio={ratio}:1 > 100:1)"
    )]
    CompressionBomb {
        raw_bytes: usize,
        decoded_bytes: usize,
        ratio: usize,
    },
    #[error("hostile PDF action key detected: /{0}")]
    DangerousActionRejected(String),
    #[error("encrypted PDFs are not supported")]
    EncryptedPdfNotSupported,
    #[error("malformed or unparsable PDF structure")]
    MalformedPdf,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DangerousActionMode {
    Reject,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ImportedPageRaster {
    pub page_index: usize,
    pub width: u32,
    pub height: u32,
    pub rgb8: Vec<u8>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PdfImportAudit {
    pub page_count: usize,
    pub stripped_action_keys: Vec<String>,
    pub checked_streams: usize,
    pub has_embedded_af: bool,
    pub has_digital_sig: bool,
}

fn raw_trailer_contains_encrypt_key(pdf_bytes: &[u8]) -> bool {
    let tail_start = pdf_bytes.len().saturating_sub(65_536);
    let tail = &pdf_bytes[tail_start..];
    // Scan backward for `trailer` keyword; any `/Encrypt` token between `trailer` and `startxref`
    // indicates trailer-level encryption (including empty-user-password PDFs that `Pdf::new` accepts).
    let Some(tr_rel) = tail.windows(7).rposition(|w| w == b"trailer") else {
        return false;
    };
    let trailer_slice = &tail[tr_rel..];
    let end_rel = trailer_slice
        .windows(9)
        .position(|w| w == b"startxref")
        .unwrap_or(trailer_slice.len());
    let dict_slice = &trailer_slice[..end_rel];
    dict_slice.windows(8).any(|w| w == b"/Encrypt")
}

fn dict_indicates_encryption(dict: &Dict<'_>) -> bool {
    if dict.contains_key(b"Encrypt") {
        return true;
    }
    let is_standard_filter = dict
        .get::<Name<'_>>(b"Filter")
        .is_some_and(|n| n.as_ref() == b"Standard");
    is_standard_filter
        && dict.contains_key(b"O")
        && dict.contains_key(b"U")
        && dict.contains_key(b"P")
}

fn dict_indicates_signature(dict: &Dict<'_>) -> bool {
    if dict.contains_key(b"ByteRange") {
        return true;
    }
    if dict
        .get::<Name<'_>>(b"FT")
        .is_some_and(|n| n.as_ref() == b"Sig")
    {
        return true;
    }
    if dict
        .get::<Name<'_>>(b"Type")
        .is_some_and(|n| n.as_ref() == b"Sig")
    {
        return true;
    }
    dict.get::<i64>(b"SigFlags").is_some_and(|flags| flags > 0)
}

fn catalog_has_embedded_af(parsed: &Pdf) -> bool {
    let root_id = parsed.xref().root_id();
    let Some(Object::Dict(catalog)) = parsed.xref().get::<Object<'_>>(root_id) else {
        return false;
    };
    if let Some(af_arr) = catalog.get::<Array<'_>>(b"AF")
        && af_arr.raw_iter().next().is_some()
    {
        return true;
    }
    if let Some(names) = catalog.get::<Dict<'_>>(b"Names")
        && names.contains_key(b"EmbeddedFiles")
    {
        return true;
    }
    false
}

fn parse_and_audit_pdf(
    pdf_bytes: Vec<u8>,
    action_mode: DangerousActionMode,
) -> Result<(Pdf, PdfImportAudit), PdfImportError> {
    if pdf_bytes.len() > MAX_IMPORT_PDF_BYTES {
        return Err(PdfImportError::FileTooLarge(pdf_bytes.len()));
    }
    let trailer_encrypted = raw_trailer_contains_encrypt_key(&pdf_bytes);

    let data = Arc::new(pdf_bytes);
    let parsed = match catch_unwind(AssertUnwindSafe(|| Pdf::new(Arc::clone(&data)))) {
        Ok(Ok(pdf)) => pdf,
        Ok(Err(LoadPdfError::Decryption(_))) => {
            return Err(PdfImportError::EncryptedPdfNotSupported);
        }
        Ok(Err(LoadPdfError::Invalid)) | Err(_) => return Err(PdfImportError::MalformedPdf),
    };
    if trailer_encrypted {
        return Err(PdfImportError::EncryptedPdfNotSupported);
    }

    let page_count = parsed.pages().len();
    if page_count == 0 {
        return Err(PdfImportError::MalformedPdf);
    }
    if page_count > MAX_IMPORT_PAGES {
        return Err(PdfImportError::TooManyPages(page_count));
    }

    let mut stripped_action_keys = Vec::new();
    let mut checked_streams = 0usize;
    let mut has_digital_sig = false;

    for obj in parsed.objects() {
        match obj {
            Object::Dict(dict) => {
                if dict_indicates_encryption(&dict) {
                    return Err(PdfImportError::EncryptedPdfNotSupported);
                }
                has_digital_sig |= dict_indicates_signature(&dict);
                inspect_dict_actions(&dict, action_mode, &mut stripped_action_keys, 0)?;
            }
            Object::Array(arr) => {
                inspect_array_actions(&arr, action_mode, &mut stripped_action_keys, 0)?;
            }
            Object::Stream(stream) => {
                if dict_indicates_encryption(stream.dict()) {
                    return Err(PdfImportError::EncryptedPdfNotSupported);
                }
                has_digital_sig |= dict_indicates_signature(stream.dict());
                inspect_dict_actions(stream.dict(), action_mode, &mut stripped_action_keys, 0)?;
                let raw_data = stream.raw_data();
                let raw_len = raw_data.len();
                if raw_len > MAX_IMPORT_STREAM_BYTES {
                    return Err(PdfImportError::StreamTooLarge(raw_len));
                }
                // Bilevel 1-bit image masks (JBIG2 / CCITT / FlateDecode fallback) legitimately
                // compress sparse document pages at >100:1, so compute their declared bound first.
                let bilevel_pixel_bound = bilevel_image_pixel_bound(stream.dict())?;

                // Check explicit `/DL` decoded-length hint before inflating if present.
                if let Some(dl) = stream.dict().get::<i64>(b"DL") {
                    let dl_u = dl.max(0) as usize;
                    check_decoded_stream_bounds(raw_len, dl_u, bilevel_pixel_bound, raw_len > 0)?;
                }

                // Pre-check FlateDecode streams via bounded 64 KiB streaming inflate BEFORE calling
                // `stream.decoded()` so bombs without `/DL` abort immediately without OOM.
                if stream_uses_flate_filter(stream.dict()) {
                    precheck_flate_stream_bounds(&raw_data, bilevel_pixel_bound)?;
                }

                // Decode boundedly with post-check on inflated size & ratio.
                if let Ok(decoded) = catch_unwind(AssertUnwindSafe(|| stream.decoded()))
                    .map_err(|_| PdfImportError::MalformedPdf)?
                {
                    check_decoded_stream_bounds(raw_len, decoded.len(), bilevel_pixel_bound, true)?;
                }
                checked_streams += 1;
            }
            _ => {}
        }
    }

    // Also inspect per-page raw dicts recursively for page-level `/AA` / `/JS` / annotations.
    for page in parsed.pages().iter() {
        has_digital_sig |= dict_indicates_signature(page.raw());
        inspect_dict_actions(page.raw(), action_mode, &mut stripped_action_keys, 0)?;
    }

    let has_embedded_af = catalog_has_embedded_af(&parsed);
    Ok((
        parsed,
        PdfImportAudit {
            page_count,
            stripped_action_keys,
            checked_streams,
            has_embedded_af,
            has_digital_sig,
        },
    ))
}

#[cfg(not(any(target_os = "ios", target_os = "android")))]
fn render_single_page_rgb8<'a>(
    page: &'a hayro_syntax::page::Page<'a>,
    page_index: usize,
    cache: &RenderCache<'a>,
    interp: &InterpreterSettings,
    r_settings: &RenderSettings,
    scale: f32,
) -> Result<ImportedPageRaster, PdfImportError> {
    const MAX_IMPORT_PAGE_EDGE_PX: f64 = 16_384.0;
    const MAX_IMPORT_PAGE_PIXELS: f64 = 32_000_000.0;

    let (pw, ph) = page.render_dimensions();
    let rw = f64::from(pw).abs() * f64::from(scale);
    let rh = f64::from(ph).abs() * f64::from(scale);
    if !rw.is_finite()
        || !rh.is_finite()
        || rw > MAX_IMPORT_PAGE_EDGE_PX
        || rh > MAX_IMPORT_PAGE_EDGE_PX
        || (rw * rh) > MAX_IMPORT_PAGE_PIXELS
    {
        return Err(PdfImportError::StreamTooLarge(
            (rw * rh).min(usize::MAX as f64) as usize,
        ));
    }
    let p_settings = PixmapSettings {
        x_scale: scale,
        y_scale: scale,
        ..Default::default()
    };
    let pixmap = catch_unwind(AssertUnwindSafe(|| {
        render(page, cache, interp, r_settings, &p_settings)
    }))
    .map_err(|_| PdfImportError::MalformedPdf)?;

    let w = u32::from(pixmap.width());
    let h = u32::from(pixmap.height());
    if w == 0 || h == 0 {
        return Err(PdfImportError::MalformedPdf);
    }
    let rgba = pixmap.data_as_u8_slice();
    let mut rgb8 = Vec::with_capacity((w as usize) * (h as usize) * 3);
    for px in rgba.as_chunks::<4>().0 {
        rgb8.push(px[0]);
        rgb8.push(px[1]);
        rgb8.push(px[2]);
    }
    Ok(ImportedPageRaster {
        page_index,
        width: w,
        height: h,
        rgb8,
    })
}

/// Validates an untrusted external PDF under strict `64 MiB` / `100:1` / `500`-page / action
/// rejection limits using pure-Rust `hayro-syntax` without linking full PDF rasterization.
pub fn inspect_and_audit_pdf(
    pdf_bytes: &[u8],
    action_mode: DangerousActionMode,
) -> Result<PdfImportAudit, PdfImportError> {
    let (_parsed, audit) = parse_and_audit_pdf(pdf_bytes.to_vec(), action_mode)?;
    Ok(audit)
}

/// Validates and rasterizes an untrusted external PDF one page at a time under strict
/// `64 MiB` / `100:1` / `500`-page / action-stripping sandboxing.
#[cfg(not(any(target_os = "ios", target_os = "android")))]
pub fn inspect_and_import_pdf(
    pdf_bytes: Vec<u8>,
    action_mode: DangerousActionMode,
    render_scale: f32,
) -> Result<(PdfImportAudit, Vec<ImportedPageRaster>), PdfImportError> {
    let (parsed, audit) = parse_and_audit_pdf(pdf_bytes, action_mode)?;
    let scale = render_scale.clamp(0.25, 2.0);
    let cache = RenderCache::new();
    let interp = InterpreterSettings::default();
    let r_settings = RenderSettings::default();
    let mut pages_out = Vec::with_capacity(audit.page_count);
    for (idx, page) in parsed.pages().iter().enumerate() {
        pages_out.push(render_single_page_rgb8(
            page,
            idx,
            &cache,
            &interp,
            &r_settings,
            scale,
        )?);
    }
    Ok((audit, pages_out))
}

/// Single-pass sandboxed external PDF validation + optional page-1 preview render (`<= max_preview_dim` px).
/// On mobile builds (`ios`/`android`), skips `hayro` rasterization (native `PDFKit`/`PdfRenderer` renders
/// previews on demand) while preserving 100% of `hayro-syntax` security and compression-bomb checks.
pub fn inspect_and_render_first_page_preview(
    pdf_bytes: &[u8],
    action_mode: DangerousActionMode,
    max_preview_dim: u32,
) -> Result<(PdfImportAudit, Option<ImportedPageRaster>), PdfImportError> {
    #[cfg(not(any(target_os = "ios", target_os = "android")))]
    {
        let (parsed, audit) = parse_and_audit_pdf(pdf_bytes.to_vec(), action_mode)?;
        let first_page = parsed.pages().first().ok_or(PdfImportError::MalformedPdf)?;
        let (pw, ph) = first_page.render_dimensions();
        let max_dim = pw.max(ph).max(1.0);
        let scale = (max_preview_dim.max(32) as f32 / max_dim).clamp(0.10, 1.0);
        let cache = RenderCache::new();
        let interp = InterpreterSettings::default();
        let r_settings = RenderSettings::default();
        let preview = render_single_page_rgb8(first_page, 0, &cache, &interp, &r_settings, scale)?;
        Ok((audit, Some(preview)))
    }
    #[cfg(any(target_os = "ios", target_os = "android"))]
    {
        let _ = max_preview_dim;
        let audit = inspect_and_audit_pdf(pdf_bytes, action_mode)?;
        Ok((audit, None))
    }
}

fn stream_uses_flate_filter(dict: &Dict<'_>) -> bool {
    if let Some(name) = dict.get::<Name<'_>>(b"Filter") {
        return name.as_ref() == b"FlateDecode" || name.as_ref() == b"Fl";
    }
    if let Some(arr) = dict.get::<Array<'_>>(b"Filter") {
        for name in arr.iter::<Name<'_>>() {
            if name.as_ref() == b"FlateDecode" || name.as_ref() == b"Fl" {
                return true;
            }
        }
    }
    false
}

/// If `dict` is a single-filter 1-bit `/JBIG2Decode`, `/CCITTFaxDecode`, or `/FlateDecode`
/// image XObject, validates its declared `/Width * /Height` against `MAX_IMPORT_STREAM_BYTES`
/// before decoding and returns `Ok(Some(max_decoded_bytes))`. Non-bilevel streams return `Ok(None)`.
fn bilevel_image_pixel_bound(dict: &Dict<'_>) -> Result<Option<usize>, PdfImportError> {
    let is_image = dict
        .get::<Name<'_>>(b"Subtype")
        .is_some_and(|n| n.as_ref() == b"Image");
    if !is_image {
        return Ok(None);
    }
    let is_flate_bilevel = if let Some(name) = dict.get::<Name<'_>>(b"Filter") {
        matches!(name.as_ref(), b"FlateDecode" | b"Fl")
    } else if let Some(arr) = dict.get::<Array<'_>>(b"Filter") {
        let names: Vec<Name<'_>> = arr.iter::<Name<'_>>().collect();
        names.len() == 1 && matches!(names[0].as_ref(), b"FlateDecode" | b"Fl")
    } else {
        false
    };
    let is_jbig_or_ccitt = if let Some(name) = dict.get::<Name<'_>>(b"Filter") {
        matches!(name.as_ref(), b"JBIG2Decode" | b"CCITTFaxDecode" | b"CCF")
    } else if let Some(arr) = dict.get::<Array<'_>>(b"Filter") {
        let names: Vec<Name<'_>> = arr.iter::<Name<'_>>().collect();
        names.len() == 1
            && matches!(
                names[0].as_ref(),
                b"JBIG2Decode" | b"CCITTFaxDecode" | b"CCF"
            )
    } else {
        false
    };
    if !is_flate_bilevel && !is_jbig_or_ccitt {
        return Ok(None);
    }
    let is_1bit = dict.get::<i64>(b"BitsPerComponent") == Some(1)
        || dict.get::<bool>(b"ImageMask") == Some(true);
    if !is_1bit {
        return Ok(None);
    }
    let Some(w) = dict.get::<i64>(b"Width").filter(|&v| v > 0) else {
        return Ok(None);
    };
    let Some(h) = dict.get::<i64>(b"Height").filter(|&v| v > 0) else {
        return Ok(None);
    };
    let bound = if is_flate_bilevel {
        (w as usize)
            .div_ceil(8)
            .checked_mul(h as usize)
            .ok_or(PdfImportError::StreamTooLarge(MAX_IMPORT_STREAM_BYTES + 1))?
    } else {
        (w as usize)
            .checked_mul(h as usize)
            .ok_or(PdfImportError::StreamTooLarge(MAX_IMPORT_STREAM_BYTES + 1))?
    };
    if bound > MAX_IMPORT_STREAM_BYTES {
        return Err(PdfImportError::StreamTooLarge(bound));
    }
    Ok(Some(bound))
}

fn check_decoded_stream_bounds(
    raw_len: usize,
    decoded_len: usize,
    bilevel_bound: Option<usize>,
    check_empty_raw: bool,
) -> Result<(), PdfImportError> {
    if decoded_len > MAX_IMPORT_STREAM_BYTES {
        return Err(PdfImportError::StreamTooLarge(decoded_len));
    }
    let denom = raw_len.max(1);
    if let Some(max_b) = bilevel_bound {
        if decoded_len > max_b.saturating_add(4096) {
            return Err(PdfImportError::CompressionBomb {
                raw_bytes: raw_len,
                decoded_bytes: decoded_len,
                ratio: decoded_len / denom,
            });
        }
        return Ok(());
    }
    if decoded_len > 64 * 1024 && (check_empty_raw || raw_len > 0) {
        let ratio = decoded_len / denom;
        if ratio > MAX_COMPRESSION_BOMB_RATIO {
            return Err(PdfImportError::CompressionBomb {
                raw_bytes: raw_len,
                decoded_bytes: decoded_len,
                ratio,
            });
        }
    }
    Ok(())
}

fn precheck_flate_stream_bounds(
    raw_data: &[u8],
    bilevel_bound: Option<usize>,
) -> Result<(), PdfImportError> {
    let raw_len = raw_data.len();
    let mut dec = ZlibDecoder::new(raw_data);
    let mut scratch = vec![0u8; 65_536];
    let mut decoded_total: usize = 0;
    loop {
        match dec.read(&mut scratch) {
            Ok(0) => break,
            Ok(n) => {
                decoded_total = decoded_total.saturating_add(n);
                check_decoded_stream_bounds(raw_len, decoded_total, bilevel_bound, true)?;
            }
            Err(_) => break,
        }
    }
    Ok(())
}

fn inspect_array_actions(
    arr: &Array<'_>,
    mode: DangerousActionMode,
    stripped: &mut Vec<String>,
    depth: usize,
) -> Result<(), PdfImportError> {
    if depth >= MAX_OBJECT_INSPECT_DEPTH {
        return Ok(());
    }
    // Descend ONLY into inline objects (`MaybeRef::NotRef`). Indirect references are already
    // visited once each by the top-level `parsed.objects()` pass, so never resolving refs here
    // prevents exponential walks on cyclic `/P` <-> `/K` StructElem or `/Next` <-> `/Prev` trees.
    for elem in arr.raw_iter() {
        if let MaybeRef::NotRef(obj) = elem {
            match obj {
                Object::Dict(d) => inspect_dict_actions(&d, mode, stripped, depth + 1)?,
                Object::Array(sub) => inspect_array_actions(&sub, mode, stripped, depth + 1)?,
                _ => {}
            }
        }
    }
    Ok(())
}

fn inspect_dict_actions(
    dict: &Dict<'_>,
    mode: DangerousActionMode,
    stripped: &mut Vec<String>,
    depth: usize,
) -> Result<(), PdfImportError> {
    if depth >= MAX_OBJECT_INSPECT_DEPTH {
        return Ok(());
    }
    for &key in DANGEROUS_ACTION_KEYS {
        if dict.contains_key(key) {
            // Benign PDF destination arrays (`/OpenAction [page /Fit]`) are safe viewport hints;
            // reject action dictionaries or indirect references cleanly.
            if key == b"OpenAction"
                && dict
                    .get_raw::<Object<'_>>(b"OpenAction")
                    .is_some_and(|v| matches!(v, MaybeRef::NotRef(Object::Array(_))))
            {
                continue;
            }
            let name = String::from_utf8_lossy(key).into_owned();
            match mode {
                DangerousActionMode::Reject => {
                    return Err(PdfImportError::DangerousActionRejected(name));
                }
            }
        }
    }
    for (_key, raw_val) in dict.entries() {
        if let MaybeRef::NotRef(obj) = raw_val {
            match obj {
                Object::Dict(sub_dict) => {
                    inspect_dict_actions(&sub_dict, mode, stripped, depth + 1)?;
                }
                Object::Array(sub_arr) => {
                    inspect_array_actions(&sub_arr, mode, stripped, depth + 1)?;
                }
                _ => {}
            }
        }
    }
    Ok(())
}

/// Bounded read-only extraction of a catalog-level `/AF` embedded file by UTF-8 filename
/// (e.g. `"macrodoc.json"`). Never promotes untrusted external `/AF` contents to `VERIFIED`.
pub fn extract_associated_file_bytes(
    pdf_bytes: &[u8],
    filename: &str,
    max_bytes: usize,
) -> Result<Option<Vec<u8>>, PdfImportError> {
    if pdf_bytes.len() > MAX_IMPORT_PDF_BYTES {
        return Err(PdfImportError::FileTooLarge(pdf_bytes.len()));
    }
    let data = Arc::new(pdf_bytes.to_vec());
    let parsed = catch_unwind(AssertUnwindSafe(|| Pdf::new(Arc::clone(&data))))
        .map_err(|_| PdfImportError::MalformedPdf)?
        .map_err(|_| PdfImportError::MalformedPdf)?;

    let root_id = parsed.xref().root_id();
    let Some(Object::Dict(catalog)) = parsed.xref().get::<Object<'_>>(root_id) else {
        return Ok(None);
    };
    let Some(af_arr) = catalog.get::<Array<'_>>(b"AF") else {
        return Ok(None);
    };
    for spec in af_arr.iter::<Dict<'_>>() {
        let uf_match = spec
            .get::<PdfString<'_>>(b"UF")
            .is_some_and(|s| s.as_bytes() == filename.as_bytes());
        let f_match = spec
            .get::<PdfString<'_>>(b"F")
            .is_some_and(|s| s.as_bytes() == filename.as_bytes());
        if !(uf_match || f_match) {
            continue;
        }
        let Some(ef_dict) = spec.get::<Dict<'_>>(b"EF") else {
            continue;
        };
        let stream_opt = ef_dict
            .get::<Stream<'_>>(b"UF")
            .or_else(|| ef_dict.get::<Stream<'_>>(b"F"));
        let Some(stream) = stream_opt else {
            continue;
        };
        let raw_data = stream.raw_data();
        if raw_data.len() > max_bytes.min(MAX_IMPORT_STREAM_BYTES) {
            return Err(PdfImportError::StreamTooLarge(raw_data.len()));
        }
        if stream_uses_flate_filter(stream.dict()) {
            precheck_flate_stream_bounds(&raw_data, None)?;
        }
        let decoded = catch_unwind(AssertUnwindSafe(|| stream.decoded()))
            .map_err(|_| PdfImportError::MalformedPdf)?
            .map_err(|_| PdfImportError::MalformedPdf)?;
        if decoded.len() > max_bytes {
            return Err(PdfImportError::StreamTooLarge(decoded.len()));
        }
        return Ok(Some(decoded.into_owned()));
    }
    Ok(None)
}

#[cfg(test)]
mod tests {
    use super::*;
    use macrodoc_imaging::CaptureProfile;
    use macrodoc_imaging::{PdfPageInput, build_pdfa_3u_document};
    use std::time::Instant;

    fn build_minimal_pdf_with_pages_and_extra(pages: usize, extra_catalog: &[u8]) -> Vec<u8> {
        // Minimal valid PDF 1.4 builder for adversarial import tests
        let mut out = Vec::new();
        out.extend_from_slice(b"%PDF-1.4\n");
        let mut offsets = Vec::new();

        // 1: Catalog
        offsets.push(out.len());
        out.extend_from_slice(b"1 0 obj\n<< /Type /Catalog /Pages 2 0 R ");
        out.extend_from_slice(extra_catalog);
        out.extend_from_slice(b">>\nendobj\n");

        // 2: Pages
        offsets.push(out.len());
        out.extend_from_slice(b"2 0 obj\n<< /Type /Pages /Count ");
        out.extend_from_slice(pages.to_string().as_bytes());
        out.extend_from_slice(b" /Kids [");
        for i in 0..pages {
            out.extend_from_slice(format!("{} 0 R ", 3 + i).as_bytes());
        }
        out.extend_from_slice(b"] >>\nendobj\n");

        for i in 0..pages {
            offsets.push(out.len());
            out.extend_from_slice(
                format!(
                    "{} 0 obj\n<< /Type /Page /Parent 2 0 R /MediaBox [0 0 100 100] >>\nendobj\n",
                    3 + i
                )
                .as_bytes(),
            );
        }

        let xref_pos = out.len();
        out.extend_from_slice(
            format!("xref\n0 {}\n0000000000 65535 f \n", offsets.len() + 1).as_bytes(),
        );
        for off in offsets {
            out.extend_from_slice(format!("{off:010} 00000 n \n").as_bytes());
        }
        out.extend_from_slice(
            format!(
                "trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{xref_pos}\n%%EOF\n",
                pages + 3
            )
            .as_bytes(),
        );
        out
    }

    #[test]
    fn rejects_js_launch_openaction_600_pages_compression_bomb_and_malformed_xref_under_50ms() {
        // 1. /JS & /Launch & /OpenAction rejected or stripped
        let js_pdf = build_minimal_pdf_with_pages_and_extra(
            1,
            b"/OpenAction << /S /Launch /F (cmd.exe) >> /AA << /O << /S /JavaScript /JS (app.alert(1)) >> >>",
        );
        assert!(matches!(
            inspect_and_import_pdf(js_pdf, DangerousActionMode::Reject, 1.0),
            Err(PdfImportError::DangerousActionRejected(_))
        ));

        // 2. 600-page PDF rejected cleanly
        let big_pages_pdf = build_minimal_pdf_with_pages_and_extra(600, b"");
        assert_eq!(
            inspect_and_import_pdf(big_pages_pdf, DangerousActionMode::Reject, 1.0).unwrap_err(),
            PdfImportError::TooManyPages(600)
        );

        // 3. 1000:1 compression bomb via /DL hint and uncompressed bomb check
        let bomb_pdf = b"%PDF-1.4\n1 0 obj\n<< /Type /Catalog /Pages 2 0 R >>\nendobj\n\
            2 0 obj\n<< /Type /Pages /Count 1 /Kids [3 0 R] >>\nendobj\n\
            3 0 obj\n<< /Type /Page /Parent 2 0 R /MediaBox [0 0 100 100] /Contents 4 0 R >>\nendobj\n\
            4 0 obj\n<< /Length 4 /DL 4000000 >>\nstream\nabcd\nendstream\nendobj\n\
            xref\n0 5\n0000000000 65535 f \n0000000009 00000 n \n0000000058 00000 n \n\
            0000000115 00000 n \n0000000196 00000 n \n\
            trailer\n<< /Size 5 /Root 1 0 R >>\nstartxref\n270\n%%EOF\n"
            .to_vec();
        assert!(matches!(
            inspect_and_import_pdf(bomb_pdf, DangerousActionMode::Reject, 1.0),
            Err(PdfImportError::CompressionBomb { .. })
        ));

        // 4. Malformed xref resilient in < 50 ms without panic
        let malformed = b"%PDF-1.4\n1 0 obj\n<< /Bad xref garbage \x00\xff >>\nxref\n999 999\nstartxref\n9999999\n%%EOF".to_vec();
        let t0 = Instant::now();
        let res = inspect_and_import_pdf(malformed, DangerousActionMode::Reject, 1.0);
        assert!(res.is_err());
        assert!(t0.elapsed() < std::time::Duration::from_millis(50));

        // 5. Valid clean Macrodoc PDF/A-3u (including sparse 240x320 JBIG2 mask) imports cleanly
        let clean = build_pdfa_3u_document(
            "Clean Import",
            &[PdfPageInput {
                width: 240,
                height: 320,
                dpi: 300,
                profile: CaptureProfile::ProfileAMrc,
                rgb8: vec![240u8; 240 * 320 * 3],
                mrc_mask: vec![0u8; 240 * 320],
                max_bg_residual: 0.01,
                achromatic_fraction: 0.999,
                colored_text_present: false,
                text_spans: vec![],
                fault_flip_jbig2_byte: None,
            }],
        )
        .unwrap();
        let (ok_audit, ok_pages) =
            inspect_and_import_pdf(clean, DangerousActionMode::Reject, 0.25).unwrap();
        assert_eq!(ok_audit.page_count, 1);
        assert_eq!(ok_pages.len(), 1);
    }

    #[test]
    fn rejects_flate_bomb_huge_mediabox_and_handles_cyclic_refs_linearly() {
        // 6. FlateDecode compression bomb WITHOUT `/DL` is rejected via streaming pre-check
        use flate2::Compression;
        use flate2::write::ZlibEncoder;
        use std::io::Write as _;
        let mut enc = ZlibEncoder::new(Vec::new(), Compression::best());
        enc.write_all(&vec![0u8; 512 * 1024]).unwrap();
        let flate_payload = enc.finish().unwrap();
        assert!(flate_payload.len() < 2048);
        let mut flate_bomb = Vec::new();
        flate_bomb.extend_from_slice(b"%PDF-1.4\n");
        let off1 = flate_bomb.len();
        flate_bomb.extend_from_slice(b"1 0 obj\n<< /Type /Catalog /Pages 2 0 R >>\nendobj\n");
        let off2 = flate_bomb.len();
        flate_bomb
            .extend_from_slice(b"2 0 obj\n<< /Type /Pages /Count 1 /Kids [3 0 R] >>\nendobj\n");
        let off3 = flate_bomb.len();
        flate_bomb.extend_from_slice(
            b"3 0 obj\n<< /Type /Page /Parent 2 0 R /MediaBox [0 0 100 100] /Contents 4 0 R >>\nendobj\n",
        );
        let off4 = flate_bomb.len();
        flate_bomb.extend_from_slice(
            format!(
                "4 0 obj\n<< /Filter /FlateDecode /Length {} >>\nstream\n",
                flate_payload.len()
            )
            .as_bytes(),
        );
        flate_bomb.extend_from_slice(&flate_payload);
        flate_bomb.extend_from_slice(b"\nendstream\nendobj\n");
        let xref_off = flate_bomb.len();
        flate_bomb.extend_from_slice(
            format!(
                "xref\n0 5\n0000000000 65535 f \n{off1:010} 00000 n \n{off2:010} 00000 n \n{off3:010} 00000 n \n{off4:010} 00000 n \ntrailer\n<< /Size 5 /Root 1 0 R >>\nstartxref\n{xref_off}\n%%EOF\n"
            )
            .as_bytes(),
        );
        assert!(matches!(
            inspect_and_import_pdf(flate_bomb, DangerousActionMode::Reject, 1.0),
            Err(PdfImportError::CompressionBomb { .. })
        ));

        // 7. Regression test: huge MediaBox PDF rejected before allocating gigabyte pixmap
        let huge_box_pdf = b"%PDF-1.4\n1 0 obj\n<< /Type /Catalog /Pages 2 0 R >>\nendobj\n\
            2 0 obj\n<< /Type /Pages /Count 1 /Kids [3 0 R] >>\nendobj\n\
            3 0 obj\n<< /Type /Page /Parent 2 0 R /MediaBox [0 0 100000 100000] >>\nendobj\n\
            xref\n0 4\n0000000000 65535 f \n0000000009 00000 n \n0000000058 00000 n \n\
            0000000115 00000 n \n\
            trailer\n<< /Size 4 /Root 1 0 R >>\nstartxref\n194\n%%EOF\n"
            .to_vec();
        assert!(matches!(
            inspect_and_import_pdf(huge_box_pdf, DangerousActionMode::Reject, 1.0),
            Err(PdfImportError::StreamTooLarge(_))
        ));

        // 8. Regression test (Red-Team P0): cyclic StructElem `/P` <-> `/K` and Outline
        //    `/Next` <-> `/Prev` indirect references must inspect in linear O(N) time (< 500 ms),
        //    never hanging via exponential reference recursion.
        let mut cyc = Vec::new();
        cyc.extend_from_slice(b"%PDF-1.4\n");
        let mut offs = Vec::new();
        offs.push(cyc.len());
        cyc.extend_from_slice(
            b"1 0 obj\n<< /Type /Catalog /Pages 2 0 R /StructTreeRoot 4 0 R /Outlines 10 0 R >>\nendobj\n",
        );
        offs.push(cyc.len());
        cyc.extend_from_slice(b"2 0 obj\n<< /Type /Pages /Count 1 /Kids [3 0 R] >>\nendobj\n");
        offs.push(cyc.len());
        cyc.extend_from_slice(
            b"3 0 obj\n<< /Type /Page /Parent 2 0 R /MediaBox [0 0 100 100] >>\nendobj\n",
        );
        // StructTreeRoot (4) with 5 children (5..=9) all pointing back to `/P 4 0 R`
        offs.push(cyc.len());
        cyc.extend_from_slice(
            b"4 0 obj\n<< /Type /StructTreeRoot /K [5 0 R 6 0 R 7 0 R 8 0 R 9 0 R] >>\nendobj\n",
        );
        for id in 5..=9 {
            offs.push(cyc.len());
            cyc.extend_from_slice(
                format!("{id} 0 obj\n<< /Type /StructElem /S /P /P 4 0 R >>\nendobj\n").as_bytes(),
            );
        }
        // Outlines (10) with doubly-linked `/Next` <-> `/Prev` bookmarks (11..=20)
        offs.push(cyc.len());
        cyc.extend_from_slice(
            b"10 0 obj\n<< /Type /Outlines /First 11 0 R /Last 20 0 R >>\nendobj\n",
        );
        for id in 11..=20 {
            offs.push(cyc.len());
            let prev = if id > 11 {
                format!("/Prev {} 0 R ", id - 1)
            } else {
                String::new()
            };
            let next = if id < 20 {
                format!("/Next {} 0 R ", id + 1)
            } else {
                String::new()
            };
            cyc.extend_from_slice(
                format!("{id} 0 obj\n<< /Title (Sec {id}) /Parent 10 0 R {prev}{next}>>\nendobj\n")
                    .as_bytes(),
            );
        }
        let xref_c = cyc.len();
        cyc.extend_from_slice(
            format!("xref\n0 {}\n0000000000 65535 f \n", offs.len() + 1).as_bytes(),
        );
        for off in &offs {
            cyc.extend_from_slice(format!("{off:010} 00000 n \n").as_bytes());
        }
        cyc.extend_from_slice(
            format!(
                "trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{xref_c}\n%%EOF\n",
                offs.len() + 1
            )
            .as_bytes(),
        );
        let t0 = Instant::now();
        let (cyc_audit, cyc_pages) =
            inspect_and_import_pdf(cyc, DangerousActionMode::Reject, 0.5).unwrap();
        assert_eq!(cyc_audit.page_count, 1);
        assert_eq!(cyc_pages.len(), 1);
        assert!(
            t0.elapsed().as_millis() < 500,
            "cyclic tagged/bookmarked PDF inspection took {:?}",
            t0.elapsed()
        );
    }

    #[test]
    fn high_ratio_1bit_flate_image_mask_imports_cleanly_while_non_bilevel_bomb_fails() {
        use macrodoc_imaging::CaptureProfile;
        use macrodoc_imaging::{PdfPageInput, build_pdfa_3u_document};

        // 800x800 sparse mono image -> packed mask = 80,000 B (> 64 KiB) with fault-injected Flate1BitFallback,
        // so zlib compression ratio >> 100:1. Import must allow the bounded 1-bit Flate image mask!
        let (w, h) = (800u32, 800u32);
        let n = (w * h) as usize;
        let rgb = vec![255u8; n * 3];
        let mask = vec![0u8; n];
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
            text_spans: Vec::new(),
            fault_flip_jbig2_byte: Some(40),
        };
        let pdf_bytes = build_pdfa_3u_document("Flate1Bit Import Test", &[page]).unwrap();
        let (audit, pages) =
            inspect_and_import_pdf(pdf_bytes, DangerousActionMode::Reject, 1.0).unwrap();
        assert_eq!(audit.page_count, 1);
        assert_eq!(pages.len(), 1);
    }
}
