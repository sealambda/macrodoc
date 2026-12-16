// SPDX-License-Identifier: MPL-2.0

//! 20-tile (`1088x1088` output-space `1024 + +/-32 px` halo) table-driven CPU reference gather,
//! linear-light morphological envelope division, and Punctuation-Rescued 3-Layer MRC.
//!
//! Camera-space YCbCr conversion convention: `yuv_bt601_to_srgb_u8` converts camera NV12
//! (BT.601 full-range `Y=[0,255]`, `Cb/Cr=[0,255]` centered at 128, or video-range scaled) into
//! gamma-encoded sRGB `u8`, which `SRGB_U8_TO_LINEAR_LUT` maps to linear light `[0.0, 1.0]`
//! prior to `6x6` tensor-product Lanczos-3 resampling.

mod illumination;
mod resampler;
#[cfg(test)]
mod tests;
mod worker_pool;

use crate::{
    BackwardDisplacementGrid, CaptureProfile, EnhancementParams, IlluminationGrid,
    TileQualityStats, TileRect,
};

pub use illumination::{build_illumination_grid, build_illumination_grid_for_document};
pub use resampler::{
    RawImageView, SourceImageView, compute_tile_source_bounds, extract_nv12_window_rgb8,
    yuv_bt601_to_srgb_u8,
};
pub use worker_pool::{register_worker_init_hook, run_parallel_jobs};

use illumination::{normalize_linear_rgb, sample_illum_linear};
use resampler::{
    LANCZOS3_LUT, LANCZOS3_UNIT_PHASE, LINEAR_TO_SRGB_U8_LUT, LinearRgbaSource,
    compute_grid_ref_det, compute_tile_source_bounds_with_origin,
    eval_backward_coord_and_inv_jacobian_with_ref, extract_nv12_window_linear_rgba,
    extract_rgb_window_linear_rgba, gather_lanczos3_rgba, linear_to_srgb_u8_lut,
};

/// Optional auxiliary inputs to a tile pass (OCR/layout override boxes).
#[derive(Debug, Default)]
pub struct TilePassAux<'a> {
    pub ocr_text_boxes_px: &'a [[u32; 4]], // [x0, y0, x1, y1] from PP-OCRv5_mobile_det
    pub layout_figure_boxes_px: &'a [[u32; 4]], // PP-DocLayout-S figure/photo exclusions
}

#[derive(Debug, Clone)]
pub struct ProcessedTileOutput {
    pub rect: TileRect,
    pub strip_rgb8: Vec<u8>,     // valid_w * valid_h * 3
    pub strip_mrc_mask: Vec<u8>, // 1 = Layer 1 foreground ink, 0 = BG, len = valid_w * valid_h
    pub stats: TileQualityStats,
}

#[inline]
fn point_in_boxes(x: u32, y: u32, boxes: &[[u32; 4]]) -> bool {
    boxes
        .iter()
        .any(|b| x >= b[0] && x <= b[2] && y >= b[1] && y <= b[3])
}

