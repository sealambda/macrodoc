// SPDX-License-Identifier: MPL-2.0

//! Streaming `typst/pdf-writer` `PDF/A-3u` (`ISO 19005-3`) writer using:
//! - Pure-Rust [`crate::jbig2_seg39`] (`Segment Type 39` only + `XOR == 0`, lossless 1-bit `/FlateDecode` fallback)
//! - Pure-Rust `gamut-jpeg` (`4:2:0` & `4:4:4`, zero `IJG` taint)
//! - `saucecontrol/Compact-ICC-Profiles` `sRGB-v4.icc` (`CC0-1.0`, ICC v4.2, zero overlapping tags)
//! - `Tesseract` glyph-free `pdf.ttf` (`Apache-2.0`) `Type 0` `/Identity-H` `3 Tr` invisible text layer
//! - Optional `ISO 19005-3 §6.8` Associated Files (`/AF` + `/Names /EmbeddedFiles`).

mod attachments;
mod layers;
mod pdf_stream;
#[cfg(test)]
mod tests;

use std::collections::BTreeMap;

use gamut_jpeg::ChromaSubsampling;
use pdf_writer::{Content, Filter, Finish, Name, Pdf, Rect, Ref};
use sha2::{Digest, Sha256};
use thiserror::Error;

use crate::CaptureProfile;
use crate::jbig2_seg39::{Jbig2Error, MaskEncodedStream, encode_lossless_mask_verified_packed};

use attachments::validate_attachment;
pub use attachments::{PdfAttachment, PdfAttachmentRelationship};
use layers::{
    BandSlice, EncodedMrcLayers, MaskedPlaneAccum, MrcLayerInputs,
    downsample_band_masked_into_plane, encode_jpeg_rgb, encode_mrc_layers_parallel,
    flush_masked_downsample_carry, pack_band_mask_rows,
};
use pdf_stream::write_mask_xobject;
pub use pdf_stream::{format_utc_iso8601, resolve_pdf_timestamp_secs, unix_seconds_to_utc_ymdhms};

pub const SRGB_ICC_BYTES: &[u8] = include_bytes!("../../assets/sRGB-v4.icc");
pub const PDF_TTF_BYTES: &[u8] = include_bytes!("../../assets/pdf.ttf");

/// Streaming band height in rows (`256` rows keeps per-band working RAM `<= 3 MiB` even at `50 MP`).
const STREAM_BAND_ROWS: u32 = 256;

