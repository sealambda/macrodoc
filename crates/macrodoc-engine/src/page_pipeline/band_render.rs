// SPDX-License-Identifier: MPL-2.0

//! Parallel band/tile CPU rendering, streaming luma barcode proxy downsampling, and the
//! zero-spool direct band-to-PDF fast path (`AGENTS.md §7`, `§10`).

use std::sync::Arc;

use macrodoc_imaging::tile_pipeline::{
    ProcessedTileOutput, RawImageView, SourceImageView, TilePassAux, compute_tile_source_bounds,
    extract_nv12_window_rgb8, process_document_tile_source, process_document_tile_with_origin,
    run_parallel_jobs,
};
use macrodoc_imaging::{
    BackwardDisplacementGrid, CaptureProfile, EnhancementParams, IlluminationGrid,
    StreamingPdfA3uBuilder, TileRect,
};
use macrodoc_ml::{DecodedBarcode, decode_barcodes_with_consensus};
use macrodoc_vault::{SpoolError, VolatileSpool};

use super::{
    PageSource, PageStageResult, PipelineError, PipelineRuntime, PreparedPageJob, STREAM_BAND_ROWS,
    STREAM_CHUNK_PX,
};

const BARCODE_SCAN_MAX_W: u32 = 1024;
const BARCODE_HINT_PAD_NORM: f32 = 0.06;

fn assemble_spooled_rgb_window_for_band(
    spool: &VolatileSpool,
    source: &PageSource,
    src_w: u32,
    src_h: u32,
    grid: &BackwardDisplacementGrid,
    band_rect: TileRect,
) -> Result<(u32, u32, Arc<Vec<u8>>), SpoolError> {
    let (_wx0, win_y0, _ww, win_h) = compute_tile_source_bounds(grid, src_w, src_h, band_rect);
    let win_y1 = (win_y0 + win_h - 1).min(src_h.saturating_sub(1));
    let mut win_rgb = vec![255u8; (src_w as usize) * (win_h as usize) * 3];
    let row_bytes = (src_w as usize) * 3;
    let uv_row_stride = (src_w as usize).div_ceil(2) * 2;

    match source {
        PageSource::SpooledRgb8Strips(strips) => {
            for strip in strips {
                let s_y0 = strip.y_start;
                let s_y1 = strip.y_start + strip.rows - 1;
                if s_y1 < win_y0 || s_y0 > win_y1 {
                    continue;
                }
                let slab = spool.read_into_anon_slab(strip.spool_handle)?;
                let src_bytes = slab.as_slice();
                let copy_y0 = s_y0.max(win_y0);
                let copy_y1 = s_y1.min(win_y1);
                for gy in copy_y0..=copy_y1 {
                    let src_row = (gy - s_y0) as usize;
                    let dst_row = (gy - win_y0) as usize;
                    win_rgb[dst_row * row_bytes..(dst_row + 1) * row_bytes].copy_from_slice(
                        &src_bytes[src_row * row_bytes..(src_row + 1) * row_bytes],
                    );
                }
            }
        }
        PageSource::SpooledNv12Strips {
            strips,
            video_range,
        } => {
            for strip in strips {
                let s_y0 = strip.y_start;
                let s_y1 = strip.y_start + strip.rows - 1;
                if s_y1 < win_y0 || s_y0 > win_y1 {
                    continue;
                }
                let slab = spool.read_into_anon_slab(strip.spool_handle)?;
                let raw = slab.as_slice();
                let y_len = (src_w as usize) * (strip.rows as usize);
                let y_bytes = &raw[..y_len];
                let uv_bytes = &raw[y_len..];
                let copy_y0 = s_y0.max(win_y0);
                let copy_y1 = s_y1.min(win_y1);
                let local_y0 = copy_y0 - s_y0;
                let local_h = copy_y1 - copy_y0 + 1;
                let conv = extract_nv12_window_rgb8(
                    y_bytes,
                    src_w as usize,
                    uv_bytes,
                    uv_row_stride,
                    *video_range,
                    (0, local_y0, src_w, local_h),
                );
                let dst_off = ((copy_y0 - win_y0) as usize) * row_bytes;
                win_rgb[dst_off..dst_off + conv.len()].copy_from_slice(&conv);
            }
        }
        PageSource::ResidentNv12 { .. } | PageSource::ResidentRgb8(_) => {}
    }
    Ok((win_y0, win_h, Arc::new(win_rgb)))
}

