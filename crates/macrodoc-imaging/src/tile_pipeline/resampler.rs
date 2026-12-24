// SPDX-License-Identifier: MPL-2.0

//! Source image views (`RGB8`/`RGBA8`/`NV12`), sRGB/linear LUT conversions,
//! backward displacement grid evaluation, and Jacobian-anisotropic `6x6` Lanczos-3 resampling.

use std::sync::LazyLock;

use crate::{BackwardDisplacementGrid, TileRect};

/// Read-only view of an RGB8 or RGBA8 sensor/ISP camera image (`[0..width*height*channels]`).
#[derive(Debug, Clone, Copy)]
pub struct RawImageView<'a> {
    pub width: u32,
    pub height: u32,
    pub channels: usize, // 3 or 4
    pub data: &'a [u8],
}

/// Read-only camera sensor view supporting either interleaved `RGB8`/`RGBA8` or native bi-planar
/// `NV12` (`Y` + interleaved `CbCr`) with zero full-frame `RGB8` conversion.
#[derive(Debug, Clone, Copy)]
pub enum SourceImageView<'a> {
    Rgb(RawImageView<'a>),
    Nv12 {
        width: u32,
        height: u32,
        y_plane: &'a [u8],
        y_stride: usize,
        uv_plane: &'a [u8],
        uv_stride: usize,
        video_range: bool,
    },
}

pub(super) static SRGB_U8_TO_LINEAR_LUT: LazyLock<[f32; 256]> = LazyLock::new(|| {
    std::array::from_fn(|i| {
        let c = (i as f32) / 255.0;
        if c <= 0.04045 {
            c / 12.92
        } else {
            ((c + 0.055) / 1.055).powf(2.4)
        }
    })
});

pub(super) const LINEAR_TO_SRGB_LUT_LEN: usize = 16_384;
pub(super) static LINEAR_TO_SRGB_U8_LUT: LazyLock<[u8; LINEAR_TO_SRGB_LUT_LEN + 1]> =
    LazyLock::new(|| {
        std::array::from_fn(|i| {
            let c = (i as f32) / (LINEAR_TO_SRGB_LUT_LEN as f32);
            let s = if c <= 0.0031308 {
                c * 12.92
            } else {
                1.055 * c.powf(1.0 / 2.4) - 0.055
            };
            (s * 255.0).round().clamp(0.0, 255.0) as u8
        })
    });

/// Shared Profile A ("Scan") monotone flatbed white/black tone curve folded directly into sRGB
/// quantization (`bp = 0.12, wp = 0.965, gamma = 1.30`, zero unsharp ringing). Shared identically
/// by Compare previews, Thumbnails, and 400 DPI PDF/A-3u export.
pub(super) static PROFILE_A_FLATBED_SRGB_LUT: LazyLock<[u8; LINEAR_TO_SRGB_LUT_LEN + 1]> =
    LazyLock::new(|| {
        const BLACK_PT: f32 = 0.12;
        const WHITE_PT: f32 = 0.965;
        const GAMMA: f32 = 1.30;
        std::array::from_fn(|i| {
            let c = (i as f32) / (LINEAR_TO_SRGB_LUT_LEN as f32);
            let s = if c <= 0.0031308 {
                c * 12.92
            } else {
                1.055 * c.powf(1.0 / 2.4) - 0.055
            };
            let t = ((s - BLACK_PT) / (WHITE_PT - BLACK_PT)).clamp(0.0, 1.0);
            let mapped = t.powf(GAMMA);
            (mapped * 255.0).round().clamp(0.0, 255.0) as u8
        })
    });

pub(super) const LANCZOS_LUT_STEPS: usize = 1024;
pub(super) static LANCZOS3_LUT: LazyLock<[f32; LANCZOS_LUT_STEPS + 1]> = LazyLock::new(|| {
    std::array::from_fn(|i| {
        let x = (i as f32) * (3.0 / (LANCZOS_LUT_STEPS as f32));
        if x < 1e-5 {
            1.0
        } else if i == LANCZOS_LUT_STEPS {
            0.0
        } else {
            let px = std::f32::consts::PI * x;
            (3.0 * px.sin() * (px / 3.0).sin()) / (px * px)
        }
    })
});

