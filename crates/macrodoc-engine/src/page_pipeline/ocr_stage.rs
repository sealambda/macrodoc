// SPDX-License-Identifier: MPL-2.0

//! ONNX OCR and document-layout execution stage: spooled tile-row read cache, CHW band
//! downsampling, figure exclusion masking, crop extraction/recognition, and OCR-backed PDF emission.

use std::collections::HashMap;

use macrodoc_imaging::{
    PdfBuildError, PdfTextSpan, StreamingPdfA3uBuilder, StreamingPdfPageMeta, TILE_VALID_PX,
    TileRect,
};
use macrodoc_ml::{
    DOC_LAYOUT_STATIC_HW, DocLayoutSession, OcrDetSession, OcrPipelineError, OcrRecSession,
    OcrToken, OrtRuntimeError, filter_figure_exclusions_against_ocr,
};
use macrodoc_vault::{AnonRamSlab, VolatileSpool};

use super::band_render::{StreamingBarcodeScanner, process_chunks_parallel};
use super::{
    MlPipelineOptions, PageStageResult, PipelineError, PipelineRuntime, PreparedPageJob,
    STREAM_BAND_ROWS, SpoolHandlesGuard,
};

struct SpooledTileEntry {
    rect: TileRect,
    rgb_handle: u64,
    mask_handle: u64,
}

/// Caches one decrypted tile row (`<= 4` tiles = `<= 16 MiB` @ 400 DPI) across its 4 `256`-row bands.
struct TileRowReadCache {
    cached_row_idx: Option<usize>,
    slabs: Vec<(TileRect, AnonRamSlab, AnonRamSlab)>,
}

struct BandReadRequest<'a> {
    doc_w: u32,
    y_start: u32,
    band_h: u32,
    figure_exclusions: &'a [[u32; 4]],
}

impl TileRowReadCache {
    fn new() -> Self {
        Self {
            cached_row_idx: None,
            slabs: Vec::new(),
        }
    }

    fn read_band(
        &mut self,
        spool: &VolatileSpool,
        tiles: &[SpooledTileEntry],
        req: BandReadRequest<'_>,
        band_rgb8: &mut [u8],
        band_mask: &mut [u8],
    ) -> Result<(), PdfBuildError> {
        let BandReadRequest {
            doc_w,
            y_start,
            band_h,
            figure_exclusions,
        } = req;
        let row_idx = (y_start / TILE_VALID_PX) as usize;
        if self.cached_row_idx != Some(row_idx) {
            self.slabs.clear();
            let row_y0 = (row_idx as u32) * TILE_VALID_PX;
            for entry in tiles {
                if entry.rect.y == row_y0 {
                    let rgb_slab = spool
                        .read_into_anon_slab(entry.rgb_handle)
                        .map_err(|e| PdfBuildError::Jpeg(format!("spool read rgb: {e}")))?;
                    let mask_slab = spool
                        .read_into_anon_slab(entry.mask_handle)
                        .map_err(|e| PdfBuildError::Jpeg(format!("spool read mask: {e}")))?;
                    self.slabs.push((entry.rect, rgb_slab, mask_slab));
                }
            }
            self.cached_row_idx = Some(row_idx);
        }

        band_rgb8.fill(255);
        band_mask.fill(0);
        let gw = doc_w as usize;

        for (rect, rgb_slab, mask_slab) in &self.slabs {
            let tw = rect.width as usize;
            let ox = rect.x as usize;
            let copy_w = tw.min(gw.saturating_sub(ox));
            let local_y0 = y_start.saturating_sub(rect.y) as usize;
            let rgb_bytes = rgb_slab.as_slice();
            let mask_bytes = mask_slab.as_slice();

            for ly in 0..band_h as usize {
                let tile_row = local_y0 + ly;
                if tile_row >= rect.height as usize {
                    break;
                }
                let src_off = tile_row * tw;
                let dst_off = ly * gw + ox;
                band_mask[dst_off..dst_off + copy_w]
                    .copy_from_slice(&mask_bytes[src_off..src_off + copy_w]);
                band_rgb8[dst_off * 3..(dst_off + copy_w) * 3]
                    .copy_from_slice(&rgb_bytes[src_off * 3..(src_off + copy_w) * 3]);
            }
        }

        if !figure_exclusions.is_empty() {
            apply_figure_exclusions_to_band(band_mask, doc_w, y_start, band_h, figure_exclusions);
        }

        Ok(())
    }
}