/// O(1)-per-pixel separable 2D box sum over `(a, b)` with clamped borders and `f64` running
/// accumulators (zero catastrophic cancellation, 100% sequential row-major memory access).
fn box_sum_2d_pair_separable(
    a: &[f32],
    b: &[f32],
    w: usize,
    h: usize,
    radius: usize,
) -> (Vec<f32>, Vec<f32>) {
    let total = w * h;
    let mut tmp_a = vec![0.0f32; total];
    let mut tmp_b = vec![0.0f32; total];
    let mut out_a = vec![0.0f32; total];
    let mut out_b = vec![0.0f32; total];
    if w == 0 || h == 0 {
        return (out_a, out_b);
    }
    let r = radius as isize;
    let wm1 = (w - 1) as isize;
    let hm1 = (h - 1) as isize;

    // Horizontal pass
    for y in 0..h {
        let row = y * w;
        let a_row = &a[row..row + w];
        let b_row = &b[row..row + w];
        let ta_row = &mut tmp_a[row..row + w];
        let tb_row = &mut tmp_b[row..row + w];
        let mut acc_a = 0.0f64;
        let mut acc_b = 0.0f64;
        for dx in -r..=r {
            let sx = dx.clamp(0, wm1) as usize;
            acc_a += a_row[sx] as f64;
            acc_b += b_row[sx] as f64;
        }
        ta_row[0] = acc_a as f32;
        tb_row[0] = acc_b as f32;
        for x in 1..w {
            let rem = (x as isize - 1 - r).clamp(0, wm1) as usize;
            let add = (x + radius).min(w - 1);
            acc_a += a_row[add] as f64 - a_row[rem] as f64;
            acc_b += b_row[add] as f64 - b_row[rem] as f64;
            ta_row[x] = acc_a as f32;
            tb_row[x] = acc_b as f32;
        }
    }

    // Vertical pass (row-major sequential sliding row accumulators)
    let mut col_a = vec![0.0f64; w];
    let mut col_b = vec![0.0f64; w];
    for dy in -r..=r {
        let sy = dy.clamp(0, hm1) as usize;
        let row = sy * w;
        for x in 0..w {
            col_a[x] += tmp_a[row + x] as f64;
            col_b[x] += tmp_b[row + x] as f64;
        }
    }
    for x in 0..w {
        out_a[x] = col_a[x] as f32;
        out_b[x] = col_b[x] as f32;
    }
    for y in 1..h {
        let rem_row = ((y as isize - 1 - r).clamp(0, hm1) as usize) * w;
        let add_row = (y + radius).min(h - 1) * w;
        let dst_row = y * w;
        for x in 0..w {
            col_a[x] += tmp_a[add_row + x] as f64 - tmp_a[rem_row + x] as f64;
            col_b[x] += tmp_b[add_row + x] as f64 - tmp_b[rem_row + x] as f64;
            out_a[dst_row + x] = col_a[x] as f32;
            out_b[dst_row + x] = col_b[x] as f32;
        }
    }
    (out_a, out_b)
}

/// Exact separable 5×5 max over `{-12, -6, 0, 6, 12}` in sequential row-major order.
fn sparse_max_2d_separable(src: &[f32], w: usize, h: usize) -> Vec<f32> {
    let total = w * h;
    let mut tmp = vec![0.0f32; total];
    let mut out = vec![0.0f32; total];
    if w == 0 || h == 0 {
        return out;
    }
    let wm1 = (w - 1) as isize;
    let hm1 = (h - 1) as isize;
    for y in 0..h {
        let row = y * w;
        let s_row = &src[row..row + w];
        let t_row = &mut tmp[row..row + w];
        for x in 0..w {
            let xi = x as isize;
            let m0 =
                s_row[(xi - 12).clamp(0, wm1) as usize].max(s_row[(xi - 6).clamp(0, wm1) as usize]);
            let m1 = s_row[x].max(s_row[(xi + 6).clamp(0, wm1) as usize]);
            t_row[x] = m0.max(m1).max(s_row[(xi + 12).clamp(0, wm1) as usize]);
        }
    }
    for y in 0..h {
        let yi = y as isize;
        let r0 = ((yi - 12).clamp(0, hm1) as usize) * w;
        let r1 = ((yi - 6).clamp(0, hm1) as usize) * w;
        let r2 = y * w;
        let r3 = ((yi + 6).clamp(0, hm1) as usize) * w;
        let r4 = ((yi + 12).clamp(0, hm1) as usize) * w;
        for x in 0..w {
            out[r2 + x] = tmp[r0 + x]
                .max(tmp[r1 + x])
                .max(tmp[r2 + x])
                .max(tmp[r3 + x])
                .max(tmp[r4 + x]);
        }
    }
    out
}