pub(super) const LANCZOS_PHASE_STEPS: usize = 256;
/// Pre-normalized 6-tap Lanczos-3 weights for unit-scale (`inv_j == 1`) fractional phase `f in [0, 1]`.
/// Fits in 6 KiB (L1 cache) and replaces 12 LUT lerps + 2 divisions per pixel with 2 table loads.
pub(super) static LANCZOS3_UNIT_PHASE: LazyLock<[[f32; 6]; LANCZOS_PHASE_STEPS + 1]> =
    LazyLock::new(|| {
        let lut = &*LANCZOS3_LUT;
        std::array::from_fn(|p| {
            let f = (p as f32) / (LANCZOS_PHASE_STEPS as f32);
            let mut w = [0.0f32; 6];
            let mut sum = 0.0f32;
            for (i, wi) in w.iter_mut().enumerate() {
                let d = (i as i32 - 2) as f32 - f;
                let v = lanczos3_weight_lut(d, lut);
                *wi = v;
                sum += v;
            }
            let inv = 1.0 / sum.abs().max(1e-5);
            for wi in &mut w {
                *wi *= inv;
            }
            w
        })
    });

#[inline(always)]
fn fmadd4(acc: [f32; 4], p: [f32; 4], w: f32) -> [f32; 4] {
    [
        acc[0] + p[0] * w,
        acc[1] + p[1] * w,
        acc[2] + p[2] * w,
        acc[3] + p[3] * w,
    ]
}

#[inline(always)]
fn mul4(p: [f32; 4], w: f32) -> [f32; 4] {
    [p[0] * w, p[1] * w, p[2] * w, p[3] * w]
}

/// Converts BT.601 YCbCr (full-range or video-range) into gamma-encoded sRGB `u8` using
/// exact Q10 fixed-point arithmetic (`<= 0.5/255` max error vs IEEE-754 `f32`, single source of truth).
#[inline]
pub fn yuv_bt601_to_srgb_u8(y_in: u8, u_in: u8, v_in: u8, video_range: bool) -> [u8; 3] {
    if !video_range {
        let y = (y_in as i32) << 10;
        let cb = (u_in as i32) - 128;
        let cr = (v_in as i32) - 128;
        [
            ((y + 1436 * cr + 512) >> 10).clamp(0, 255) as u8,
            ((y - 352 * cb - 731 * cr + 512) >> 10).clamp(0, 255) as u8,
            ((y + 1815 * cb + 512) >> 10).clamp(0, 255) as u8,
        ]
    } else {
        let y = (y_in as i32 - 16).max(0) * 1192;
        let cb = (u_in as i32) - 128;
        let cr = (v_in as i32) - 128;
        [
            ((y + 1634 * cr + 512) >> 10).clamp(0, 255) as u8,
            ((y - 401 * cb - 833 * cr + 512) >> 10).clamp(0, 255) as u8,
            ((y + 2066 * cb + 512) >> 10).clamp(0, 255) as u8,
        ]
    }
}