#[derive(Debug, Error)]
pub enum PdfBuildError {
    #[error("empty page list")]
    EmptyPages,
    #[error("page dimensions invalid: {0}x{1}")]
    InvalidDimensions(u32, u32),
    #[error("JBIG2 encoding failure: {0}")]
    Jbig2(#[from] Jbig2Error),
    #[error("pure-Rust gamut-jpeg encode failure: {0}")]
    Jpeg(String),
    #[error("invalid PDF/A-3u attachment: {0}")]
    InvalidAttachment(String),
}

/// Searchable invisible OCR span rendered with `3 Tr` in `PDF/A-3u`.
#[derive(Debug, Clone)]
pub struct PdfTextSpan {
    pub text: String,
    /// Normalized [x0, y0, x1, y1] in top-down `[0..1]` document space.
    pub bbox_norm: [f32; 4],
}

/// Complete page raster planes and metadata consumed by `build_pdfa_3u_document`.
#[derive(Debug, Clone)]
pub struct PdfPageInput {
    pub width: u32,
    pub height: u32,
    pub dpi: u32,
    pub profile: CaptureProfile,
    /// Full-resolution RGB8 master (`width * height * 3`).
    pub rgb8: Vec<u8>,
    /// Optional 1-bit MRC foreground mask (`0` = BG, `1` = FG ink, len = `width * height`).
    pub mrc_mask: Vec<u8>,
    /// Background residual metric inside `Mask == 0`: Layer 2 collapses ONLY if `<= 0.04`.
    pub max_bg_residual: f32,
    pub achromatic_fraction: f32,
    pub colored_text_present: bool,
    pub text_spans: Vec<PdfTextSpan>,
    /// Optional fault injection byte offset for lossless 1-bit `/FlateDecode` fallback verification.
    pub fault_flip_jbig2_byte: Option<usize>,
}

/// Page metadata passed to [`StreamingPdfA3uBuilder::add_page_from_bands`].
#[derive(Debug, Clone)]
pub struct StreamingPdfPageMeta {
    pub width: u32,
    pub height: u32,
    pub dpi: u32,
    pub profile: CaptureProfile,
    pub max_bg_residual: f32,
    pub achromatic_fraction: f32,
    pub colored_text_present: bool,
    pub text_spans: Vec<PdfTextSpan>,
    pub fault_flip_jbig2_byte: Option<usize>,
}

/// Band-streaming `PDF/A-3u` (`ISO 19005-3`) builder avoiding full-frame `bg_full`/`fg_full` clones.
pub struct StreamingPdfA3uBuilder {
    pub(super) title: String,
    pub(super) pdf: Pdf,
    pub(super) next_id: i32,
    pub(super) catalog_id: Ref,
    pub(super) pages_id: Ref,
    pub(super) info_id: Ref,
    pub(super) xmp_id: Ref,
    pub(super) icc_id: Ref,
    pub(super) font_type0_id: Option<Ref>,
    pub(super) char_to_cid: BTreeMap<char, u16>,
    next_cid: u16,
    pub(super) page_refs: Vec<Ref>,
    pub(super) timestamp_utc_secs: i64,
    pub(super) attachments: Vec<PdfAttachment>,
    all_jbig2_xor_zero: bool,
    pub(super) id_hasher: Sha256,
}

/// A page ships as the 1-bit mask alone only if it holds nothing that the mask would drop.
fn is_mask_only_page(
    achromatic_fraction: f32,
    max_bg_residual: f32,
    colored_text_present: bool,
) -> bool {
    !colored_text_present && achromatic_fraction > 0.998 && max_bg_residual <= 0.04
}

impl StreamingPdfA3uBuilder {
    pub fn new(title: impl Into<String>) -> Self {
        let mut next_id = 1i32;
        let mut alloc = || {
            let r = Ref::new(next_id);
            next_id += 1;
            r
        };

        let catalog_id = alloc();
        let pages_id = alloc();
        let info_id = alloc();
        let xmp_id = alloc();
        let icc_id = alloc();

        let title_str = title.into();
        let mut id_hasher = Sha256::new();
        id_hasher.update(title_str.as_bytes());
        Self {
            title: title_str,
            pdf: Pdf::new(),
            next_id,
            catalog_id,
            pages_id,
            info_id,
            xmp_id,
            icc_id,
            font_type0_id: None,
            char_to_cid: BTreeMap::new(),
            next_cid: 1,
            page_refs: Vec::new(),
            timestamp_utc_secs: resolve_pdf_timestamp_secs(),
            attachments: Vec::new(),
            all_jbig2_xor_zero: true,
            id_hasher,
        }
    }

    pub fn with_timestamp_utc_secs(mut self, secs: i64) -> Self {
        self.timestamp_utc_secs = secs.max(0);
        self
    }

    /// Returns the exact UTC Unix timestamp (seconds) that will be written to `/Info` and XMP.
    pub fn timestamp_utc_secs(&self) -> i64 {
        self.timestamp_utc_secs
    }

    /// Attaches an `ISO 19005-3 §6.8` Associated File (`/AF` + `/Names /EmbeddedFiles`).
    pub fn add_attachment(&mut self, attachment: PdfAttachment) -> Result<(), PdfBuildError> {
        validate_attachment(&attachment)?;
        if self
            .attachments
            .iter()
            .any(|a| a.filename == attachment.filename)
        {
            return Err(PdfBuildError::InvalidAttachment(format!(
                "duplicate attachment filename: {}",
                attachment.filename
            )));
        }
        self.attachments.push(attachment);
        Ok(())
    }

    /// Returns `true` only if every Profile A page added so far encoded cleanly via `Segment Type 39`
    /// JBIG2 (`decoded ^ input == 0` verified in memory without Flate fallback).
    pub fn all_jbig2_xor_zero(&self) -> bool {
        self.all_jbig2_xor_zero
    }

    pub(super) fn alloc_ref(&mut self) -> Ref {
        let r = Ref::new(self.next_id);
        self.next_id += 1;
        r
    }