struct MrcGatherOutput {
    slot_luma: Vec<f32>,
    slot_luma_sq: Vec<f32>,
    norm_y: Vec<f32>,
    chroma_hi: Vec<u8>,
    strip_rgb8: Vec<u8>,
    achromatic_count: usize,
}

fn process_forensic_tile_rgba(
    source: LinearRgbaSource,
    cam_origin: [f32; 2],
    grid: &BackwardDisplacementGrid,
    illum: &IlluminationGrid,
    params: &EnhancementParams,
    rect: TileRect,
) -> ProcessedTileOutput {
    let valid_w = rect.width as usize;
    let valid_h = rect.height as usize;
    let valid_total = valid_w * valid_h;
    let max_doc_u = grid.output_doc_width as i32 - 1;
    let max_doc_v = grid.output_doc_height as i32 - 1;
    let ref_det = compute_grid_ref_det(grid);
    let lanczos_lut = &*LANCZOS3_LUT;
    let phase_lut = &*LANCZOS3_UNIT_PHASE;
    let lin_to_srgb_lut = &*LINEAR_TO_SRGB_U8_LUT;

    let mut strip_rgb8 = vec![0u8; valid_total * 3];
    let strip_mrc_mask = vec![0u8; valid_total];
    let mut achromatic_count = 0usize;

    for y in 0..valid_h {
        let doc_v = (rect.y as i32 + y as i32).clamp(0, max_doc_v) as f32;
        let d_row = y * valid_w;
        for x in 0..valid_w {
            let doc_u = (rect.x as i32 + x as i32).clamp(0, max_doc_u) as f32;
            let (mut cam1, inv_j1) =
                eval_backward_coord_and_inv_jacobian_with_ref(grid, doc_u, doc_v, ref_det);
            cam1[0] -= cam_origin[0];
            cam1[1] -= cam_origin[1];
            let lin1 = gather_lanczos3_rgba(&source, cam1, inv_j1, lanczos_lut, phase_lut);
            let l_env = sample_illum_linear(
                illum,
                doc_u,
                doc_v,
                grid.output_doc_width,
                grid.output_doc_height,
            );
            let rgb = normalize_linear_rgb(lin1, l_env, params);
            let chroma = rgb[0].max(rgb[1]).max(rgb[2]) - rgb[0].min(rgb[1]).min(rgb[2]);
            if chroma < 0.06 {
                achromatic_count += 1;
            }
            let o = (d_row + x) * 3;
            strip_rgb8[o] = linear_to_srgb_u8_lut(rgb[0], lin_to_srgb_lut);
            strip_rgb8[o + 1] = linear_to_srgb_u8_lut(rgb[1], lin_to_srgb_lut);
            strip_rgb8[o + 2] = linear_to_srgb_u8_lut(rgb[2], lin_to_srgb_lut);
        }
    }
    drop(source);
    ProcessedTileOutput {
        rect,
        strip_rgb8,
        strip_mrc_mask,
        stats: TileQualityStats {
            achromatic_fraction: (achromatic_count as f32) / (valid_total.max(1) as f32),
            max_bg_residual: 0.0,
            colored_text_present: false,
            glare_occluded_pixels: 0,
            finger_moat_violation: false,
        },
    }
}