/// Computes the tight camera-space source bounding box `(win_x0, win_y0, win_w, win_h)` needed to
/// evaluate `rect` (expanded by `±4 px` for 6×6 Lanczos-3 support) relative to `cam_origin`.
pub(super) fn compute_tile_source_bounds_with_origin(
    grid: &BackwardDisplacementGrid,
    src_w: u32,
    src_h: u32,
    cam_origin: [f32; 2],
    rect: TileRect,
) -> (u32, u32, u32, u32) {
    if grid.width < 2 || grid.height < 2 {
        return (0, 0, src_w.max(1), src_h.max(1));
    }
    let eff_halo = rect.halo_px.min(crate::TILE_HALO_PX);
    let x0 = rect.x.saturating_sub(eff_halo);
    let x1 = (rect.x + rect.width + eff_halo).min(grid.output_doc_width);
    let y0 = rect.y.saturating_sub(eff_halo);
    let y1 = (rect.y + rect.height + eff_halo).min(grid.output_doc_height);
    let gw = grid.width as usize;
    let gh = grid.height as usize;

    let gx_lo =
        (((x0 as f32 / (grid.output_doc_width - 1).max(1) as f32) * (gw - 1) as f32).floor()
            as usize)
            .min(gw.saturating_sub(1));
    let gx_hi = (((x1 as f32 / (grid.output_doc_width - 1).max(1) as f32) * (gw - 1) as f32).ceil()
        as usize)
        .min(gw.saturating_sub(1));
    let gy_lo = (((y0 as f32 / (grid.output_doc_height - 1).max(1) as f32) * (gh - 1) as f32)
        .floor() as usize)
        .min(gh.saturating_sub(1));
    let gy_hi =
        (((y1 as f32 / (grid.output_doc_height - 1).max(1) as f32) * (gh - 1) as f32).ceil()
            as usize)
            .min(gh.saturating_sub(1));

    let mut min_sx = src_w.saturating_sub(1);
    let mut max_sx = 0u32;
    let mut min_sy = src_h.saturating_sub(1);
    let mut max_sy = 0u32;
    let max_xf = src_w.saturating_sub(1) as f32;
    let max_yf = src_h.saturating_sub(1) as f32;

    for gy in gy_lo..=gy_hi {
        let row_off = gy * gw;
        for gx in gx_lo..=gx_hi {
            let idx = (row_off + gx) * 2;
            let ix = (grid.coords_xy[idx] - cam_origin[0])
                .round()
                .clamp(0.0, max_xf) as u32;
            let iy = (grid.coords_xy[idx + 1] - cam_origin[1])
                .round()
                .clamp(0.0, max_yf) as u32;
            min_sx = min_sx.min(ix);
            max_sx = max_sx.max(ix);
            min_sy = min_sy.min(iy);
            max_sy = max_sy.max(iy);
        }
    }
    if max_sx < min_sx || max_sy < min_sy {
        return (0, 0, src_w.max(1), src_h.max(1));
    }
    let wx0 = min_sx.saturating_sub(4);
    let wx1 = (max_sx + 4).min(src_w.saturating_sub(1));
    let wy0 = min_sy.saturating_sub(4);
    let wy1 = (max_sy + 4).min(src_h.saturating_sub(1));
    (wx0, wy0, (wx1 - wx0 + 1).max(1), (wy1 - wy0 + 1).max(1))
}

/// Computes the tight camera-space source bounding box `(win_x0, win_y0, win_w, win_h)` needed to
/// evaluate `rect` (expanded by `±4 px` for 6×6 Lanczos-3 support) without copying full-width strips.
pub fn compute_tile_source_bounds(
    grid: &BackwardDisplacementGrid,
    src_w: u32,
    src_h: u32,
    rect: TileRect,
) -> (u32, u32, u32, u32) {
    compute_tile_source_bounds_with_origin(grid, src_w, src_h, [0.0, 0.0], rect)
}

/// Packed `[r, g, b, 0.0]` linear-light `f32` source window pre-converted once per tile so the
/// 36-tap Lanczos-3 kernel executes single-stream 128-bit NEON `fmla.4s` across RGB simultaneously.
pub(super) struct LinearRgbaSource {
    pub(super) width: u32,
    pub(super) height: u32,
    pub(super) rgba: Vec<[f32; 4]>,
}