fn apply_figure_exclusions_to_band(
    band_mask: &mut [u8],
    doc_w: u32,
    y_start: u32,
    band_h: u32,
    figure_exclusions: &[[u32; 4]],
) {
    let gw = doc_w as usize;
    for ly in 0..band_h {
        let gy = y_start + ly;
        for &[fx0, fy0, fx1, fy1] in figure_exclusions {
            if gy < fy0 || gy > fy1 {
                continue;
            }
            let x0 = fx0.min(doc_w) as usize;
            let x1 = fx1.min(doc_w) as usize;
            if x1 > x0 {
                let off = (ly as usize) * gw + x0;
                band_mask[off..off + (x1 - x0)].fill(0);
            }
        }
    }
}

/// Accumulates downsampled `[3, dst_h, dst_w]` RGB CHW `f32` directly from streaming 256-row bands
/// without ever allocating a full-frame RGB8 buffer.
struct StreamingChwAccumulator {
    dst_w: usize,
    dst_h: usize,
    chw: Vec<f32>,
}

impl StreamingChwAccumulator {
    fn new(dst_w: usize, dst_h: usize) -> Self {
        Self {
            dst_w,
            dst_h,
            chw: vec![0.0f32; 3 * dst_h * dst_w],
        }
    }

    fn ingest_band(&mut self, band_rgb8: &[u8], doc_w: u32, doc_h: u32, y_start: u32, band_h: u32) {
        let plane = self.dst_w * self.dst_h;
        let y_end = y_start + band_h;
        for dy in 0..self.dst_h {
            let sy = ((dy * doc_h as usize) / self.dst_h.max(1))
                .min(doc_h.saturating_sub(1) as usize) as u32;
            if sy < y_start || sy >= y_end {
                continue;
            }
            let ly = (sy - y_start) as usize;
            let row_off = ly * doc_w as usize * 3;
            for dx in 0..self.dst_w {
                let sx = ((dx * doc_w as usize) / self.dst_w.max(1))
                    .min(doc_w.saturating_sub(1) as usize);
                let px = row_off + sx * 3;
                for ch in 0..3 {
                    self.chw[ch * plane + dy * self.dst_w + dx] =
                        (band_rgb8[px + ch] as f32) / 255.0;
                }
            }
        }
    }
}

pub(super) struct OcrLayoutSessions {
    det: Option<OcrDetSession>,
    rec: Option<OcrRecSession>,
    layout: Option<DocLayoutSession>,
}

impl OcrLayoutSessions {
    pub(super) fn load(ml_opts: &MlPipelineOptions) -> Result<Self, PipelineError> {
        let det = match OcrDetSession::load(&ml_opts.ort, None) {
            Ok(s) => Some(s),
            Err(OcrPipelineError::ModelPackNotInstalled(_)) => None,
            Err(other) => return Err(PipelineError::Ocr(other)),
        };
        let rec = match OcrRecSession::load(&ml_opts.ort, ml_opts.ocr_session.clone(), None, None) {
            Ok(s) => Some(s),
            Err(OcrPipelineError::ModelPackNotInstalled(_)) => None,
            Err(other) => return Err(PipelineError::Ocr(other)),
        };
        let layout = match DocLayoutSession::load(&ml_opts.ort, None) {
            Ok(s) => Some(s),
            Err(OrtRuntimeError::ModelPackNotInstalled(_)) => None,
            Err(other) => return Err(PipelineError::Ocr(OcrPipelineError::OrtRuntime(other))),
        };
        Ok(Self { det, rec, layout })
    }

    pub(super) fn ocr_active(&self) -> bool {
        self.det.is_some() && self.rec.is_some()
    }
}