fn gather_mrc_tile_luma(
    source: LinearRgbaSource,
    cam_origin: [f32; 2],
    grid: &BackwardDisplacementGrid,
    illum: &IlluminationGrid,
    params: &EnhancementParams,
    rect: TileRect,
    eff_halo: u32,
) -> MrcGatherOutput {
    let valid_w = rect.width as usize;
    let valid_h = rect.height as usize;
    let valid_total = valid_w * valid_h;
    let halo = eff_halo as i32;
    let halo_u = eff_halo as usize;
    let slot_w = (rect.width + 2 * eff_halo) as usize;
    let slot_h = (rect.height + 2 * eff_halo) as usize;
    let max_doc_u = grid.output_doc_width as i32 - 1;
    let max_doc_v = grid.output_doc_height as i32 - 1;
    let ref_det = compute_grid_ref_det(grid);
    let gamma_active = params.thermal_gamma > 1.01;
    let clamped_gamma = params.thermal_gamma.clamp(1.0, 3.2);
    let lanczos_lut = &*LANCZOS3_LUT;
    let phase_lut = &*LANCZOS3_UNIT_PHASE;
    let lin_to_srgb_lut = &*LINEAR_TO_SRGB_U8_LUT;

    let mut slot_luma = vec![0.0f32; slot_w * slot_h];
    let mut slot_luma_sq = vec![0.0f32; slot_w * slot_h];
    let mut norm_y = vec![0.0f32; valid_total];
    let mut chroma_hi = vec![0u8; valid_total];
    let mut strip_rgb8 = vec![0u8; valid_total * 3];
    let mut achromatic_count = 0usize;

    for sy in 0..slot_h {
        let doc_v = ((rect.y as i32) - halo + sy as i32).clamp(0, max_doc_v) as f32;
        let row_off = sy * slot_w;
        let in_y = sy >= halo_u && sy < halo_u + valid_h;
        let d_row = if in_y { (sy - halo_u) * valid_w } else { 0 };
        for sx in 0..slot_w {
            let doc_u = ((rect.x as i32) - halo + sx as i32).clamp(0, max_doc_u) as f32;
            let (mut cam1, inv_j1) =
                eval_backward_coord_and_inv_jacobian_with_ref(grid, doc_u, doc_v, ref_det);
            cam1[0] -= cam_origin[0];
            cam1[1] -= cam_origin[1];
            let lin1 = gather_lanczos3_rgba(&source, cam1, inv_j1, lanczos_lut, phase_lut);
            let l_env = sample_illum_linear(
                illum,
                doc_u,
                doc_v,
                grid.output_doc_width,
                grid.output_doc_height,
            );
            let mut r1 = normalize_linear_rgb(lin1, l_env, params);
            if gamma_active {
                r1 = [
                    r1[0].powf(clamped_gamma),
                    r1[1].powf(clamped_gamma),
                    r1[2].powf(clamped_gamma),
                ];
            }
            let lv = 0.2126 * r1[0] + 0.7152 * r1[1] + 0.0722 * r1[2];
            let idx = row_off + sx;
            slot_luma[idx] = lv;
            slot_luma_sq[idx] = lv * lv;
            if in_y && sx >= halo_u && sx < halo_u + valid_w {
                let d_idx = d_row + (sx - halo_u);
                norm_y[d_idx] = lv;
                let chroma = r1[0].max(r1[1]).max(r1[2]) - r1[0].min(r1[1]).min(r1[2]);
                if chroma < 0.06 {
                    achromatic_count += 1;
                } else if chroma >= 0.14 {
                    chroma_hi[d_idx] = 1;
                }
                let out_off = d_idx * 3;
                strip_rgb8[out_off] = linear_to_srgb_u8_lut(r1[0], lin_to_srgb_lut);
                strip_rgb8[out_off + 1] = linear_to_srgb_u8_lut(r1[1], lin_to_srgb_lut);
                strip_rgb8[out_off + 2] = linear_to_srgb_u8_lut(r1[2], lin_to_srgb_lut);
            }
        }
    }
    drop(source);

    MrcGatherOutput {
        slot_luma,
        slot_luma_sq,
        norm_y,
        chroma_hi,
        strip_rgb8,
        achromatic_count,
    }
}

#[inline]
fn has_ink_within_em(orig_mask: &[u8], valid_w: usize, valid_h: usize, x: usize, y: usize) -> bool {
    for dy in [-12isize, -6, 0, 6, 12] {
        let yy = (y as isize + dy).clamp(0, valid_h as isize - 1) as usize;
        let n_row = yy * valid_w;
        for dx in [-18isize, -9, 0, 9, 18] {
            let xx = (x as isize + dx).clamp(0, valid_w as isize - 1) as usize;
            if orig_mask[n_row + xx] == 1 {
                return true;
            }
        }
    }
    false
}