pub(super) fn extract_nv12_window_linear_rgba(
    y_plane: &[u8],
    y_stride: usize,
    uv_plane: &[u8],
    uv_stride: usize,
    video_range: bool,
    win: (u32, u32, u32, u32),
) -> LinearRgbaSource {
    let (wx0, wy0, ww, wh) = win;
    let wwu = ww as usize;
    let whu = wh as usize;
    let mut rgba = vec![[0.0f32; 4]; wwu * whu];
    let srgb_lut = &*SRGB_U8_TO_LINEAR_LUT;
    for ly in 0..whu {
        let sy = wy0 as usize + ly;
        let y_row = &y_plane[sy * y_stride..];
        let uv_row = &uv_plane[(sy >> 1) * uv_stride..];
        let dst_row = &mut rgba[ly * wwu..(ly + 1) * wwu];
        for (lx, dst) in dst_row.iter_mut().enumerate() {
            let sx = wx0 as usize + lx;
            let uv_off = (sx >> 1) << 1;
            let px =
                yuv_bt601_to_srgb_u8(y_row[sx], uv_row[uv_off], uv_row[uv_off + 1], video_range);
            *dst = [
                srgb_lut[px[0] as usize],
                srgb_lut[px[1] as usize],
                srgb_lut[px[2] as usize],
                0.0,
            ];
        }
    }
    LinearRgbaSource {
        width: ww,
        height: wh,
        rgba,
    }
}

pub(super) fn extract_rgb_window_linear_rgba(
    src: RawImageView<'_>,
    win: (u32, u32, u32, u32),
) -> LinearRgbaSource {
    let (wx0, wy0, ww, wh) = win;
    let wwu = ww as usize;
    let whu = wh as usize;
    let mut rgba = vec![[0.0f32; 4]; wwu * whu];
    let srgb_lut = &*SRGB_U8_TO_LINEAR_LUT;
    let ch = src.channels;
    let src_stride = (src.width as usize) * ch;
    let x_byte0 = (wx0 as usize) * ch;
    for ly in 0..whu {
        let sy = wy0 as usize + ly;
        let s_row = &src.data[sy * src_stride + x_byte0..];
        let dst_row = &mut rgba[ly * wwu..(ly + 1) * wwu];
        for (lx, dst) in dst_row.iter_mut().enumerate() {
            let o = lx * ch;
            *dst = [
                srgb_lut[s_row[o] as usize],
                srgb_lut[s_row[o + 1] as usize],
                srgb_lut[s_row[o + 2] as usize],
                0.0,
            ];
        }
    }
    LinearRgbaSource {
        width: ww,
        height: wh,
        rgba,
    }
}

/// Converts a tight camera-space `NV12` window `[win_x0..win_x0+win_w, win_y0..win_y0+win_h]`
/// into contiguous `RGB8` bytes once per tile so the 36-tap Lanczos kernel never repeats YUV->RGB.
pub fn extract_nv12_window_rgb8(
    y_plane: &[u8],
    y_stride: usize,
    uv_plane: &[u8],
    uv_stride: usize,
    video_range: bool,
    win: (u32, u32, u32, u32),
) -> Vec<u8> {
    let (wx0, wy0, ww, wh) = win;
    let wwu = ww as usize;
    let whu = wh as usize;
    let mut rgb = vec![0u8; wwu * whu * 3];
    for ly in 0..whu {
        let sy = wy0 as usize + ly;
        let y_row = &y_plane[sy * y_stride..];
        let uv_row = &uv_plane[(sy >> 1) * uv_stride..];
        let dst_row = &mut rgb[ly * wwu * 3..(ly + 1) * wwu * 3];
        for lx in 0..wwu {
            let sx = wx0 as usize + lx;
            let uv_off = (sx >> 1) << 1;
            let px =
                yuv_bt601_to_srgb_u8(y_row[sx], uv_row[uv_off], uv_row[uv_off + 1], video_range);
            let o = lx * 3;
            dst_row[o] = px[0];
            dst_row[o + 1] = px[1];
            dst_row[o + 2] = px[2];
        }
    }
    rgb
}

#[inline]
fn lanczos3_weight_lut(x: f32, lut: &[f32; LANCZOS_LUT_STEPS + 1]) -> f32 {
    let ax = x.abs();
    if ax >= 3.0 {
        return 0.0;
    }
    let pos = ax * ((LANCZOS_LUT_STEPS as f32) / 3.0);
    let idx = (pos as usize).min(LANCZOS_LUT_STEPS - 1);
    let frac = pos - (idx as f32);
    lut[idx] + (lut[idx + 1] - lut[idx]) * frac
}

