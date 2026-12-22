// SPDX-License-Identifier: MPL-2.0

//! `PDF/A-3u` (`ISO 19005-3`) catalog, predefined-only `XMP`, `sRGB` `ICC` output intent,
//! sanitized invisible `3 Tr` OCR text layer, conditional `GlyphLessFont` emission, and
//! 1-bit `ImageMask` XObject serialization.

use std::time::{SystemTime, UNIX_EPOCH};

use pdf_writer::types::{
    CidFontType, FontFlags, OutputIntentSubtype, SystemInfo, TextRenderingMode, UnicodeCmap,
};
use pdf_writer::{Date, Filter, Finish, Name, Pdf, Rect, Ref, Str, TextStr};
use sha2::Digest;

use crate::jbig2_seg39::MaskEncodedStream;

use super::attachments::emit_associated_files;
use super::{
    PDF_TTF_BYTES, PdfBuildError, PdfTextSpan, SRGB_ICC_BYTES, StreamingPageAccumulator,
    StreamingPdfA3uBuilder,
};

/// Sanitizes OCR text before `/ToUnicode` CMap emission (`ISO 19005-3 §6.2.11.7.2`).
/// Drops NUL, BOM, and C0/C1 controls (normalizing ASCII whitespace controls to `' '`),
/// and replaces Unicode noncharacters (`U+FDD0..=U+FDEF`, `U+xxFFFE`, `U+xxFFFF`) with `U+FFFD`.
pub(super) fn sanitize_to_unicode_text(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for ch in raw.chars() {
        let cp = ch as u32;
        if matches!(ch, '\t' | '\r' | '\n') {
            out.push(' ');
        } else if cp == 0x0000 || cp == 0xFEFF || cp <= 0x1F || (0x7F..=0x9F).contains(&cp) {
            continue;
        } else if (cp & 0xFFFE) == 0xFFFE || (0xFDD0..=0xFDEF).contains(&cp) {
            out.push('\u{FFFD}');
        } else {
            out.push(ch);
        }
    }
    out
}

/// Strips XML 1.0 illegal control characters from document titles so `/Info /Title`
/// and XMP `dc:title` match byte-for-byte.
pub(super) fn sanitize_xml_title(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for ch in raw.chars() {
        let cp = ch as u32;
        if matches!(ch, '\t' | '\r' | '\n') {
            out.push(' ');
        } else if cp < 0x20 || cp == 0x7F || cp == 0xFFFE || cp == 0xFFFF {
            continue;
        } else {
            out.push(ch);
        }
    }
    out
}

fn escape_xml_text(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for ch in s.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&apos;"),
            _ => out.push(ch),
        }
    }
    out
}

impl StreamingPdfA3uBuilder {
    pub(super) fn write_invisible_text_layer(
        &mut self,
        acc: &mut StreamingPageAccumulator,
        text_spans: &[PdfTextSpan],
    ) {
        let sanitized: Vec<(String, [f32; 4])> = text_spans
            .iter()
            .filter_map(|span| {
                let clean = sanitize_to_unicode_text(&span.text);
                (!clean.is_empty()).then_some((clean, span.bbox_norm))
            })
            .collect();
        if sanitized.is_empty() {
            return;
        }

        acc.has_text = true;
        let _ = self.ensure_font_type0_ref();

        acc.content.begin_text();
        acc.content
            .set_text_rendering_mode(TextRenderingMode::Invisible);
        for (clean_text, bbox_norm) in sanitized {
            let char_count = clean_text.chars().count();
            let x = bbox_norm[0].clamp(0.0, 1.0) * acc.pt_w;
            let y = (1.0 - bbox_norm[3].clamp(0.0, 1.0)) * acc.pt_h;
            let h_pt = ((bbox_norm[3] - bbox_norm[1]).abs() * acc.pt_h).max(8.0);
            let w_pt = ((bbox_norm[2] - bbox_norm[0]).abs() * acc.pt_w).max(1.0);
            let natural_w = (char_count as f32) * 0.5 * h_pt;
            let tz_percent = ((w_pt / natural_w) * 100.0).clamp(10.0, 400.0);
            acc.content.set_font(Name(b"F0"), h_pt);
            acc.content.set_horizontal_scaling(tz_percent);
            acc.content.set_text_matrix([1.0, 0.0, 0.0, 1.0, x, y]);
            let mut cids_be = Vec::with_capacity(char_count * 2);
            for ch in clean_text.chars() {
                let cid = self.intern_char(ch);
                cids_be.extend_from_slice(&cid.to_be_bytes());
            }
            acc.content.show(Str(&cids_be));
        }
        acc.content.end_text();
    }

