// SPDX-License-Identifier: MPL-2.0

//! Capture page preparation: ARAP geometry solve, backward displacement grid rasterization,
//! proxy-space illumination envelope estimation, and encrypted source strip spooling.

use std::sync::Arc;

use macrodoc_imaging::arap_solver::{ArapConfig, solve_piecewise_arap};
use macrodoc_imaging::grid_raster::rasterize_displacement_grid;
use macrodoc_imaging::tile_pipeline::{RawImageView, build_illumination_grid_for_document};
use macrodoc_imaging::{BackwardDisplacementGrid, IlluminationGrid};
use macrodoc_vault::VolatileSpool;

use crate::memory_governor::MemoryGovernor;

use super::{
    BatchPipelineConfig, ILLUM_H, ILLUM_W, PageCaptureInput, PageSource, PipelineError,
    PreparedPageJob, RESIDENT_BATCH_SOURCE_CAP_BYTES, SPOOL_STRIP_ROWS, SpoolHandlesGuard,
    SpooledSourceStrip,
};

/// Copy of `grid` whose camera coordinates address the `proxy_w x proxy_h` downsample of the
/// `src_w x src_h` camera ROI instead of the full-resolution ROI.
pub fn grid_in_proxy_space(
    grid: &BackwardDisplacementGrid,
    proxy_w: u32,
    proxy_h: u32,
    src_w: u32,
    src_h: u32,
) -> BackwardDisplacementGrid {
    let max_x = (proxy_w - 1) as f32;
    let max_y = (proxy_h - 1) as f32;
    let scale_x = max_x / src_w.saturating_sub(1).max(1) as f32;
    let scale_y = max_y / src_h.saturating_sub(1).max(1) as f32;
    let coords_xy = grid
        .coords_xy
        .as_chunks::<2>()
        .0
        .iter()
        .flat_map(|&[x, y]| {
            [
                (x * scale_x).clamp(0.0, max_x),
                (y * scale_y).clamp(0.0, max_y),
            ]
        })
        .collect();
    BackwardDisplacementGrid {
        width: grid.width,
        height: grid.height,
        output_doc_width: grid.output_doc_width,
        output_doc_height: grid.output_doc_height,
        coords_xy,
        crease_mask: grid.crease_mask.clone(),
        min_det_j: grid.min_det_j,
    }
}

/// Illumination envelope in document space, sampled from the page proxy through `grid` so
/// the table around a warped page never leaks into the lighting estimate.
pub fn build_page_illumination(
    proxy_rgb8: &[u8],
    proxy_w: u32,
    proxy_h: u32,
    src_w: u32,
    src_h: u32,
    grid: &BackwardDisplacementGrid,
) -> IlluminationGrid {
    build_illumination_grid_for_document(
        RawImageView {
            width: proxy_w,
            height: proxy_h,
            channels: 3,
            data: proxy_rgb8,
        },
        &grid_in_proxy_space(grid, proxy_w, proxy_h, src_w, src_h),
        ILLUM_W,
        ILLUM_H,
    )
}

/// Area-averaged RGB8 downsampler (up to 3x3 cell taps) matching `LockedHardwareFrame::downsample_roi_rgb8`.
pub fn downsample_rgb8_box(
    src_rgb8: &[u8],
    src_w: u32,
    src_h: u32,
    dst_w: u32,
    dst_h: u32,
) -> Vec<u8> {
    let mut out = vec![0u8; (dst_w as usize) * (dst_h as usize) * 3];
    if src_w == 0 || src_h == 0 || dst_w == 0 || dst_h == 0 {
        return out;
    }
    let sw = src_w as usize;
    let dw = dst_w as usize;
    let taps_x = (src_w / dst_w).clamp(1, 3);
    let taps_y = (src_h / dst_h).clamp(1, 3);
    let tap_count = taps_x * taps_y;
    let half = tap_count / 2;
    for dy in 0..dst_h {
        let y0 = ((dy as u64 * src_h as u64) / dst_h as u64) as u32;
        let y1 = (((dy as u64 + 1) * src_h as u64) / dst_h as u64).max(u64::from(y0 + 1)) as u32;
        let span_y = (y1 - y0).max(1);
        for dx in 0..dst_w {
            let x0 = ((dx as u64 * src_w as u64) / dst_w as u64) as u32;
            let x1 =
                (((dx as u64 + 1) * src_w as u64) / dst_w as u64).max(u64::from(x0 + 1)) as u32;
            let span_x = (x1 - x0).max(1);
            let (mut r_sum, mut g_sum, mut b_sum) = (0u32, 0u32, 0u32);
            for ty in 0..taps_y {
                let sy = (y0 + ((ty * span_y + span_y / 2) / taps_y).min(span_y - 1)).min(src_h - 1)
                    as usize;
                for tx in 0..taps_x {
                    let sx = (x0 + ((tx * span_x + span_x / 2) / taps_x).min(span_x - 1))
                        .min(src_w - 1) as usize;
                    let src_off = (sy * sw + sx) * 3;
                    r_sum += src_rgb8[src_off] as u32;
                    g_sum += src_rgb8[src_off + 1] as u32;
                    b_sum += src_rgb8[src_off + 2] as u32;
                }
            }
            let dst_off = ((dy as usize) * dw + (dx as usize)) * 3;
            out[dst_off] = ((r_sum + half) / tap_count) as u8;
            out[dst_off + 1] = ((g_sum + half) / tap_count) as u8;
            out[dst_off + 2] = ((b_sum + half) / tap_count) as u8;
        }
    }
    out
}