/// Punctuation & Thin-Stroke Rescue Pass: promote high-local-contrast components
/// within +/- 1 em of ink into `Mask == 1` without pulling bright anti-aliased paper halos into `ImFg`.
fn rescue_punctuation_mask(
    strip_mrc_mask: &mut [u8],
    norm_y: &[f32],
    local_bg_y: &[f32],
    valid_w: usize,
    valid_h: usize,
) {
    let orig_mask = strip_mrc_mask.to_vec();
    for y in 2..valid_h.saturating_sub(2) {
        let row = y * valid_w;
        for x in 2..valid_w.saturating_sub(2) {
            let i = row + x;
            if orig_mask[i] == 1 || norm_y[i] >= 0.65 || (local_bg_y[i] - norm_y[i]) < 0.085 {
                continue;
            }
            if has_ink_within_em(&orig_mask, valid_w, valid_h, x, y) {
                strip_mrc_mask[i] = 1;
            }
        }
    }
}

/// Core tile processor over an owned packed `[r, g, b, 0.0]` linear-light source window,
/// writing sRGB outputs directly during gather (zero `slot_lin` buffer) and dropping each phase's
/// scratch buffers eagerly to minimize multi-worker peak physical footprint.
fn process_document_tile_rgba(
    source: LinearRgbaSource,
    cam_origin: [f32; 2],
    grid: &BackwardDisplacementGrid,
    illum: &IlluminationGrid,
    params: &EnhancementParams,
    rect: TileRect,
    aux: &TilePassAux<'_>,
) -> ProcessedTileOutput {
    if params.profile != CaptureProfile::ProfileAMrc {
        return process_forensic_tile_rgba(source, cam_origin, grid, illum, params, rect);
    }

    let valid_w = rect.width as usize;
    let valid_h = rect.height as usize;
    let valid_total = valid_w * valid_h;
    // Max neighborhood read across all passes is ±12 px (Sauvola); clamping effective halo to 12
    // keeps every valid pixel identical while trimming unused border Lanczos taps.
    let eff_halo = rect.halo_px.min(12);
    let halo_u = eff_halo as usize;
    let slot_w = (rect.width + 2 * eff_halo) as usize;
    let slot_h = (rect.height + 2 * eff_halo) as usize;

    let MrcGatherOutput {
        slot_luma,
        slot_luma_sq,
        norm_y,
        chroma_hi,
        strip_rgb8,
        achromatic_count,
    } = gather_mrc_tile_luma(source, cam_origin, grid, illum, params, rect, eff_halo);

    let (sum_y_grid, sum_y2_grid) =
        box_sum_2d_pair_separable(&slot_luma, &slot_luma_sq, slot_w, slot_h, 12);
    drop(slot_luma_sq);
    let max_y_grid = sparse_max_2d_separable(&slot_luma, slot_w, slot_h);
    drop(slot_luma);
    const INV_SAUVOLA_AREA: f32 = 1.0 / 625.0; // (2*12 + 1)^2

    let mut strip_mrc_mask = vec![0u8; valid_total];
    let mut local_bg_y = vec![0.0f32; valid_total];
    let mut colored_text_present = false;
    let has_aux_boxes = !aux.layout_figure_boxes_px.is_empty() || !aux.ocr_text_boxes_px.is_empty();

    for y in 0..valid_h {
        let sy = y + halo_u;
        let s_row = sy * slot_w + halo_u;
        let d_row = y * valid_w;
        let global_y = rect.y + y as u32;
        for x in 0..valid_w {
            let s_idx = s_row + x;
            let d_idx = d_row + x;
            let luma = norm_y[d_idx];
            local_bg_y[d_idx] = max_y_grid[s_idx];

            let mean = sum_y_grid[s_idx] * INV_SAUVOLA_AREA;
            let std = (sum_y2_grid[s_idx] * INV_SAUVOLA_AREA - mean * mean)
                .max(0.0)
                .sqrt();
            let thresh = mean * (1.0 + 0.30 * (std / 0.5 - 1.0));
            let is_dark_interior = luma < 0.18 && mean < 0.25;
            if !(luma < thresh || is_dark_interior) {
                continue;
            }
            let allow_fg = !has_aux_boxes
                || !point_in_boxes(rect.x + x as u32, global_y, aux.layout_figure_boxes_px)
                || point_in_boxes(rect.x + x as u32, global_y, aux.ocr_text_boxes_px);
            if allow_fg {
                strip_mrc_mask[d_idx] = 1;
                colored_text_present |= chroma_hi[d_idx] != 0;
            }
        }
    }
    drop(sum_y_grid);
    drop(sum_y2_grid);
    drop(max_y_grid);
    drop(chroma_hi);

    rescue_punctuation_mask(&mut strip_mrc_mask, &norm_y, &local_bg_y, valid_w, valid_h);
    drop(local_bg_y);

    // O(1)-per-pixel Layer-2 background residual inside `Mask == 0` relative to the local mean of
    // non-ink (`Mask == 0`) neighbors (`±12 px`), preserving genuine photos/halftones/stamps (`area >= 24 px`, `> 0.04`).
    let mut bg_y_in = vec![0.0f32; valid_total];
    let mut bg_c_in = vec![0.0f32; valid_total];
    for i in 0..valid_total {
        if strip_mrc_mask[i] == 0 {
            bg_y_in[i] = norm_y[i];
            bg_c_in[i] = 1.0;
        }
    }
    let (bg_y_sum, bg_c_sum) = box_sum_2d_pair_separable(&bg_y_in, &bg_c_in, valid_w, valid_h, 12);
    drop(bg_y_in);
    drop(bg_c_in);
    let mut bg_residuals = vec![0.0f32; valid_total];
    for i in 0..valid_total {
        if strip_mrc_mask[i] == 0 && bg_c_sum[i] > 0.5 {
            bg_residuals[i] = (norm_y[i] - (bg_y_sum[i] / bg_c_sum[i])).abs();
        }
    }
    drop(bg_y_sum);
    drop(bg_c_sum);
    drop(norm_y);
    let max_bg_residual = connected_bg_residual_max(&bg_residuals, valid_w, valid_h, 0.04, 24);

    let stats = TileQualityStats {
        achromatic_fraction: (achromatic_count as f32) / (valid_total.max(1) as f32),
        max_bg_residual,
        colored_text_present,
        glare_occluded_pixels: 0,
        finger_moat_violation: false,
    };

    ProcessedTileOutput {
        rect,
        strip_rgb8,
        strip_mrc_mask,
        stats,
    }
}