#[inline]
pub(super) fn linear_to_srgb_u8_lut(c: f32, lut: &[u8; LINEAR_TO_SRGB_LUT_LEN + 1]) -> u8 {
    let idx = ((c.clamp(0.0, 1.0) * (LINEAR_TO_SRGB_LUT_LEN as f32)) + 0.5) as usize;
    lut[idx.min(LINEAR_TO_SRGB_LUT_LEN)]
}

#[inline]
pub(super) fn compute_grid_ref_det(grid: &BackwardDisplacementGrid) -> f32 {
    let gw = grid.width as usize;
    let gh = grid.height as usize;
    let max_u = (grid.output_doc_width.saturating_sub(1)) as f32;
    let max_v = (grid.output_doc_height.saturating_sub(1)) as f32;
    if gw >= 2 && gh >= 2 && grid.coords_xy.len() == gw * gh * 2 {
        let tl = [grid.coords_xy[0], grid.coords_xy[1]];
        let tr = [
            grid.coords_xy[(gw - 1) * 2],
            grid.coords_xy[(gw - 1) * 2 + 1],
        ];
        let bl = [
            grid.coords_xy[((gh - 1) * gw) * 2],
            grid.coords_xy[((gh - 1) * gw) * 2 + 1],
        ];
        let br = [
            grid.coords_xy[(gh * gw - 1) * 2],
            grid.coords_xy[(gh * gw - 1) * 2 + 1],
        ];
        let a1 = (tr[0] - tl[0]) * (br[1] - tl[1]) - (tr[1] - tl[1]) * (br[0] - tl[0]);
        let a2 = (br[0] - tl[0]) * (bl[1] - tl[1]) - (br[1] - tl[1]) * (bl[0] - tl[0]);
        ((0.5 * (a1 + a2)) / (max_u.max(1.0) * max_v.max(1.0))).max(1e-4)
    } else {
        1.0
    }
}

/// Evaluates `cam_xy = (x, y)` for output coordinate `(doc_u, doc_v)` from the crease-snapped backward grid.
#[inline]
pub(super) fn eval_backward_coord(
    grid: &BackwardDisplacementGrid,
    doc_u: f32,
    doc_v: f32,
) -> [f32; 2] {
    if grid.width < 2 || grid.height < 2 {
        return [grid.coords_xy[0], grid.coords_xy[1]];
    }
    let doc_span_x = grid.output_doc_width.saturating_sub(1).max(1) as f32;
    let doc_span_y = grid.output_doc_height.saturating_sub(1).max(1) as f32;
    let gx = ((doc_u / doc_span_x) * (grid.width - 1) as f32).clamp(0.0, (grid.width - 1) as f32);
    let gy = ((doc_v / doc_span_y) * (grid.height - 1) as f32).clamp(0.0, (grid.height - 1) as f32);
    let x0 = (gx.floor() as usize).min(grid.width as usize - 2);
    let y0 = (gy.floor() as usize).min(grid.height as usize - 2);
    let fx = gx - x0 as f32;
    let fy = gy - y0 as f32;
    let gw = grid.width as usize;

    // Crease cells are already rasterized bilinearly (`grid_raster.rs`), so bilinear
    // evaluation stays C0-continuous across folds without nearest-neighbor mosaic artifacts.
    let idx00 = y0 * gw + x0;
    let i00 = idx00 * 2;
    let i10 = (idx00 + 1) * 2;
    let i01 = (idx00 + gw) * 2;
    let i11 = (idx00 + gw + 1) * 2;
    let c0x = grid.coords_xy[i00] * (1.0 - fx) + grid.coords_xy[i10] * fx;
    let c1x = grid.coords_xy[i01] * (1.0 - fx) + grid.coords_xy[i11] * fx;
    let c0y = grid.coords_xy[i00 + 1] * (1.0 - fx) + grid.coords_xy[i10 + 1] * fx;
    let c1y = grid.coords_xy[i01 + 1] * (1.0 - fx) + grid.coords_xy[i11 + 1] * fx;
    [c0x * (1.0 - fy) + c1x * fy, c0y * (1.0 - fy) + c1y * fy]
}