/// Page size of a `width x height` image: shrunk by one factor, which keeps the aspect ratio, until
/// the short side is at most 2480 and the long side at most 3508 (A4 at 300 DPI).
#[must_use]
pub fn fit_page_dims(width: u32, height: u32) -> [u32; 2] {
    let short_factor = 2480.0 / f64::from(width.min(height));
    let factor = (3508.0 / f64::from(width.max(height))).min(short_factor);
    [width, height].map(|side| ((f64::from(side) * factor.min(1.0)).round() as u32).max(1))
}

#[inline]
/// Spools `raw_rgb8` into `256`-row encrypted chunks via `VolatileSpool::write_encrypted`.
pub fn spool_rgb8_strips(
    spool: &VolatileSpool,
    tag_prefix: &str,
    raw_rgb8: &[u8],
    width: u32,
    height: u32,
) -> Result<Vec<SpooledSourceStrip>, PipelineError> {
    let expected = (width as usize)
        .checked_mul(height as usize)
        .and_then(|px| px.checked_mul(3))
        .ok_or(PipelineError::InvalidPixels)?;
    if raw_rgb8.len() != expected || width == 0 || height == 0 {
        return Err(PipelineError::InvalidPixels);
    }

    let mut guard = SpoolHandlesGuard::new(spool);
    let mut strips = Vec::new();
    let row_bytes = (width as usize) * 3;
    let mut y_off = 0u32;
    while y_off < height {
        let rows = (height - y_off).min(SPOOL_STRIP_ROWS);
        let start = (y_off as usize) * row_bytes;
        let len = (rows as usize) * row_bytes;
        let spool_handle = spool.write_encrypted(
            &format!("{tag_prefix}_y{y_off}"),
            &raw_rgb8[start..start + len],
        )?;
        guard.handles.push(spool_handle);
        strips.push(SpooledSourceStrip {
            spool_handle,
            y_start: y_off,
            rows,
        });
        y_off += rows;
    }
    guard.handles.clear();
    Ok(strips)
}

/// Prepares a raw RGB8 capture page into spooled strips + solved ARAP displacement grid + illumination envelope.
pub fn prepare_page_from_rgb8(
    spool: &VolatileSpool,
    governor: &mut MemoryGovernor,
    cfg: &BatchPipelineConfig,
    page_index: usize,
    page: &PageCaptureInput<'_>,
) -> Result<PreparedPageJob, PipelineError> {
    let expected_len = (page.width as usize)
        .checked_mul(page.height as usize)
        .and_then(|px| px.checked_mul(3))
        .ok_or(PipelineError::InvalidPixels)?;
    if page.raw_rgb8.len() != expected_len || page.width == 0 || page.height == 0 {
        return Err(PipelineError::InvalidPixels);
    }

    governor.admit_phase2_capture(page.format, 1, expected_len)?;
    let source = if expected_len <= RESIDENT_BATCH_SOURCE_CAP_BYTES {
        PageSource::ResidentRgb8(Arc::new(page.raw_rgb8.to_vec()))
    } else {
        PageSource::SpooledRgb8Strips(spool_rgb8_strips(
            spool,
            &format!("page{page_index}"),
            page.raw_rgb8,
            page.width,
            page.height,
        )?)
    };

    let solved = solve_piecewise_arap(&page.mesh, ArapConfig::default())?;
    let [doc_w, doc_h] = page.doc_dims.unwrap_or([page.width, page.height]);
    let (grid_w, grid_h) = if doc_h >= doc_w {
        (384, 512)
    } else {
        (512, 384)
    };
    let (grid, raster_stats) = rasterize_displacement_grid(
        &solved,
        &page.mesh,
        [grid_w, grid_h],
        [doc_w, doc_h],
        ArapConfig::default().min_det_j,
    );

    let (proxy_w, proxy_h) = if page.width > page.height {
        (
            ILLUM_W.min(page.width).max(32),
            ILLUM_H.min(page.height).max(32),
        )
    } else {
        (
            ILLUM_H.min(page.width).max(32),
            ILLUM_W.min(page.height).max(32),
        )
    };
    let proxy_rgb8 = downsample_rgb8_box(page.raw_rgb8, page.width, page.height, proxy_w, proxy_h);
    let illum = build_page_illumination(
        &proxy_rgb8,
        proxy_w,
        proxy_h,
        page.width,
        page.height,
        &grid,
    );

    Ok(PreparedPageJob {
        src_w: page.width,
        src_h: page.height,
        doc_w,
        doc_h,
        source,
        grid: Arc::new(grid),
        illum: Arc::new(illum),
        profile: cfg.profile,
        dpi: cfg.dpi,
        enhancement: cfg.enhancement,
        min_det_j: solved.min_det_j.min(raster_stats.min_dense_det_j),
        boundary_simple: solved.boundary_simple && raster_stats.dense_boundary_simple,
        extra_text_spans: page.text_spans.clone(),
        source_barcode: None,
        barcode_hint_bbox_norm: None,
        tag_id: page_index as u64,
        glare_occluded: page.glare_occluded,
    })
}