    fn emit_glyphless_font_objects(&mut self, font_type0_id: Ref) {
        let cid_font_id = self.alloc_ref();
        let font_desc_id = self.alloc_ref();
        let font_file_id = self.alloc_ref();
        let cid_to_gid_id = self.alloc_ref();
        let to_unicode_id = self.alloc_ref();

        let sys_info = SystemInfo {
            registry: Str(b"Adobe"),
            ordering: Str(b"Identity"),
            supplement: 0,
        };
        self.pdf
            .type0_font(font_type0_id)
            .base_font(Name(b"GlyphLessFont"))
            .encoding_predefined(Name(b"Identity-H"))
            .descendant_font(cid_font_id)
            .to_unicode(to_unicode_id);

        let mut cid_font = self.pdf.cid_font(cid_font_id);
        cid_font
            .subtype(CidFontType::Type2)
            .base_font(Name(b"GlyphLessFont"))
            .system_info(sys_info)
            .font_descriptor(font_desc_id)
            .default_width(500.0)
            .pair(Name(b"CIDToGIDMap"), cid_to_gid_id);
        cid_font.finish();

        self.pdf
            .font_descriptor(font_desc_id)
            .name(Name(b"GlyphLessFont"))
            .flags(FontFlags::SYMBOLIC)
            .bbox(Rect::new(0.0, -200.0, 1000.0, 800.0))
            .italic_angle(0.0)
            .ascent(800.0)
            .descent(-200.0)
            .cap_height(700.0)
            .stem_v(80.0)
            .font_file2(font_file_id);

        self.pdf
            .stream(font_file_id, PDF_TTF_BYTES)
            .pair(Name(b"Length1"), PDF_TTF_BYTES.len() as i32);

        let max_cid = self.char_to_cid.values().copied().max().unwrap_or(1) as usize;
        let mut gid_map = vec![0u8; (max_cid + 1) * 2];
        for cid in 1..=max_cid {
            gid_map[cid * 2] = 0x00;
            gid_map[cid * 2 + 1] = 0x01;
        }
        self.pdf.stream(cid_to_gid_id, &gid_map);

        let mut cmap = UnicodeCmap::new(Name(b"MacrodocToUnicode"), sys_info);
        for (&ch, &cid) in &self.char_to_cid {
            cmap.pair(cid, ch);
        }
        let cmap_buf = cmap.finish();
        self.pdf.stream(to_unicode_id, cmap_buf.as_slice());
    }

    pub fn finish(mut self) -> Result<Vec<u8>, PdfBuildError> {
        if self.page_refs.is_empty() {
            return Err(PdfBuildError::EmptyPages);
        }

        let (yr, mo, dy, hr, mn, sc) = unix_seconds_to_utc_ymdhms(self.timestamp_utc_secs);
        let xmp_ts = format!("{yr:04}-{mo:02}-{dy:02}T{hr:02}:{mn:02}:{sc:02}Z");
        let clean_title = sanitize_xml_title(&self.title);

        let pdf_date = Date::new(yr as u16)
            .month(mo)
            .day(dy)
            .hour(hr)
            .minute(mn)
            .second(sc)
            .utc_offset_hour(0)
            .utc_offset_minute(0);

        let attachments = std::mem::take(&mut self.attachments);
        let mut next_id = self.next_id;
        let attached_refs = emit_associated_files(
            &mut self.pdf,
            &mut || {
                let r = Ref::new(next_id);
                next_id += 1;
                r
            },
            &mut self.id_hasher,
            pdf_date,
            &attachments,
        )?;
        self.next_id = next_id;

        {
            let mut catalog = self.pdf.catalog(self.catalog_id);
            catalog.pages(self.pages_id).metadata(self.xmp_id);
            catalog
                .output_intents()
                .push()
                .subtype(OutputIntentSubtype::PDFA)
                .output_condition_identifier(TextStr("sRGB"))
                .output_condition(TextStr("sRGB IEC61966-2.1"))
                .registry_name(TextStr("http://www.color.org"))
                .info(TextStr("sRGB"))
                .dest_output_profile(self.icc_id);
            if !attached_refs.is_empty() {
                let mut names = catalog.names();
                let mut ef_tree = names.embedded_files();
                let mut entries = ef_tree.names();
                for (filename, spec_ref) in &attached_refs {
                    entries.insert(Str(filename.as_bytes()), *spec_ref);
                }
                entries.finish();
                ef_tree.finish();
                names.finish();

                let mut af = catalog.insert(Name(b"AF")).array();
                for (_, spec_ref) in &attached_refs {
                    af.item(*spec_ref);
                }
                af.finish();
            }
            catalog.finish();
        }

        self.pdf
            .document_info(self.info_id)
            .title(TextStr(&clean_title))
            .producer(TextStr("Macrodoc"))
            .creator(TextStr("Macrodoc"))
            .creation_date(pdf_date)
            .modified_date(pdf_date);

        let xmp_str = build_xmp_pdfa3u(&clean_title, &xmp_ts);
        self.pdf
            .stream(self.xmp_id, xmp_str.as_bytes())
            .pair(Name(b"Type"), Name(b"Metadata"))
            .pair(Name(b"Subtype"), Name(b"XML"));

        self.pdf
            .icc_profile(self.icc_id, SRGB_ICC_BYTES)
            .n(3)
            .alternate()
            .device_rgb();

        if let Some(font_type0_id) = self.font_type0_id
            && !self.char_to_cid.is_empty()
        {
            self.emit_glyphless_font_objects(font_type0_id);
        }

        self.pdf
            .pages(self.pages_id)
            .kids(self.page_refs.iter().copied())
            .count(self.page_refs.len() as i32);

        self.id_hasher.update(xmp_ts.as_bytes());
        self.id_hasher
            .update((self.page_refs.len() as u64).to_le_bytes());
        let id_digest: [u8; 32] = self.id_hasher.finalize().into();
        let id_half = id_digest[..16].to_vec();
        self.pdf.set_file_id((id_half.clone(), id_half));

        Ok(self.pdf.finish())
    }
}