    pub(super) fn ensure_font_type0_ref(&mut self) -> Ref {
        if let Some(r) = self.font_type0_id {
            return r;
        }
        let r = self.alloc_ref();
        self.font_type0_id = Some(r);
        r
    }

    pub(super) fn intern_char(&mut self, ch: char) -> u16 {
        if let Some(&cid) = self.char_to_cid.get(&ch) {
            return cid;
        }
        const OVERFLOW_FALLBACK_CID: u16 = 65_534;
        if self.next_cid < OVERFLOW_FALLBACK_CID {
            let cid = self.next_cid;
            self.char_to_cid.insert(ch, cid);
            self.next_cid += 1;
            cid
        } else {
            *self
                .char_to_cid
                .entry('\u{FFFD}')
                .or_insert(OVERFLOW_FALLBACK_CID)
        }
    }
}

/// Incremental single-pass page band accumulator for `StreamingPdfA3uBuilder` (`AGENTS.md §3`, `§7`).
/// Receives dewarped 256-row bands directly as tiles finish computing — zero intermediate tile flash spooling.
pub struct StreamingPageAccumulator {
    width: u32,
    height: u32,
    dpi: u32,
    dpi_f: f32,
    pub(super) pt_w: f32,
    pub(super) pt_h: f32,
    profile: CaptureProfile,
    page_id: Ref,
    content_id: Ref,
    pub(super) content: Content,
    pub(super) has_text: bool,
    xobjects: Vec<(Vec<u8>, Ref)>,
    forensic_strip_idx: u32,
    packed_mask: Vec<u8>,
    skip_color_layers: bool,
    bg_w: u32,
    bg_h: u32,
    bg_low: Vec<u8>,
    bg_hole: Vec<u8>,
    bg_carry: Option<(u32, Vec<[u32; 4]>)>,
    fg_w: u32,
    fg_h: u32,
    fg_low: Vec<u8>,
    fg_hole: Vec<u8>,
    fg_cnt: Vec<u16>,
    fg_carry: Option<(u32, Vec<[u32; 4]>)>,
}

impl StreamingPdfA3uBuilder {
    /// Begins single-pass band accumulation for a page before tile quality stats or OCR/barcode text are finalized.
    pub fn begin_page_stream(
        &mut self,
        width: u32,
        height: u32,
        dpi: u32,
        profile: CaptureProfile,
        skip_color_layers: bool,
        known_colored_text: Option<bool>,
    ) -> Result<StreamingPageAccumulator, PdfBuildError> {
        if width == 0 || height == 0 {
            return Err(PdfBuildError::InvalidDimensions(width, height));
        }
        let w = width as usize;
        let h = height as usize;
        let dpi_f = (dpi.max(72)) as f32;
        let pt_w = (width as f32) * 72.0 / dpi_f;
        let pt_h = (height as f32) * 72.0 / dpi_f;

        let page_id = self.alloc_ref();
        let content_id = self.alloc_ref();
        self.page_refs.push(page_id);

        let (packed_mask, bg_w, bg_h, bg_low, bg_hole, fg_w, fg_h, fg_low, fg_hole, fg_cnt) =
            match profile {
                CaptureProfile::ProfileBForensic => (
                    Vec::new(),
                    0,
                    0,
                    Vec::new(),
                    Vec::new(),
                    0,
                    0,
                    Vec::new(),
                    Vec::new(),
                    Vec::new(),
                ),
                CaptureProfile::ProfileAMrc => {
                    let row_bytes = w.div_ceil(8);
                    let packed_mask = vec![0u8; row_bytes * h];
                    let bg_scale = (150.0 / dpi_f).min(1.0);
                    let bg_w = ((width as f32 * bg_scale).round() as u32).max(8);
                    let bg_h = ((height as f32 * bg_scale).round() as u32).max(8);
                    let fg_dpi = if matches!(known_colored_text, Some(false)) {
                        100.0
                    } else {
                        150.0
                    };
                    let fg_scale = (fg_dpi / dpi_f).min(1.0);
                    let fg_w = ((width as f32 * fg_scale).round() as u32).max(8);
                    let fg_h = ((height as f32 * fg_scale).round() as u32).max(8);
                    let (bg_low, bg_hole, fg_low, fg_hole, fg_cnt) = if skip_color_layers {
                        (Vec::new(), Vec::new(), Vec::new(), Vec::new(), Vec::new())
                    } else {
                        (
                            vec![0u8; (bg_w * bg_h * 3) as usize],
                            vec![1u8; (bg_w * bg_h) as usize],
                            vec![0u8; (fg_w * fg_h * 3) as usize],
                            vec![1u8; (fg_w * fg_h) as usize],
                            vec![0u16; (fg_w * fg_h) as usize],
                        )
                    };
                    (
                        packed_mask,
                        bg_w,
                        bg_h,
                        bg_low,
                        bg_hole,
                        fg_w,
                        fg_h,
                        fg_low,
                        fg_hole,
                        fg_cnt,
                    )
                }
            };

        Ok(StreamingPageAccumulator {
            width,
            height,
            dpi,
            dpi_f,
            pt_w,
            pt_h,
            profile,
            page_id,
            content_id,
            content: Content::new(),
            has_text: false,
            xobjects: Vec::new(),
            forensic_strip_idx: 0,
            packed_mask,
            skip_color_layers,
            bg_w,
            bg_h,
            bg_low,
            bg_hole,
            bg_carry: None,
            fg_w,
            fg_h,
            fg_low,
            fg_hole,
            fg_cnt,
            fg_carry: None,
        })
    }