pub(super) fn process_chunks_parallel(
    spool: &VolatileSpool,
    job: &PreparedPageJob,
    band_rect: TileRect,
    chunk_rects: Vec<TileRect>,
) -> Result<Vec<ProcessedTileOutput>, PipelineError> {
    let src_w = job.src_w;
    let src_h = job.src_h;
    let grid = Arc::clone(&job.grid);
    let illum = Arc::clone(&job.illum);
    let enhancement = job.enhancement;

    match &job.source {
        PageSource::ResidentNv12 {
            y_plane,
            uv_plane,
            video_range,
        } => {
            let y_plane = Arc::clone(y_plane);
            let uv_plane = Arc::clone(uv_plane);
            let video_range = *video_range;
            let uv_stride = (src_w as usize).div_ceil(2) * 2;
            Ok(run_parallel_jobs(chunk_rects, move |rect| {
                let view = SourceImageView::Nv12 {
                    width: src_w,
                    height: src_h,
                    y_plane: y_plane.as_slice(),
                    y_stride: src_w as usize,
                    uv_plane: uv_plane.as_slice(),
                    uv_stride,
                    video_range,
                };
                process_document_tile_source(
                    view,
                    &grid,
                    &illum,
                    &enhancement,
                    rect,
                    &TilePassAux::default(),
                )
            }))
        }
        PageSource::ResidentRgb8(rgb_buf) => {
            let rgb_buf = Arc::clone(rgb_buf);
            Ok(run_parallel_jobs(chunk_rects, move |rect| {
                let view = RawImageView {
                    width: src_w,
                    height: src_h,
                    channels: 3,
                    data: rgb_buf.as_slice(),
                };
                process_document_tile_with_origin(
                    view,
                    [0.0, 0.0],
                    &grid,
                    &illum,
                    &enhancement,
                    rect,
                    &TilePassAux::default(),
                )
            }))
        }
        PageSource::SpooledNv12Strips { .. } | PageSource::SpooledRgb8Strips(_) => {
            let (win_y0, win_h, win_rgb) = assemble_spooled_rgb_window_for_band(
                spool,
                &job.source,
                src_w,
                src_h,
                &job.grid,
                band_rect,
            )?;
            let origin = [0.0, win_y0 as f32];
            Ok(run_parallel_jobs(chunk_rects, move |rect| {
                let view = RawImageView {
                    width: src_w,
                    height: win_h,
                    channels: 3,
                    data: win_rgb.as_slice(),
                };
                process_document_tile_with_origin(
                    view,
                    origin,
                    &grid,
                    &illum,
                    &enhancement,
                    rect,
                    &TilePassAux::default(),
                )
            }))
        }
    }
}

fn rgb8_to_luma_row(rgb_row: &[u8], out_luma_row: &mut [u8]) {
    for (dst, px) in out_luma_row
        .iter_mut()
        .zip(rgb_row.as_chunks::<3>().0.iter())
    {
        *dst = ((px[0] as u32 * 54 + px[1] as u32 * 183 + px[2] as u32 * 19) >> 8) as u8;
    }
}

/// Accumulates a bounded `<= 1024 px`-wide box-averaged grayscale image directly from
/// streaming bands (`<= 1.25 MiB` @ 4096×5120) so `rxing` runs once per page or ROI instead
/// of scanning 160 full-resolution sub-crops.
struct StreamingLumaDownsampler {
    src_w: usize,
    src_h: usize,
    dst_w: usize,
    dst_h: usize,
    x_map: Vec<u16>,
    row_sum: Vec<u32>,
    row_cnt: Vec<u32>,
    cur_dy: Option<usize>,
    luma: Vec<u8>,
}