/// Processes a single output-document-space tile with camera-window origin `cam_origin`
/// (avoiding full-grid clones per tile) and O(1) separable Sauvola + background-residual passes.
pub fn process_document_tile_with_origin(
    source: RawImageView<'_>,
    cam_origin: [f32; 2],
    grid: &BackwardDisplacementGrid,
    illum: &IlluminationGrid,
    params: &EnhancementParams,
    rect: TileRect,
    aux: &TilePassAux<'_>,
) -> ProcessedTileOutput {
    let win =
        compute_tile_source_bounds_with_origin(grid, source.width, source.height, cam_origin, rect);
    let linear_src = extract_rgb_window_linear_rgba(source, win);
    process_document_tile_rgba(
        linear_src,
        [cam_origin[0] + win.0 as f32, cam_origin[1] + win.1 as f32],
        grid,
        illum,
        params,
        rect,
        aux,
    )
}

/// Processes a single output-document-space tile (`1024x1024` valid inside halo slot).
pub fn process_document_tile(
    source: RawImageView<'_>,
    grid: &BackwardDisplacementGrid,
    illum: &IlluminationGrid,
    params: &EnhancementParams,
    rect: TileRect,
    aux: &TilePassAux<'_>,
) -> ProcessedTileOutput {
    process_document_tile_with_origin(source, [0.0, 0.0], grid, illum, params, rect, aux)
}