    /// Feeds one dewarped RGB8 + MRC mask band `[y_start..y_start+band_h]` into `acc`.
    pub fn push_page_stream_band(
        &mut self,
        acc: &mut StreamingPageAccumulator,
        y_start: u32,
        band_h: u32,
        band_rgb8: &[u8],
        band_mask: &[u8],
    ) -> Result<(), PdfBuildError> {
        let w = acc.width as usize;
        let bh = band_h as usize;
        match acc.profile {
            CaptureProfile::ProfileBForensic => {
                let jpeg_bytes = encode_jpeg_rgb(
                    band_rgb8,
                    acc.width,
                    band_h,
                    90,
                    ChromaSubsampling::Ycbcr444,
                )?;
                self.id_hasher.update(&jpeg_bytes);
                let img_id = self.alloc_ref();
                let mut img = self.pdf.image_xobject(img_id, &jpeg_bytes);
                img.width(acc.width as i32)
                    .height(band_h as i32)
                    .bits_per_component(8)
                    .color_space()
                    .device_rgb();
                img.filter(Filter::DctDecode);
                img.finish();

                let xobj_name = format!("ImForensicStrip{}", acc.forensic_strip_idx).into_bytes();
                acc.forensic_strip_idx += 1;
                let strip_pt_h = (band_h as f32) * 72.0 / acc.dpi_f;
                let strip_y_pt = ((acc.height - (y_start + band_h)) as f32) * 72.0 / acc.dpi_f;

                acc.content.save_state();
                acc.content
                    .transform([acc.pt_w, 0.0, 0.0, strip_pt_h, 0.0, strip_y_pt]);
                acc.content.x_object(Name(&xobj_name));
                acc.content.restore_state();
                acc.xobjects.push((xobj_name, img_id));
            }
            CaptureProfile::ProfileAMrc => {
                pack_band_mask_rows(band_mask, &mut acc.packed_mask, w, y_start as usize, bh);
                if !acc.skip_color_layers {
                    let band = BandSlice {
                        rgb8: band_rgb8,
                        mask: band_mask,
                        src_w: acc.width,
                        y_start,
                        band_h,
                        total_h: acc.height,
                    };
                    downsample_band_masked_into_plane(
                        band,
                        0,
                        MaskedPlaneAccum {
                            rgb8: &mut acc.bg_low,
                            hole: &mut acc.bg_hole,
                            cnt: None,
                            dst_w: acc.bg_w,
                            dst_h: acc.bg_h,
                            carry: &mut acc.bg_carry,
                        },
                    );
                    downsample_band_masked_into_plane(
                        band,
                        1,
                        MaskedPlaneAccum {
                            rgb8: &mut acc.fg_low,
                            hole: &mut acc.fg_hole,
                            cnt: Some(&mut acc.fg_cnt),
                            dst_w: acc.fg_w,
                            dst_h: acc.fg_h,
                            carry: &mut acc.fg_carry,
                        },
                    );
                }
            }
        }
        Ok(())
    }

