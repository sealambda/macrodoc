// SPDX-License-Identifier: MPL-2.0

//! `PDF/A-2b` (`ISO 19005-2`) catalog, `XMP`, `sRGB` `ICC` output intent, invisible `3 Tr`
//! OCR text layer, and 1-bit `ImageMask` XObject serialization.

use std::time::{SystemTime, UNIX_EPOCH};

use pdf_writer::types::{
    CidFontType, FontFlags, OutputIntentSubtype, SystemInfo, TextRenderingMode, UnicodeCmap,
};
use pdf_writer::{Date, Filter, Finish, Name, Pdf, Rect, Ref, Str, TextStr};
use sha2::Digest;

use crate::jbig2_seg39::MaskEncodedStream;

use super::{
    PDF_TTF_BYTES, PdfBuildError, PdfTextSpan, SRGB_ICC_BYTES, StreamingPageAccumulator,
    StreamingPdfA2bBuilder,
};

impl StreamingPdfA2bBuilder {
    pub(super) fn write_invisible_text_layer(
        &mut self,
        acc: &mut StreamingPageAccumulator,
        text_spans: &[PdfTextSpan],
    ) {
        if text_spans.is_empty() {
            return;
        }
        acc.content.begin_text();
        acc.content
            .set_text_rendering_mode(TextRenderingMode::Invisible);
        for span in text_spans {
            let char_count = span.text.chars().count();
            if char_count == 0 {
                continue;
            }
            let x = span.bbox_norm[0].clamp(0.0, 1.0) * acc.pt_w;
            let y = (1.0 - span.bbox_norm[3].clamp(0.0, 1.0)) * acc.pt_h;
            let h_pt = ((span.bbox_norm[3] - span.bbox_norm[1]).abs() * acc.pt_h).max(8.0);
            let w_pt = ((span.bbox_norm[2] - span.bbox_norm[0]).abs() * acc.pt_w).max(1.0);
            let natural_w = (char_count as f32) * 0.5 * h_pt;
            let tz_percent = ((w_pt / natural_w) * 100.0).clamp(10.0, 400.0);
            acc.content.set_font(Name(b"F0"), h_pt);
            acc.content.set_horizontal_scaling(tz_percent);
            acc.content.set_text_matrix([1.0, 0.0, 0.0, 1.0, x, y]);
            let mut cids_be = Vec::with_capacity(char_count * 2);
            for ch in span.text.chars() {
                let cid = self.intern_char(ch);
                cids_be.extend_from_slice(&cid.to_be_bytes());
            }
            acc.content.show(Str(&cids_be));
        }
        acc.content.end_text();
    }