fn spool_page_tiles_for_ocr(
    rt: &mut PipelineRuntime<'_>,
    job: &PreparedPageJob,
    tile_rects: &[TileRect],
    page_tile_guard: &mut SpoolHandlesGuard<'_>,
) -> Result<(Vec<SpooledTileEntry>, f32, f32, bool), PipelineError> {
    let mut spooled_tiles = Vec::with_capacity(tile_rects.len());
    let mut max_bg_residual = 0.0f32;
    let mut achrom_weighted_sum = 0.0f64;
    let mut colored_text = false;
    let mut t_idx = 0usize;

    let mut row_y = 0u32;
    while row_y < job.doc_h {
        let row_h = (job.doc_h - row_y).min(TILE_VALID_PX);
        let row_tiles: Vec<TileRect> = tile_rects
            .iter()
            .copied()
            .filter(|r| r.y == row_y)
            .collect();
        let band_rect = TileRect {
            x: 0,
            y: row_y,
            width: job.doc_w,
            height: row_h,
            halo_px: macrodoc_imaging::TILE_HALO_PX,
        };
        let _slot = rt.tile_scheduler.acquire_slot();
        let outputs = process_chunks_parallel(rt.spool, job, band_rect, row_tiles)?;
        for cpu_out in outputs {
            let px_area = (cpu_out.rect.width as f64) * (cpu_out.rect.height as f64);
            max_bg_residual = max_bg_residual.max(cpu_out.stats.max_bg_residual);
            achrom_weighted_sum += (cpu_out.stats.achromatic_fraction as f64) * px_area;
            colored_text |= cpu_out.stats.colored_text_present;

            let rgb_handle = rt.spool.write_encrypted(
                &format!("pdf_p{}_t{t_idx}_rgb", job.tag_id),
                &cpu_out.strip_rgb8,
            )?;
            page_tile_guard.handles.push(rgb_handle);
            let mask_handle = rt.spool.write_encrypted(
                &format!("pdf_p{}_t{t_idx}_mask", job.tag_id),
                &cpu_out.strip_mrc_mask,
            )?;
            page_tile_guard.handles.push(mask_handle);
            spooled_tiles.push(SpooledTileEntry {
                rect: cpu_out.rect,
                rgb_handle,
                mask_handle,
            });
            t_idx += 1;
        }
        row_y += row_h;
    }

    let total_px = ((job.doc_w as f64) * (job.doc_h as f64)).max(1.0);
    Ok((
        spooled_tiles,
        max_bg_residual,
        (achrom_weighted_sum / total_px) as f32,
        colored_text,
    ))
}

fn extract_ocr_crops_from_bands(
    spool: &VolatileSpool,
    spooled_tiles: &[SpooledTileEntry],
    row_cache: &mut TileRowReadCache,
    job: &PreparedPageJob,
    ocr_boxes: &[[u32; 4]],
    scratch: (&mut [u8], &mut [u8]),
) -> Result<HashMap<usize, Vec<u8>>, PipelineError> {
    let (scratch_rgb, scratch_mask) = scratch;
    let w_usize = job.doc_w as usize;
    let mut crops: HashMap<usize, Vec<u8>> = HashMap::new();
    for (b_idx, &[x0, y0, x1, y1]) in ocr_boxes.iter().enumerate() {
        let cw = x1.saturating_sub(x0) as usize;
        let ch = y1.saturating_sub(y0) as usize;
        if cw > 0 && ch > 0 {
            crops.insert(b_idx, vec![255u8; cw * ch * 3]);
        }
    }

    let mut y_cur = 0u32;
    while y_cur < job.doc_h {
        let band_h = (job.doc_h - y_cur).min(STREAM_BAND_ROWS);
        let px_len = w_usize * (band_h as usize);
        let band_rgb = &mut scratch_rgb[..px_len * 3];
        let band_mask = &mut scratch_mask[..px_len];
        row_cache.read_band(
            spool,
            spooled_tiles,
            BandReadRequest {
                doc_w: job.doc_w,
                y_start: y_cur,
                band_h,
                figure_exclusions: &[],
            },
            band_rgb,
            band_mask,
        )?;
        let y_end = y_cur + band_h;
        for (b_idx, &[x0, y0, x1, y1]) in ocr_boxes.iter().enumerate() {
            let oy0 = y0.max(y_cur);
            let oy1 = y1.min(y_end);
            if oy1 <= oy0 {
                continue;
            }
            let Some(buf) = crops.get_mut(&b_idx) else {
                continue;
            };
            let cw = (x1 - x0) as usize;
            for gy in oy0..oy1 {
                let band_row = (gy - y_cur) as usize;
                let crop_row = (gy - y0) as usize;
                let src_off = (band_row * w_usize + x0 as usize) * 3;
                let dst_off = crop_row * cw * 3;
                buf[dst_off..dst_off + cw * 3]
                    .copy_from_slice(&band_rgb[src_off..src_off + cw * 3]);
            }
        }
        y_cur += band_h;
    }

    Ok(crops)
}