pub fn unix_seconds_to_utc_ymdhms(secs: i64) -> (i32, u8, u8, u8, u8, u8) {
    let days = secs.div_euclid(86_400);
    let rem = secs.rem_euclid(86_400);
    let hour = (rem / 3600) as u8;
    let minute = ((rem % 3600) / 60) as u8;
    let second = (rem % 60) as u8;
    // Howard Hinnant civil-from-days algorithm
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = mp + if mp < 10 { 3 } else { -9 };
    let year = (y + if m <= 2 { 1 } else { 0 }) as i32;
    (year, m as u8, d as u8, hour, minute, second)
}

/// Formats a UTC Unix timestamp in seconds as `YYYY-MM-DDTHH:MM:SSZ`.
pub fn format_utc_iso8601(secs: i64) -> String {
    let (yr, mo, dy, hr, mn, sc) = unix_seconds_to_utc_ymdhms(secs);
    format!("{yr:04}-{mo:02}-{dy:02}T{hr:02}:{mn:02}:{sc:02}Z")
}

pub fn resolve_pdf_timestamp_secs() -> i64 {
    if let Ok(raw) = std::env::var("SOURCE_DATE_EPOCH")
        && let Ok(secs) = raw.trim().parse::<i64>()
        && secs >= 0
    {
        return secs;
    }
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

pub(super) fn build_xmp_pdfa3u(clean_title: &str, xmp_iso_utc: &str) -> String {
    let esc_title = escape_xml_text(clean_title);
    format!(
        "<?xpacket begin=\"\u{FEFF}\" id=\"W5M0MpCehiHzreSzNTczkc9d\"?>\n\
<x:xmpmeta xmlns:x=\"adobe:ns:meta/\">\n\
  <rdf:RDF xmlns:rdf=\"http://www.w3.org/1999/02/22-rdf-syntax-ns#\">\n\
    <rdf:Description rdf:about=\"\"\n\
        xmlns:pdfaid=\"http://www.aiim.org/pdfa/ns/id/\"\n\
        xmlns:dc=\"http://purl.org/dc/elements/1.1/\"\n\
        xmlns:pdf=\"http://ns.adobe.com/pdf/1.3/\"\n\
        xmlns:xmp=\"http://ns.adobe.com/xap/1.0/\">\n\
      <pdfaid:part>3</pdfaid:part>\n\
      <pdfaid:conformance>U</pdfaid:conformance>\n\
      <dc:title><rdf:Alt><rdf:li xml:lang=\"x-default\">{esc_title}</rdf:li></rdf:Alt></dc:title>\n\
      <pdf:Producer>Macrodoc</pdf:Producer>\n\
      <xmp:CreatorTool>Macrodoc</xmp:CreatorTool>\n\
      <xmp:CreateDate>{xmp_iso_utc}</xmp:CreateDate>\n\
      <xmp:ModifyDate>{xmp_iso_utc}</xmp:ModifyDate>\n\
    </rdf:Description>\n\
  </rdf:RDF>\n\
</x:xmpmeta>\n\
<?xpacket end=\"w\"?>\n"
    )
}

pub(super) fn write_mask_xobject(
    pdf: &mut Pdf,
    id: Ref,
    mask_stream: &MaskEncodedStream,
    width: u32,
    height: u32,
) {
    match mask_stream {
        MaskEncodedStream::Jbig2Seg39(bytes) => {
            // ISO 32000-1 §7.4.7: JBIG2Decode outputs 0 for black/ink and 1 for white/background,
            // matching ImageMask's default /Decode [0 1] (0 paints ink, 1 is transparent).
            let mut xobj = pdf.image_xobject(id, bytes);
            xobj.width(width as i32)
                .height(height as i32)
                .bits_per_component(1);
            xobj.image_mask(true);
            xobj.filter(Filter::Jbig2Decode);
            xobj.finish();
        }
        MaskEncodedStream::Flate1BitFallback(bytes) => {
            // Uncompressed MSB-packed rows carry 1 = foreground ink, 0 = white background.
            // Decode [1.0, 0.0] maps bit 1 -> 0 (paint ink) and bit 0 -> 1 (transparent) to match ImageMask.
            let mut xobj = pdf.image_xobject(id, bytes);
            xobj.width(width as i32)
                .height(height as i32)
                .bits_per_component(1);
            xobj.image_mask(true);
            xobj.decode([1.0, 0.0]);
            xobj.filter(Filter::FlateDecode);
            xobj.finish();
        }
    }
}