    pub fn finish(mut self) -> Result<Vec<u8>, PdfBuildError> {
        if self.page_refs.is_empty() {
            return Err(PdfBuildError::EmptyPages);
        }

        let (yr, mo, dy, hr, mn, sc) = self
            .timestamp_utc_secs
            .map(unix_seconds_to_utc_ymdhms)
            .unwrap_or_else(resolve_pdf_timestamp);
        let xmp_ts = format!("{yr:04}-{mo:02}-{dy:02}T{hr:02}:{mn:02}:{sc:02}Z");

        self.pdf
            .catalog(self.catalog_id)
            .pages(self.pages_id)
            .metadata(self.xmp_id)
            .output_intents()
            .push()
            .subtype(OutputIntentSubtype::PDFA)
            .output_condition_identifier(TextStr("sRGB"))
            .output_condition(TextStr("sRGB IEC61966-2.1"))
            .registry_name(TextStr("http://www.color.org"))
            .info(TextStr("sRGB"))
            .dest_output_profile(self.icc_id);

        let pdf_date = Date::new(yr as u16)
            .month(mo)
            .day(dy)
            .hour(hr)
            .minute(mn)
            .second(sc)
            .utc_offset_hour(0)
            .utc_offset_minute(0);
        self.pdf
            .document_info(self.info_id)
            .title(TextStr(&self.title))
            .producer(TextStr("Macrodoc"))
            .creator(TextStr("Macrodoc"))
            .creation_date(pdf_date)
            .modified_date(pdf_date);

        let xmp_str = build_xmp_pdfa2b(&self.title, &xmp_ts);
        self.pdf
            .stream(self.xmp_id, xmp_str.as_bytes())
            .pair(Name(b"Type"), Name(b"Metadata"))
            .pair(Name(b"Subtype"), Name(b"XML"));

        self.pdf
            .icc_profile(self.icc_id, SRGB_ICC_BYTES)
            .n(3)
            .alternate()
            .device_rgb();

        let sys_info = SystemInfo {
            registry: Str(b"Adobe"),
            ordering: Str(b"Identity"),
            supplement: 0,
        };
        self.pdf
            .type0_font(self.font_type0_id)
            .base_font(Name(b"GlyphLessFont"))
            .encoding_predefined(Name(b"Identity-H"))
            .descendant_font(self.cid_font_id)
            .to_unicode(self.to_unicode_id);

        let mut cid_font = self.pdf.cid_font(self.cid_font_id);
        cid_font
            .subtype(CidFontType::Type2)
            .base_font(Name(b"GlyphLessFont"))
            .system_info(sys_info)
            .font_descriptor(self.font_desc_id)
            .default_width(500.0)
            .pair(Name(b"CIDToGIDMap"), self.cid_to_gid_id);
        cid_font.finish();

        self.pdf
            .font_descriptor(self.font_desc_id)
            .name(Name(b"GlyphLessFont"))
            .flags(FontFlags::SYMBOLIC)
            .bbox(Rect::new(0.0, -200.0, 1000.0, 800.0))
            .italic_angle(0.0)
            .ascent(800.0)
            .descent(-200.0)
            .cap_height(700.0)
            .stem_v(80.0)
            .font_file2(self.font_file_id);

        self.pdf
            .stream(self.font_file_id, PDF_TTF_BYTES)
            .pair(Name(b"Length1"), PDF_TTF_BYTES.len() as i32);

        let max_cid = self.char_to_cid.values().copied().max().unwrap_or(1) as usize;
        let mut gid_map = vec![0u8; (max_cid + 1) * 2];
        for cid in 1..=max_cid {
            gid_map[cid * 2] = 0x00;
            gid_map[cid * 2 + 1] = 0x01;
        }
        self.pdf.stream(self.cid_to_gid_id, &gid_map);

        let mut cmap = UnicodeCmap::new(Name(b"MacrodocToUnicode"), sys_info);
        for (&ch, &cid) in &self.char_to_cid {
            cmap.pair(cid, ch);
        }
        let cmap_buf = cmap.finish();
        self.pdf.stream(self.to_unicode_id, cmap_buf.as_slice());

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

pub(super) fn unix_seconds_to_utc_ymdhms(secs: i64) -> (i32, u8, u8, u8, u8, u8) {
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

pub(super) fn resolve_pdf_timestamp() -> (i32, u8, u8, u8, u8, u8) {
    if let Ok(raw) = std::env::var("SOURCE_DATE_EPOCH")
        && let Ok(secs) = raw.trim().parse::<i64>()
        && secs >= 0
    {
        return unix_seconds_to_utc_ymdhms(secs);
    }
    let now_secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0);
    unix_seconds_to_utc_ymdhms(now_secs)
}

fn build_xmp_pdfa2b(title: &str, xmp_iso_utc: &str) -> String {
    let esc_title = title
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;");
    format!(
        "<?xpacket begin=\"\u{FEFF}\" id=\"W5M0MpCehiHzreSzNTczkc9d\"?>\n\
<x:xmpmeta xmlns:x=\"adobe:ns:meta/\">\n\
  <rdf:RDF xmlns:rdf=\"http://www.w3.org/1999/02/22-rdf-syntax-ns#\">\n\
    <rdf:Description rdf:about=\"\"\n\
        xmlns:pdfaid=\"http://www.aiim.org/pdfa/ns/id/\"\n\
        xmlns:dc=\"http://purl.org/dc/elements/1.1/\"\n\
        xmlns:pdf=\"http://ns.adobe.com/pdf/1.3/\"\n\
        xmlns:xmp=\"http://ns.adobe.com/xap/1.0/\">\n\
      <pdfaid:part>2</pdfaid:part>\n\
      <pdfaid:conformance>B</pdfaid:conformance>\n\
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