/// Evaluates `cam_xy = (x, y)` and the analytical bilinear Jacobian inverse `J^-1`
/// (`[du/dx, du/dy, dv/dx, dv/dy]`) in a single grid cell lookup.
#[inline]
pub(super) fn eval_backward_coord_and_inv_jacobian_with_ref(
    grid: &BackwardDisplacementGrid,
    doc_u: f32,
    doc_v: f32,
    ref_det: f32,
) -> ([f32; 2], [f32; 4]) {
    if grid.width < 2 || grid.height < 2 {
        return ([grid.coords_xy[0], grid.coords_xy[1]], [1.0, 0.0, 0.0, 1.0]);
    }

    let doc_span_x = grid.output_doc_width.saturating_sub(1).max(1) as f32;
    let doc_span_y = grid.output_doc_height.saturating_sub(1).max(1) as f32;
    let step_gx = ((grid.width - 1) as f32) / doc_span_x;
    let step_gy = ((grid.height - 1) as f32) / doc_span_y;
    let max_gx = (grid.width - 1) as f32;
    let max_gy = (grid.height - 1) as f32;
    let gx = (doc_u * step_gx).clamp(0.0, max_gx);
    let gy = (doc_v * step_gy).clamp(0.0, max_gy);
    let x0 = (gx.floor() as usize).min(grid.width as usize - 2);
    let y0 = (gy.floor() as usize).min(grid.height as usize - 2);
    let fx = gx - x0 as f32;
    let fy = gy - y0 as f32;
    let gw = grid.width as usize;

    let idx00 = y0 * gw + x0;
    let i00 = idx00 * 2;
    let i10 = (idx00 + 1) * 2;
    let i01 = (idx00 + gw) * 2;
    let i11 = (idx00 + gw + 1) * 2;
    let x00 = grid.coords_xy[i00];
    let y00 = grid.coords_xy[i00 + 1];
    let x10 = grid.coords_xy[i10];
    let y10 = grid.coords_xy[i10 + 1];
    let x01 = grid.coords_xy[i01];
    let y01 = grid.coords_xy[i01 + 1];
    let x11 = grid.coords_xy[i11];
    let y11 = grid.coords_xy[i11 + 1];

    let omx = 1.0 - fx;
    let omy = 1.0 - fy;
    let cam_x = (x00 * omx + x10 * fx) * omy + (x01 * omx + x11 * fx) * fy;
    let cam_y = (y00 * omx + y10 * fx) * omy + (y01 * omx + y11 * fx) * fy;

    let mut j_u = [
        ((x10 - x00) * omy + (x11 - x01) * fy) * step_gx,
        ((y10 - y00) * omy + (y11 - y01) * fy) * step_gx,
    ];
    let mut j_v = [
        ((x01 - x00) * omx + (x11 - x10) * fx) * step_gy,
        ((y01 - y00) * omx + (y11 - y10) * fx) * step_gy,
    ];
    let det_raw = j_u[0] * j_v[1] - j_v[0] * j_u[1];
    let det_norm = det_raw / ref_det;

    // Enforce sensor reconstruction floor (>= 1.0 texel) and 6x6 support bound (<= 2.0 texels)
    // while preserving local warp orientation and anisotropy; skip sqrt when squared length is in [1, 4].
    let len_u_sq = j_u[0] * j_u[0] + j_u[1] * j_u[1];
    if len_u_sq < 1e-8 {
        j_u = [1.0, 0.0];
    } else if len_u_sq < 1.0 {
        let s = 1.0 / len_u_sq.sqrt();
        j_u[0] *= s;
        j_u[1] *= s;
    } else if len_u_sq > 4.0 {
        let s = 2.0 / len_u_sq.sqrt();
        j_u[0] *= s;
        j_u[1] *= s;
    }

    let len_v_sq = j_v[0] * j_v[0] + j_v[1] * j_v[1];
    if len_v_sq < 1e-8 {
        j_v = [0.0, 1.0];
    } else if len_v_sq < 1.0 {
        let s = 1.0 / len_v_sq.sqrt();
        j_v[0] *= s;
        j_v[1] *= s;
    } else if len_v_sq > 4.0 {
        let s = 2.0 / len_v_sq.sqrt();
        j_v[0] *= s;
        j_v[1] *= s;
    }

    let det = j_u[0] * j_v[1] - j_v[0] * j_u[1];
    let inv_j = if det_norm < 0.15 || det < 0.15 || !det.is_finite() || !det_norm.is_finite() {
        [1.0, 0.0, 0.0, 1.0]
    } else {
        let inv_det = 1.0 / det;
        [
            j_v[1] * inv_det,
            -j_v[0] * inv_det,
            -j_u[1] * inv_det,
            j_u[0] * inv_det,
        ]
    };

    ([cam_x, cam_y], inv_j)
}