    /// Finalizes the streamed page into PDF/A-3u objects using the completed tile stats and text spans.
    pub fn finish_page_stream(
        &mut self,
        mut acc: StreamingPageAccumulator,
        max_bg_residual: f32,
        achromatic_fraction: f32,
        colored_text_present: bool,
        text_spans: &[PdfTextSpan],
        fault_flip_jbig2_byte: Option<usize>,
    ) -> Result<(), PdfBuildError> {
        if acc.profile == CaptureProfile::ProfileAMrc {
            let is_strict_achromatic =
                is_mask_only_page(achromatic_fraction, max_bg_residual, colored_text_present);
            if is_strict_achromatic {
                self.emit_mrc_mono_page(&mut acc, fault_flip_jbig2_byte)?;
            } else {
                self.emit_mrc_three_layer_page(
                    &mut acc,
                    colored_text_present,
                    fault_flip_jbig2_byte,
                )?;
            }
        }

        self.write_invisible_text_layer(&mut acc, text_spans);

        let content_bytes = acc.content.finish();
        self.id_hasher.update(acc.width.to_le_bytes());
        self.id_hasher.update(acc.height.to_le_bytes());
        self.id_hasher.update(acc.dpi.to_le_bytes());
        self.id_hasher.update(content_bytes.as_slice());
        self.pdf.stream(acc.content_id, &content_bytes);

        let mut page = self.pdf.page(acc.page_id);
        page.parent(self.pages_id)
            .media_box(Rect::new(0.0, 0.0, acc.pt_w, acc.pt_h))
            .contents(acc.content_id);
        let mut res = page.resources();
        if acc.has_text
            && let Some(font_ref) = self.font_type0_id
        {
            res.fonts().pair(Name(b"F0"), font_ref);
        }
        let mut xo_dict = res.x_objects();
        for (name, r) in &acc.xobjects {
            xo_dict.pair(Name(name), *r);
        }
        xo_dict.finish();
        res.finish();
        page.finish();

        Ok(())
    }

    fn emit_mrc_mono_page(
        &mut self,
        acc: &mut StreamingPageAccumulator,
        fault_flip_jbig2_byte: Option<usize>,
    ) -> Result<(), PdfBuildError> {
        acc.bg_low = Vec::new();
        acc.bg_hole = Vec::new();
        acc.fg_low = Vec::new();
        acc.fg_hole = Vec::new();
        acc.fg_cnt = Vec::new();
        let mask_stream = encode_lossless_mask_verified_packed(
            &acc.packed_mask,
            acc.width,
            acc.height,
            acc.dpi,
            fault_flip_jbig2_byte,
        )?;
        self.all_jbig2_xor_zero &= matches!(mask_stream, MaskEncodedStream::Jbig2Seg39(_));
        match &mask_stream {
            MaskEncodedStream::Jbig2Seg39(b) | MaskEncodedStream::Flate1BitFallback(b) => {
                self.id_hasher.update(b);
            }
        }
        acc.packed_mask = Vec::new();

        let mask_id = self.alloc_ref();
        write_mask_xobject(&mut self.pdf, mask_id, &mask_stream, acc.width, acc.height);
        acc.xobjects.push((b"ImMask".to_vec(), mask_id));

        acc.content.save_state();
        acc.content.set_fill_rgb(0.0, 0.0, 0.0);
        acc.content
            .transform([acc.pt_w, 0.0, 0.0, acc.pt_h, 0.0, 0.0]);
        acc.content.x_object(Name(b"ImMask"));
        acc.content.restore_state();
        Ok(())
    }