impl StreamingLumaDownsampler {
    fn new(src_w: u32, src_h: u32, max_w: u32) -> Self {
        let sw = src_w.max(1) as usize;
        let sh = src_h.max(1) as usize;
        let (dw, dh) = if src_w <= max_w {
            (sw, sh)
        } else {
            let dw = max_w.max(16) as usize;
            let dh = (((src_h as u64) * (dw as u64)) / (src_w.max(1) as u64)).max(16) as usize;
            (dw, dh)
        };
        let x_map = if dw == sw {
            Vec::new()
        } else {
            (0..sw)
                .map(|sx| (((sx * dw) / sw).min(dw - 1)) as u16)
                .collect()
        };
        Self {
            src_w: sw,
            src_h: sh,
            dst_w: dw,
            dst_h: dh,
            x_map,
            row_sum: if dw == sw && dh == sh {
                Vec::new()
            } else {
                vec![0u32; dw]
            },
            row_cnt: if dw == sw && dh == sh {
                Vec::new()
            } else {
                vec![0u32; dw]
            },
            cur_dy: None,
            luma: vec![255u8; dw * dh],
        }
    }

    fn flush_current_row(&mut self) {
        if let Some(dy) = self.cur_dy {
            let out_row = &mut self.luma[dy * self.dst_w..(dy + 1) * self.dst_w];
            for dx in 0..self.dst_w {
                if let Some(cnt) = std::num::NonZeroU32::new(self.row_cnt[dx]) {
                    out_row[dx] = (self.row_sum[dx] / cnt) as u8;
                }
            }
            self.row_sum.fill(0);
            self.row_cnt.fill(0);
        }
    }

    fn ingest_row(&mut self, gy: usize, rgb_row: &[u8]) {
        if gy >= self.src_h {
            return;
        }
        if self.dst_w == self.src_w && self.dst_h == self.src_h {
            let out_row = &mut self.luma[gy * self.dst_w..(gy + 1) * self.dst_w];
            rgb8_to_luma_row(rgb_row, out_row);
            return;
        }
        let dy = ((gy * self.dst_h) / self.src_h).min(self.dst_h - 1);
        if self.cur_dy != Some(dy) {
            self.flush_current_row();
            self.cur_dy = Some(dy);
        }
        for (sx, px) in rgb_row
            .as_chunks::<3>()
            .0
            .iter()
            .take(self.src_w)
            .enumerate()
        {
            let dx = if self.x_map.is_empty() {
                sx
            } else {
                self.x_map[sx] as usize
            };
            let y = (px[0] as u32 * 54 + px[1] as u32 * 183 + px[2] as u32 * 19) >> 8;
            self.row_sum[dx] += y;
            self.row_cnt[dx] += 1;
        }
    }

    fn finish(mut self) -> (Vec<u8>, usize, usize) {
        self.flush_current_row();
        (self.luma, self.dst_w, self.dst_h)
    }
}

pub(super) struct StreamingBarcodeScanner {
    roi_x0: usize,
    roi_x1: usize,
    roi_y0: usize,
    roi_y1: usize,
    downsampler: StreamingLumaDownsampler,
}