fn recognize_ocr_crops(
    rec: &mut OcrRecSession,
    job: &PreparedPageJob,
    ocr_boxes: &[[u32; 4]],
    mut crops: HashMap<usize, Vec<u8>>,
    page_text_spans: &mut Vec<PdfTextSpan>,
) -> Result<(String, Vec<OcrToken>), PipelineError> {
    let mut page_plain_text = String::new();
    let mut page_tokens = Vec::new();
    let mut char_cursor = 0usize;
    let mut next_ro_id = 0u32;

    for (b_idx, &[x0, y0, x1, y1]) in ocr_boxes.iter().enumerate() {
        let Some(crop_rgb) = crops.remove(&b_idx) else {
            continue;
        };
        let cw = x1 - x0;
        let ch = y1 - y0;
        let bbox_norm = [
            (x0 as f32) / (job.doc_w.max(1) as f32),
            (y0 as f32) / (job.doc_h.max(1) as f32),
            (x1 as f32) / (job.doc_w.max(1) as f32),
            (y1 as f32) / (job.doc_h.max(1) as f32),
        ];
        let crop_tokens = rec.recognize_crop_tokens_with_perturbations(
            &crop_rgb,
            cw,
            ch,
            bbox_norm,
            &mut next_ro_id,
            &mut char_cursor,
        )?;
        for mut tok in crop_tokens {
            if tok.text.is_empty() {
                continue;
            }
            if job.glare_occluded {
                tok.glare_occluded = true;
            }
            if !page_plain_text.is_empty() {
                page_plain_text.push(' ');
            }
            page_plain_text.push_str(&tok.text);
            page_text_spans.push(PdfTextSpan {
                text: tok.text.clone(),
                bbox_norm: tok.bbox_norm,
            });
            page_tokens.push(tok);
        }
    }

    Ok((page_plain_text, page_tokens))
}