    fn emit_mrc_three_layer_page(
        &mut self,
        acc: &mut StreamingPageAccumulator,
        colored_text_present: bool,
        fault_flip_jbig2_byte: Option<usize>,
    ) -> Result<(), PdfBuildError> {
        let ink_tone = if colored_text_present { 40u8 } else { 24u8 };
        flush_masked_downsample_carry(
            &mut acc.bg_carry,
            &mut acc.bg_low,
            &mut acc.bg_hole,
            None,
            acc.bg_w,
        );
        flush_masked_downsample_carry(
            &mut acc.fg_carry,
            &mut acc.fg_low,
            &mut acc.fg_hole,
            Some(&mut acc.fg_cnt),
            acc.fg_w,
        );

        let (fg_sub, target_fg_w, target_fg_h) = if colored_text_present {
            (ChromaSubsampling::Ycbcr444, acc.fg_w, acc.fg_h)
        } else {
            let s100 = (100.0 / acc.dpi_f).min(1.0);
            (
                ChromaSubsampling::Ycbcr420,
                ((acc.width as f32 * s100).round() as u32).max(8),
                ((acc.height as f32 * s100).round() as u32).max(8),
            )
        };

        let EncodedMrcLayers {
            mask: mask_stream,
            bg_jpeg,
            fg_jpeg,
            fg_w: final_fg_w,
            fg_h: final_fg_h,
        } = encode_mrc_layers_parallel(MrcLayerInputs {
            packed_mask: std::mem::take(&mut acc.packed_mask),
            bg_low: std::mem::take(&mut acc.bg_low),
            bg_hole: std::mem::take(&mut acc.bg_hole),
            fg_low: std::mem::take(&mut acc.fg_low),
            fg_hole: std::mem::take(&mut acc.fg_hole),
            fg_cnt: std::mem::take(&mut acc.fg_cnt),
            width: acc.width,
            height: acc.height,
            dpi: acc.dpi,
            bg_w: acc.bg_w,
            bg_h: acc.bg_h,
            fg_w: acc.fg_w,
            fg_h: acc.fg_h,
            target_fg_w,
            target_fg_h,
            ink_tone,
            fg_sub,
            fault_flip_jbig2_byte,
        })?;
        self.all_jbig2_xor_zero &= matches!(mask_stream, MaskEncodedStream::Jbig2Seg39(_));
        match &mask_stream {
            MaskEncodedStream::Jbig2Seg39(b) | MaskEncodedStream::Flate1BitFallback(b) => {
                self.id_hasher.update(b);
            }
        }
        self.id_hasher.update(&bg_jpeg);
        self.id_hasher.update(&fg_jpeg);

        let bg_id = self.alloc_ref();
        let mut bg_obj = self.pdf.image_xobject(bg_id, &bg_jpeg);
        bg_obj
            .width(acc.bg_w as i32)
            .height(acc.bg_h as i32)
            .bits_per_component(8)
            .color_space()
            .device_rgb();
        bg_obj.filter(Filter::DctDecode);
        bg_obj.finish();
        acc.xobjects.push((b"ImBg".to_vec(), bg_id));

        acc.content.save_state();
        acc.content
            .transform([acc.pt_w, 0.0, 0.0, acc.pt_h, 0.0, 0.0]);
        acc.content.x_object(Name(b"ImBg"));
        acc.content.restore_state();

        let mask_id = self.alloc_ref();
        write_mask_xobject(&mut self.pdf, mask_id, &mask_stream, acc.width, acc.height);

        let fg_id = self.alloc_ref();
        let mut fg_obj = self.pdf.image_xobject(fg_id, &fg_jpeg);
        fg_obj
            .width(final_fg_w as i32)
            .height(final_fg_h as i32)
            .bits_per_component(8)
            .color_space()
            .device_rgb();
        fg_obj.pair(Name(b"Mask"), mask_id);
        fg_obj.filter(Filter::DctDecode);
        fg_obj.finish();
        acc.xobjects.push((b"ImFg".to_vec(), fg_id));

        acc.content.save_state();
        acc.content
            .transform([acc.pt_w, 0.0, 0.0, acc.pt_h, 0.0, 0.0]);
        acc.content.x_object(Name(b"ImFg"));
        acc.content.restore_state();
        Ok(())
    }