impl StreamingBarcodeScanner {
    pub(super) fn new(doc_w: u32, doc_h: u32, hint_bbox_norm: Option<[f32; 4]>) -> Self {
        if let Some([u0, v0, u1, v1]) = hint_bbox_norm {
            let pu0 = (u0.min(u1) - BARCODE_HINT_PAD_NORM).clamp(0.0, 1.0);
            let pv0 = (v0.min(v1) - BARCODE_HINT_PAD_NORM).clamp(0.0, 1.0);
            let pu1 = (u0.max(u1) + BARCODE_HINT_PAD_NORM).clamp(0.0, 1.0);
            let pv1 = (v0.max(v1) + BARCODE_HINT_PAD_NORM).clamp(0.0, 1.0);
            let x0 = ((pu0 * doc_w as f32).floor() as u32).min(doc_w);
            let y0 = ((pv0 * doc_h as f32).floor() as u32).min(doc_h);
            let x1 = ((pu1 * doc_w as f32).ceil() as u32).min(doc_w);
            let y1 = ((pv1 * doc_h as f32).ceil() as u32).min(doc_h);
            let cw = x1.saturating_sub(x0);
            let ch = y1.saturating_sub(y0);
            if cw >= 16 && ch >= 16 {
                return Self {
                    roi_x0: x0 as usize,
                    roi_x1: x1 as usize,
                    roi_y0: y0 as usize,
                    roi_y1: y1 as usize,
                    downsampler: StreamingLumaDownsampler::new(cw, ch, BARCODE_SCAN_MAX_W),
                };
            }
        }
        Self {
            roi_x0: 0,
            roi_x1: doc_w as usize,
            roi_y0: 0,
            roi_y1: doc_h as usize,
            downsampler: StreamingLumaDownsampler::new(doc_w, doc_h, BARCODE_SCAN_MAX_W),
        }
    }

    pub(super) fn ingest_band(&mut self, band_rgb: &[u8], doc_w: usize, y_start: u32, band_h: u32) {
        let band_y0 = y_start as usize;
        let band_y1 = band_y0 + band_h as usize;
        let oy0 = band_y0.max(self.roi_y0);
        let oy1 = band_y1.min(self.roi_y1);
        if oy1 <= oy0 {
            return;
        }
        for gy in oy0..oy1 {
            let local_y = gy - band_y0;
            let row_start = (local_y * doc_w + self.roi_x0) * 3;
            let row_end = (local_y * doc_w + self.roi_x1) * 3;
            self.downsampler
                .ingest_row(gy - self.roi_y0, &band_rgb[row_start..row_end]);
        }
    }

    pub(super) fn finish_and_decode(self) -> Option<DecodedBarcode> {
        let (luma, w, h) = self.downsampler.finish();
        if w < 16 || h < 16 {
            return None;
        }
        decode_barcodes_with_consensus(&luma, w, h, None)
    }
}

fn build_band_chunk_rects(doc_w: u32, band_y: u32, band_h: u32) -> Vec<TileRect> {
    let mut chunk_rects = Vec::new();
    let mut x = 0u32;
    while x < doc_w {
        let cw = (doc_w - x).min(STREAM_CHUNK_PX);
        chunk_rects.push(TileRect {
            x,
            y: band_y,
            width: cw,
            height: band_h,
            halo_px: macrodoc_imaging::TILE_HALO_PX,
        });
        x += cw;
    }
    chunk_rects
}

fn copy_chunk_output_into_strip(
    out: &ProcessedTileOutput,
    bh: usize,
    w_usize: usize,
    strip_rgb: &mut [u8],
    strip_mask: &mut [u8],
) {
    let cw = out.rect.width as usize;
    let ox = out.rect.x as usize;
    for ly in 0..bh {
        let src_off = ly * cw;
        let dst_off = ly * w_usize + ox;
        strip_mask[dst_off..dst_off + cw]
            .copy_from_slice(&out.strip_mrc_mask[src_off..src_off + cw]);
        strip_rgb[dst_off * 3..(dst_off + cw) * 3]
            .copy_from_slice(&out.strip_rgb8[src_off * 3..(src_off + cw) * 3]);
    }
}