pub(super) fn process_page_with_ocr(
    rt: &mut PipelineRuntime<'_>,
    job: &PreparedPageJob,
    tile_rects: &[TileRect],
    sessions: &mut OcrLayoutSessions,
    pdf_builder: &mut StreamingPdfA3uBuilder,
) -> Result<PageStageResult, PipelineError> {
    let w_usize = job.doc_w as usize;
    let mut page_tile_guard = SpoolHandlesGuard::new(rt.spool);
    let (spooled_tiles, max_bg_residual, achromatic_fraction, colored_text) =
        spool_page_tiles_for_ocr(rt, job, tile_rects, &mut page_tile_guard)?;
    let processed_tiles = spooled_tiles.len();

    let mut row_cache = TileRowReadCache::new();
    let mut layout_acc = sessions
        .layout
        .as_ref()
        .map(|_| StreamingChwAccumulator::new(DOC_LAYOUT_STATIC_HW.1, DOC_LAYOUT_STATIC_HW.0));
    let mut det_acc = Some(StreamingChwAccumulator::new(960, 960));

    let max_band_px = w_usize * (STREAM_BAND_ROWS.min(job.doc_h) as usize);
    let mut scratch_rgb = vec![0u8; max_band_px * 3];
    let mut scratch_mask = vec![0u8; max_band_px];
    let mut barcode_scanner =
        StreamingBarcodeScanner::new(job.doc_w, job.doc_h, job.barcode_hint_bbox_norm);

    let mut y_start = 0u32;
    while y_start < job.doc_h {
        let band_h = (job.doc_h - y_start).min(STREAM_BAND_ROWS);
        let px_len = w_usize * (band_h as usize);
        let band_rgb = &mut scratch_rgb[..px_len * 3];
        let band_mask = &mut scratch_mask[..px_len];
        row_cache.read_band(
            rt.spool,
            &spooled_tiles,
            BandReadRequest {
                doc_w: job.doc_w,
                y_start,
                band_h,
                figure_exclusions: &[],
            },
            band_rgb,
            band_mask,
        )?;
        if let Some(acc) = layout_acc.as_mut() {
            acc.ingest_band(band_rgb, job.doc_w, job.doc_h, y_start, band_h);
        }
        if let Some(acc) = det_acc.as_mut() {
            acc.ingest_band(band_rgb, job.doc_w, job.doc_h, y_start, band_h);
        }
        barcode_scanner.ingest_band(band_rgb, w_usize, y_start, band_h);
        y_start += band_h;
    }

    let found_barcode = barcode_scanner
        .finish_and_decode()
        .or_else(|| job.source_barcode.clone());
    let mut figure_exclusions: Vec<[u32; 4]> = Vec::new();
    let mut page_tokens: Vec<OcrToken> = Vec::new();
    let mut page_plain_text = String::new();
    let mut page_text_spans = job.extra_text_spans.clone();

    if let (Some(det), Some(rec), Some(det_chw)) =
        (sessions.det.as_mut(), sessions.rec.as_mut(), det_acc.take())
    {
        let ocr_boxes = det.detect_boxes_from_chw_960(&det_chw.chw, job.doc_w, job.doc_h, 0.30)?;
        if let (Some(layout), Some(layout_chw)) = (sessions.layout.as_mut(), layout_acc.take()) {
            let dets = layout
                .run(&layout_chw.chw, job.doc_w, job.doc_h, 0.50)
                .map_err(|e| PipelineError::Ocr(OcrPipelineError::OrtRuntime(e)))?;
            figure_exclusions = filter_figure_exclusions_against_ocr(&dets, &ocr_boxes);
        }
        if !ocr_boxes.is_empty() {
            let crops = extract_ocr_crops_from_bands(
                rt.spool,
                &spooled_tiles,
                &mut row_cache,
                job,
                &ocr_boxes,
                (&mut scratch_rgb, &mut scratch_mask),
            )?;
            (page_plain_text, page_tokens) =
                recognize_ocr_crops(rec, job, &ocr_boxes, crops, &mut page_text_spans)?;
        }
    }

    if let Some(ref bc) = found_barcode
        && let Some(span) = super::barcode_text_span_if_searchable(bc, job.barcode_hint_bbox_norm)
    {
        page_text_spans.push(span);
    }

    let meta = StreamingPdfPageMeta {
        width: job.doc_w,
        height: job.doc_h,
        dpi: job.dpi,
        profile: job.profile,
        max_bg_residual,
        achromatic_fraction,
        colored_text_present: colored_text,
        text_spans: page_text_spans.clone(),
        fault_flip_jbig2_byte: None,
    };
    pdf_builder.add_page_from_bands(meta, |y_s, band_h, band_rgb8, band_mask| {
        row_cache.read_band(
            rt.spool,
            &spooled_tiles,
            BandReadRequest {
                doc_w: job.doc_w,
                y_start: y_s,
                band_h,
                figure_exclusions: &figure_exclusions,
            },
            band_rgb8,
            band_mask,
        )
    })?;

    Ok(PageStageResult {
        decoded_barcode: found_barcode,
        ocr_text: page_plain_text,
        ocr_tokens: page_tokens,
        text_spans: page_text_spans,
        processed_tiles,
    })
}