/// Evaluates `cam_xy = (x, y)` and the regularized inverse Jacobian `J^-1` (`[du/dx, du/dy, dv/dx, dv/dy]`).
#[inline]
#[cfg(test)]
pub(super) fn eval_backward_coord_and_inv_jacobian(
    grid: &BackwardDisplacementGrid,
    doc_u: f32,
    doc_v: f32,
) -> ([f32; 2], [f32; 4]) {
    eval_backward_coord_and_inv_jacobian_with_ref(grid, doc_u, doc_v, compute_grid_ref_det(grid))
}

/// Partition-of-unity true 2D tensor-product `Jacobian`-anisotropic (`J^-1`) `6x6` Lanczos-3 gather
/// over a packed `[r, g, b, 0.0]` linear-light source window using `LANCZOS3_UNIT_PHASE` and 4-lane FMAs.
#[inline]
pub(super) fn gather_lanczos3_rgba(
    src: &LinearRgbaSource,
    cam_xy: [f32; 2],
    inv_j: [f32; 4],
    lanczos_lut: &[f32; LANCZOS_LUT_STEPS + 1],
    phase_lut: &[[f32; 6]; LANCZOS_PHASE_STEPS + 1],
) -> [f32; 3] {
    let base_x = cam_xy[0].floor() as i32;
    let base_y = cam_xy[1].floor() as i32;
    let max_x = src.width as i32 - 1;
    let max_y = src.height as i32 - 1;
    let row_stride = src.width as usize;

    if inv_j[1].abs() < 1e-4 && inv_j[2].abs() < 1e-4 {
        let (wx, wy) = if (inv_j[0] - 1.0).abs() < 1e-2 && (inv_j[3] - 1.0).abs() < 1e-2 {
            let fx = (cam_xy[0] - base_x as f32).clamp(0.0, 1.0);
            let fy = (cam_xy[1] - base_y as f32).clamp(0.0, 1.0);
            let px = ((fx * (LANCZOS_PHASE_STEPS as f32)) + 0.5) as usize;
            let py = ((fy * (LANCZOS_PHASE_STEPS as f32)) + 0.5) as usize;
            (
                phase_lut[px.min(LANCZOS_PHASE_STEPS)],
                phase_lut[py.min(LANCZOS_PHASE_STEPS)],
            )
        } else {
            let dx0 = (base_x - 2) as f32 - cam_xy[0];
            let dy0 = (base_y - 2) as f32 - cam_xy[1];
            let mut wx = [0.0f32; 6];
            let mut wy = [0.0f32; 6];
            let mut sum_wx = 0.0f32;
            let mut sum_wy = 0.0f32;
            for i in 0..6 {
                let fi = i as f32;
                let vx = lanczos3_weight_lut(inv_j[0] * (dx0 + fi), lanczos_lut);
                let vy = lanczos3_weight_lut(inv_j[3] * (dy0 + fi), lanczos_lut);
                wx[i] = vx;
                wy[i] = vy;
                sum_wx += vx;
                sum_wy += vy;
            }
            let inv_wx = 1.0 / sum_wx.abs().max(1e-5);
            let inv_wy = 1.0 / sum_wy.abs().max(1e-5);
            for i in 0..6 {
                wx[i] *= inv_wx;
                wy[i] *= inv_wy;
            }
            (wx, wy)
        };

        let mut acc = [0.0f32; 4];
        if base_x >= 2 && base_x + 3 <= max_x && base_y >= 2 && base_y + 3 <= max_y {
            let x0 = (base_x - 2) as usize;
            let y0 = (base_y - 2) as usize;
            for (mi, &w_row) in wy.iter().enumerate() {
                if w_row.abs() < 1e-6 {
                    continue;
                }
                let off = (y0 + mi) * row_stride + x0;
                let row = &src.rgba[off..off + 6];
                let r_sum = fmadd4(
                    fmadd4(
                        fmadd4(
                            fmadd4(fmadd4(mul4(row[0], wx[0]), row[1], wx[1]), row[2], wx[2]),
                            row[3],
                            wx[3],
                        ),
                        row[4],
                        wx[4],
                    ),
                    row[5],
                    wx[5],
                );
                acc = fmadd4(acc, r_sum, w_row);
            }
        } else {
            let sx_idx: [usize; 6] =
                std::array::from_fn(|ni| (base_x + (ni as i32 - 2)).clamp(0, max_x) as usize);
            for (mi, &w_row) in wy.iter().enumerate() {
                if w_row.abs() < 1e-6 {
                    continue;
                }
                let row_off = ((base_y + (mi as i32 - 2)).clamp(0, max_y) as usize) * row_stride;
                let mut r_sum = [0.0f32; 4];
                for (ni, &w_x) in wx.iter().enumerate() {
                    r_sum = fmadd4(r_sum, src.rgba[row_off + sx_idx[ni]], w_x);
                }
                acc = fmadd4(acc, r_sum, w_row);
            }
        }
        return [
            acc[0].clamp(0.0, 1.0),
            acc[1].clamp(0.0, 1.0),
            acc[2].clamp(0.0, 1.0),
        ];
    }

    let sx_idx: [usize; 6] =
        std::array::from_fn(|ni| (base_x + (ni as i32 - 2)).clamp(0, max_x) as usize);
    let sy_rows: [usize; 6] = std::array::from_fn(|mi| {
        ((base_y + (mi as i32 - 2)).clamp(0, max_y) as usize) * row_stride
    });
    let mut acc = [0.0f32; 4];
    let mut w_sum = 0.0f32;
    for (mi, &row_off) in sy_rows.iter().enumerate() {
        let dy = (base_y + (mi as i32 - 2)) as f32 - cam_xy[1];
        let inv1_dy = inv_j[1] * dy;
        let inv3_dy = inv_j[3] * dy;
        for (ni, &sx_i) in sx_idx.iter().enumerate() {
            let dx = (base_x + (ni as i32 - 2)) as f32 - cam_xy[0];
            let du = inv_j[0] * dx + inv1_dy;
            let dv = inv_j[2] * dx + inv3_dy;
            let w = lanczos3_weight_lut(du, lanczos_lut) * lanczos3_weight_lut(dv, lanczos_lut);
            acc = fmadd4(acc, src.rgba[row_off + sx_i], w);
            w_sum += w;
        }
    }

    let inv = 1.0 / w_sum.abs().max(1e-5);
    [
        (acc[0] * inv).clamp(0.0, 1.0),
        (acc[1] * inv).clamp(0.0, 1.0),
        (acc[2] * inv).clamp(0.0, 1.0),
    ]
}

#[cfg(test)]
pub(super) fn gather_lanczos3_linear(
    src: RawImageView<'_>,
    cam_xy: [f32; 2],
    inv_j: [f32; 4],
) -> [f32; 3] {
    let planar = extract_rgb_window_linear_rgba(src, (0, 0, src.width, src.height));
    gather_lanczos3_rgba(&planar, cam_xy, inv_j, &LANCZOS3_LUT, &LANCZOS3_UNIT_PHASE)
}