/// Single-pass direct band streaming (`AGENTS.md §7`): computes 256-row bands as parallel
/// 256x256 chunks on persistent workers and feeds reusable band buffers straight into the
/// barcode proxy + `StreamingPdfA3uBuilder` with zero output tile flash spooling.
pub(super) fn process_page_direct_band_stream(
    rt: &mut PipelineRuntime<'_>,
    job: &PreparedPageJob,
    tile_count: usize,
    pdf_builder: &mut StreamingPdfA3uBuilder,
) -> Result<PageStageResult, PipelineError> {
    let w_usize = job.doc_w as usize;
    let mut page_acc =
        pdf_builder.begin_page_stream(job.doc_w, job.doc_h, job.dpi, job.profile, false, None)?;
    let mut barcode_scanner =
        StreamingBarcodeScanner::new(job.doc_w, job.doc_h, job.barcode_hint_bbox_norm);
    let max_strip_rows = STREAM_BAND_ROWS.min(job.doc_h) as usize;
    let mut strip_rgb = vec![0u8; w_usize * max_strip_rows * 3];
    let mut strip_mask = vec![0u8; w_usize * max_strip_rows];
    let mut max_bg_residual = 0.0f32;
    let mut achrom_weighted_sum = 0.0f64;
    let mut colored_text = false;

    let mut band_y = 0u32;
    while band_y < job.doc_h {
        let _slot = rt.tile_scheduler.acquire_slot();
        let band_h = (job.doc_h - band_y).min(STREAM_BAND_ROWS);
        let chunk_rects = build_band_chunk_rects(job.doc_w, band_y, band_h);
        let band_rect = TileRect {
            x: 0,
            y: band_y,
            width: job.doc_w,
            height: band_h,
            halo_px: macrodoc_imaging::TILE_HALO_PX,
        };
        let outputs = process_chunks_parallel(rt.spool, job, band_rect, chunk_rects)?;
        let bh = band_h as usize;
        for out in &outputs {
            let px_area = (out.rect.width as f64) * (out.rect.height as f64);
            max_bg_residual = max_bg_residual.max(out.stats.max_bg_residual);
            achrom_weighted_sum += (out.stats.achromatic_fraction as f64) * px_area;
            colored_text |= out.stats.colored_text_present;
            copy_chunk_output_into_strip(out, bh, w_usize, &mut strip_rgb, &mut strip_mask);
        }

        let px_len = w_usize * bh;
        let sub_rgb = &strip_rgb[..px_len * 3];
        let sub_mask = &strip_mask[..px_len];
        barcode_scanner.ingest_band(sub_rgb, w_usize, band_y, band_h);
        pdf_builder.push_page_stream_band(&mut page_acc, band_y, band_h, sub_rgb, sub_mask)?;
        band_y += band_h;
    }

    let found_barcode = barcode_scanner
        .finish_and_decode()
        .or_else(|| job.source_barcode.clone());
    let mut page_text_spans = job.extra_text_spans.clone();
    if let Some(ref bc) = found_barcode
        && let Some(span) = super::barcode_text_span_if_searchable(bc, job.barcode_hint_bbox_norm)
    {
        page_text_spans.push(span);
    }

    let total_px = ((job.doc_w as f64) * (job.doc_h as f64)).max(1.0);
    pdf_builder.finish_page_stream(
        page_acc,
        max_bg_residual,
        (achrom_weighted_sum / total_px) as f32,
        colored_text,
        &page_text_spans,
        None,
    )?;

    Ok(PageStageResult {
        decoded_barcode: found_barcode,
        ocr_text: String::new(),
        ocr_tokens: Vec::new(),
        text_spans: page_text_spans,
        processed_tiles: tile_count,
    })
}