    /// Streams a single page in `256`-row bands (`read_band(y_start, band_h, band_rgb8, band_mask)`),
    /// performing masked low-res box downsampling, striped harmonic fill, and lossless
    /// `Segment Type 39` `JBIG2` encoding.
    pub fn add_page_from_bands<F>(
        &mut self,
        meta: StreamingPdfPageMeta,
        mut read_band: F,
    ) -> Result<(), PdfBuildError>
    where
        F: FnMut(u32, u32, &mut [u8], &mut [u8]) -> Result<(), PdfBuildError>,
    {
        let is_strict_achromatic = is_mask_only_page(
            meta.achromatic_fraction,
            meta.max_bg_residual,
            meta.colored_text_present,
        );
        let mut acc = self.begin_page_stream(
            meta.width,
            meta.height,
            meta.dpi,
            meta.profile,
            is_strict_achromatic,
            Some(meta.colored_text_present),
        )?;

        let w = meta.width as usize;
        let max_band_px = w * (STREAM_BAND_ROWS.min(meta.height) as usize);
        let mut band_rgb8 = vec![0u8; max_band_px * 3];
        let mut band_mask = vec![0u8; max_band_px];
        let mut y_start = 0u32;
        while y_start < meta.height {
            let band_h = (meta.height - y_start).min(STREAM_BAND_ROWS);
            let px_len = w * (band_h as usize);
            let rgb_slice = &mut band_rgb8[..px_len * 3];
            let mask_slice = &mut band_mask[..px_len];
            read_band(y_start, band_h, rgb_slice, mask_slice)?;
            self.push_page_stream_band(&mut acc, y_start, band_h, rgb_slice, mask_slice)?;
            y_start += band_h;
        }

        self.finish_page_stream(
            acc,
            meta.max_bg_residual,
            meta.achromatic_fraction,
            meta.colored_text_present,
            &meta.text_spans,
            meta.fault_flip_jbig2_byte,
        )
    }
}

/// Builds a compliant `PDF/A-3u` (`ISO 19005-3`) document containing Profile A MRC or Profile B Forensic pages
/// by streaming each page in `256`-row bands through [`StreamingPdfA3uBuilder`].
pub fn build_pdfa_3u_document(
    title: &str,
    pages: &[PdfPageInput],
) -> Result<Vec<u8>, PdfBuildError> {
    build_pdfa_3u_document_with_attachments(title, pages, &[])
}

/// Builds a compliant `PDF/A-3u` (`ISO 19005-3`) document with optional `/AF` Associated Files.
pub fn build_pdfa_3u_document_with_attachments(
    title: &str,
    pages: &[PdfPageInput],
    attachments: &[PdfAttachment],
) -> Result<Vec<u8>, PdfBuildError> {
    if pages.is_empty() {
        return Err(PdfBuildError::EmptyPages);
    }

    let mut builder = StreamingPdfA3uBuilder::new(title);
    for att in attachments {
        builder.add_attachment(att.clone())?;
    }
    for page_in in pages {
        if page_in.width == 0 || page_in.height == 0 {
            return Err(PdfBuildError::InvalidDimensions(
                page_in.width,
                page_in.height,
            ));
        }
        let w = page_in.width as usize;
        let expected_rgb = w * (page_in.height as usize) * 3;
        let expected_mask = w * (page_in.height as usize);
        if page_in.rgb8.len() != expected_rgb
            || (page_in.profile == CaptureProfile::ProfileAMrc
                && page_in.mrc_mask.len() != expected_mask)
        {
            return Err(PdfBuildError::InvalidDimensions(
                page_in.width,
                page_in.height,
            ));
        }

        let meta = StreamingPdfPageMeta {
            width: page_in.width,
            height: page_in.height,
            dpi: page_in.dpi,
            profile: page_in.profile,
            max_bg_residual: page_in.max_bg_residual,
            achromatic_fraction: page_in.achromatic_fraction,
            colored_text_present: page_in.colored_text_present,
            text_spans: page_in.text_spans.clone(),
            fault_flip_jbig2_byte: page_in.fault_flip_jbig2_byte,
        };

        builder.add_page_from_bands(meta, |y_start, band_h, out_rgb, out_mask| {
            let start_px = (y_start as usize) * w;
            let len_px = (band_h as usize) * w;
            out_rgb.copy_from_slice(&page_in.rgb8[start_px * 3..(start_px + len_px) * 3]);
            if page_in.mrc_mask.len() == expected_mask {
                out_mask.copy_from_slice(&page_in.mrc_mask[start_px..start_px + len_px]);
            } else {
                out_mask.fill(0);
            }
            Ok(())
        })?;
    }

    builder.finish()
}