/// Processes a single output-document-space tile directly from `SourceImageView` (`Rgb` or native `Nv12`),
/// converting only the tight tile camera bounding box once into packed linear `[r, g, b, 0.0]`.
pub fn process_document_tile_source(
    source: SourceImageView<'_>,
    grid: &BackwardDisplacementGrid,
    illum: &IlluminationGrid,
    params: &EnhancementParams,
    rect: TileRect,
    aux: &TilePassAux<'_>,
) -> ProcessedTileOutput {
    match source {
        SourceImageView::Rgb(rgb) => {
            process_document_tile_with_origin(rgb, [0.0, 0.0], grid, illum, params, rect, aux)
        }
        SourceImageView::Nv12 {
            width,
            height,
            y_plane,
            y_stride,
            uv_plane,
            uv_stride,
            video_range,
        } => {
            let win = compute_tile_source_bounds(grid, width, height, rect);
            let linear_src = extract_nv12_window_linear_rgba(
                y_plane,
                y_stride,
                uv_plane,
                uv_stride,
                video_range,
                win,
            );
            process_document_tile_rgba(
                linear_src,
                [win.0 as f32, win.1 as f32],
                grid,
                illum,
                params,
                rect,
                aux,
            )
        }
    }
}

/// Returns the maximum Layer-2 background residual across 4-connected regions where
/// `residuals[i] > threshold` with area `>= min_component_area`. If no component reaches
/// `min_component_area`, returns the maximum value `<= threshold` (suppressing isolated speckles).
pub fn connected_bg_residual_max(
    residuals: &[f32],
    width: usize,
    height: usize,
    threshold: f32,
    min_component_area: usize,
) -> f32 {
    let total = width.saturating_mul(height);
    if total == 0 || residuals.len() < total {
        return 0.0;
    }
    let mut max_sub_thresh = 0.0f32;
    let mut any_above = false;
    for &r in &residuals[..total] {
        if r > threshold {
            any_above = true;
        } else if r > max_sub_thresh {
            max_sub_thresh = r;
        }
    }
    if !any_above {
        return max_sub_thresh;
    }
    let mut visited = vec![false; total];
    let mut stack = Vec::with_capacity(64);
    let mut max_qualified = 0.0f32;
    let mut found_qualified = false;
    for start in 0..total {
        if residuals[start] <= threshold || visited[start] {
            continue;
        }
        visited[start] = true;
        stack.push(start);
        let mut area = 0usize;
        let mut comp_max = 0.0f32;
        while let Some(idx) = stack.pop() {
            area += 1;
            comp_max = comp_max.max(residuals[idx]);
            let x = idx % width;
            let y = idx / width;
            if x > 0 {
                let n = idx - 1;
                if !visited[n] && residuals[n] > threshold {
                    visited[n] = true;
                    stack.push(n);
                }
            }
            if x + 1 < width {
                let n = idx + 1;
                if !visited[n] && residuals[n] > threshold {
                    visited[n] = true;
                    stack.push(n);
                }
            }
            if y > 0 {
                let n = idx - width;
                if !visited[n] && residuals[n] > threshold {
                    visited[n] = true;
                    stack.push(n);
                }
            }
            if y + 1 < height {
                let n = idx + width;
                if !visited[n] && residuals[n] > threshold {
                    visited[n] = true;
                    stack.push(n);
                }
            }
        }
        if area >= min_component_area {
            found_qualified = true;
            max_qualified = max_qualified.max(comp_max);
        }
    }
    if found_qualified {
        max_qualified
    } else {
        max_sub_thresh
    }
}