/// Renders a pixel-aligned Before/After RGBA8 preview pair (`<= max_dim` px on long edge) on demand
/// directly from ANY [`PageSource`] variant (`ResidentNv12`, `SpooledNv12Strips`, `ResidentRgb8`,
/// `SpooledRgb8Strips`) through the page's exact [`BackwardDisplacementGrid`] (`Override A2`).
///
/// - **Before (raw):** uses a unit `IlluminationGrid` + `ProfileBForensic` through the identical
///   6×6 Lanczos-3 gather so every pixel aligns 1:1 with zero photometric normalization.
/// - **After (processed):** uses the page's real `illum` + `profile` on the identical source/grid.
pub fn render_aligned_compare_pair_rgba8(
    spool: &VolatileSpool,
    source: &PageSource,
    src_dims: [u32; 2],
    grid: &BackwardDisplacementGrid,
    illum: &IlluminationGrid,
    profile: CaptureProfile,
    max_dim: u32,
) -> Result<(Vec<u8>, Vec<u8>, u32, u32), PipelineError> {
    let [src_w, src_h] = src_dims;
    let doc_w = grid.output_doc_width.max(1);
    let doc_h = grid.output_doc_height.max(1);
    let long_edge = doc_w.max(doc_h);
    let cap = max_dim.clamp(64, 1536);
    let (out_w, out_h) = if long_edge <= cap {
        (doc_w, doc_h)
    } else {
        let scale = (cap as f32) / (long_edge as f32);
        (
            ((doc_w as f32) * scale).round().max(16.0) as u32,
            ((doc_h as f32) * scale).round().max(16.0) as u32,
        )
    };
    let scaled_grid = Arc::new(BackwardDisplacementGrid {
        width: grid.width,
        height: grid.height,
        output_doc_width: out_w,
        output_doc_height: out_h,
        coords_xy: grid.coords_xy.clone(),
        crease_mask: grid.crease_mask.clone(),
        min_det_j: grid.min_det_j,
    });
    let unit_illum = Arc::new(IlluminationGrid {
        width: 2,
        height: 2,
        rgb_linear: vec![1.0f32; 2 * 2 * 3],
    });
    let raw_params = EnhancementParams {
        profile: CaptureProfile::ProfileBForensic,
        white_balance_rgb: [1.0, 1.0, 1.0],
        ..EnhancementParams::default()
    };
    let proc_params = EnhancementParams {
        profile,
        ..EnhancementParams::default()
    };

    let render_pass = |pass_illum: &Arc<IlluminationGrid>,
                       pass_params: EnhancementParams|
     -> Result<Vec<u8>, PipelineError> {
        let mut rgba = vec![255u8; (out_w as usize) * (out_h as usize) * 4];
        let mut y_cur = 0u32;
        while y_cur < out_h {
            let band_h = (out_h - y_cur).min(STREAM_BAND_ROWS);
            let band_rect = TileRect {
                x: 0,
                y: y_cur,
                width: out_w,
                height: band_h,
                halo_px: macrodoc_imaging::TILE_HALO_PX,
            };
            let chunks = build_band_chunk_rects(out_w, y_cur, band_h);
            let dummy_job = PreparedPageJob {
                src_w,
                src_h,
                doc_w: out_w,
                doc_h: out_h,
                source: source.clone(),
                grid: Arc::clone(&scaled_grid),
                illum: Arc::clone(pass_illum),
                profile: pass_params.profile,
                dpi: pass_params.dpi,
                enhancement: pass_params,
                min_det_j: 1.0,
                boundary_simple: true,
                extra_text_spans: Vec::new(),
                source_barcode: None,
                barcode_hint_bbox_norm: None,
                tag_id: 0,
                glare_occluded: false,
            };
            let outputs = process_chunks_parallel(spool, &dummy_job, band_rect, chunks)?;
            for out in &outputs {
                blit_chunk_rgb8_to_rgba8(out, out_w as usize, &mut rgba);
            }
            y_cur += band_h;
        }
        Ok(rgba)
    };

    let before_rgba = render_pass(&unit_illum, raw_params)?;
    let after_rgba = render_pass(&Arc::new(illum.clone()), proc_params)?;
    Ok((before_rgba, after_rgba, out_w, out_h))
}

fn blit_chunk_rgb8_to_rgba8(out: &ProcessedTileOutput, out_w: usize, rgba: &mut [u8]) {
    let cw = out.rect.width as usize;
    let ch = out.rect.height as usize;
    let ox = out.rect.x as usize;
    let oy = out.rect.y as usize;
    for row in 0..ch {
        let src_row = &out.strip_rgb8[row * cw * 3..(row + 1) * cw * 3];
        let dst_off = ((oy + row) * out_w + ox) * 4;
        for (col, px) in src_row.as_chunks::<3>().0.iter().enumerate() {
            let d = dst_off + col * 4;
            rgba[d] = px[0];
            rgba[d + 1] = px[1];
            rgba[d + 2] = px[2];
            rgba[d + 3] = 255;
        }
    }
}
