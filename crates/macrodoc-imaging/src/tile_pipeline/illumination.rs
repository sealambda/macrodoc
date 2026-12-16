// SPDX-License-Identifier: MPL-2.0

//! Smooth linear-light morphological illumination envelope estimation and photometric normalization.

use crate::{BackwardDisplacementGrid, CaptureProfile, EnhancementParams, IlluminationGrid};

use super::resampler::{RawImageView, SRGB_U8_TO_LINEAR_LUT, eval_backward_coord};

/// Samples linear-light illumination envelope (`>= 0.04` denominator floor) with bilinear filtering.
#[inline]
pub(super) fn sample_illum_linear(
    illum: &IlluminationGrid,
    doc_u: f32,
    doc_v: f32,
    doc_w: u32,
    doc_h: u32,
) -> [f32; 3] {
    let gx = (doc_u / (doc_w - 1).max(1) as f32) * (illum.width - 1).max(1) as f32;
    let gy = (doc_v / (doc_h - 1).max(1) as f32) * (illum.height - 1).max(1) as f32;
    let x0 = (gx.floor() as usize).min(illum.width.saturating_sub(2) as usize);
    let y0 = (gy.floor() as usize).min(illum.height.saturating_sub(2) as usize);
    let x1 = (x0 + 1).min(illum.width.saturating_sub(1) as usize);
    let y1 = (y0 + 1).min(illum.height.saturating_sub(1) as usize);
    let fx = (gx - x0 as f32).clamp(0.0, 1.0);
    let fy = (gy - y0 as f32).clamp(0.0, 1.0);
    let w = illum.width as usize;

    let mut out = [0.04f32; 3];
    for ch in 0..3 {
        let v00 = illum.rgb_linear[(y0 * w + x0) * 3 + ch];
        let v10 = illum.rgb_linear[(y0 * w + x1) * 3 + ch];
        let v01 = illum.rgb_linear[(y1 * w + x0) * 3 + ch];
        let v11 = illum.rgb_linear[(y1 * w + x1) * 3 + ch];
        let v0 = v00 * (1.0 - fx) + v10 * fx;
        let v1 = v01 * (1.0 - fx) + v11 * fx;
        out[ch] = (v0 * (1.0 - fy) + v1 * fy).max(0.04);
    }
    out
}

#[inline]
pub(super) fn normalize_linear_rgb(
    lin: [f32; 3],
    l_env: [f32; 3],
    params: &EnhancementParams,
) -> [f32; 3] {
    if params.profile == CaptureProfile::ProfileBForensic {
        // Forensic continuous tone preserves raw capture chromaticity cleanly without aggressive gain shifts.
        let scalar_l = (0.2126 * l_env[0] + 0.7152 * l_env[1] + 0.0722 * l_env[2]).max(0.25);
        [
            ((lin[0] / scalar_l) * params.white_balance_rgb[0]).clamp(0.0, 1.0),
            ((lin[1] / scalar_l) * params.white_balance_rgb[1]).clamp(0.0, 1.0),
            ((lin[2] / scalar_l) * params.white_balance_rgb[2]).clamp(0.0, 1.0),
        ]
    } else {
        [
            ((lin[0] / l_env[0]) * params.white_balance_rgb[0]).clamp(0.0, 1.0),
            ((lin[1] / l_env[1]) * params.white_balance_rgb[1]).clamp(0.0, 1.0),
            ((lin[2] / l_env[2]) * params.white_balance_rgb[2]).clamp(0.0, 1.0),
        ]
    }
}

fn finish_illumination_envelope(mut env: Vec<f32>, grid_w: u32, grid_h: u32) -> IlluminationGrid {
    let gw = grid_w.max(1) as usize;
    let gh = grid_h.max(1) as usize;

    // Stage 2: Separable morphological closing (dilate -> erode) + guided/box smoothing
    // when the grid is large enough (>= 32 px).
    if gw < 32 || gh < 32 {
        return IlluminationGrid {
            width: grid_w,
            height: grid_h,
            rgb_linear: env,
        };
    }

    let radius = (gw / 192).clamp(1, 2) as isize;
    let mut tmp = vec![0.04f32; gw * gh * 3];
    let mut dilated = vec![0.04f32; gw * gh * 3];

    // Separable dilation (H then V)
    for y in 0..gh {
        for x in 0..gw {
            let mut m = [0.04f32; 3];
            for dx in -radius..=radius {
                let xx = (x as isize + dx).clamp(0, gw as isize - 1) as usize;
                let idx = (y * gw + xx) * 3;
                m[0] = m[0].max(env[idx]);
                m[1] = m[1].max(env[idx + 1]);
                m[2] = m[2].max(env[idx + 2]);
            }
            let out = (y * gw + x) * 3;
            tmp[out..out + 3].copy_from_slice(&m);
        }
    }
    for y in 0..gh {
        for x in 0..gw {
            let mut m = [0.04f32; 3];
            for dy in -radius..=radius {
                let yy = (y as isize + dy).clamp(0, gh as isize - 1) as usize;
                let idx = (yy * gw + x) * 3;
                m[0] = m[0].max(tmp[idx]);
                m[1] = m[1].max(tmp[idx + 1]);
                m[2] = m[2].max(tmp[idx + 2]);
            }
            let out = (y * gw + x) * 3;
            dilated[out..out + 3].copy_from_slice(&m);
        }
    }

    // Separable erosion (H then V)
    for y in 0..gh {
        for x in 0..gw {
            let mut m = [1.0f32; 3];
            for dx in -radius..=radius {
                let xx = (x as isize + dx).clamp(0, gw as isize - 1) as usize;
                let idx = (y * gw + xx) * 3;
                m[0] = m[0].min(dilated[idx]);
                m[1] = m[1].min(dilated[idx + 1]);
                m[2] = m[2].min(dilated[idx + 2]);
            }
            let out = (y * gw + x) * 3;
            tmp[out..out + 3].copy_from_slice(&m);
        }
    }
    for y in 0..gh {
        for x in 0..gw {
            let mut m = [1.0f32; 3];
            for dy in -radius..=radius {
                let yy = (y as isize + dy).clamp(0, gh as isize - 1) as usize;
                let idx = (yy * gw + x) * 3;
                m[0] = m[0].min(tmp[idx]);
                m[1] = m[1].min(tmp[idx + 1]);
                m[2] = m[2].min(tmp[idx + 2]);
            }
            let out = (y * gw + x) * 3;
            env[out] = m[0].max(0.04);
            env[out + 1] = m[1].max(0.04);
            env[out + 2] = m[2].max(0.04);
        }
    }

    // Separable 3x3 smoothing pass for smooth harmonic illumination field
    for y in 0..gh {
        for x in 0..gw {
            let mut acc = [0.0f32; 3];
            let mut wsum = 0.0f32;
            for (dx, w) in [(-1isize, 1.0f32), (0, 2.0), (1, 1.0)] {
                let xx = (x as isize + dx).clamp(0, gw as isize - 1) as usize;
                let idx = (y * gw + xx) * 3;
                acc[0] += w * env[idx];
                acc[1] += w * env[idx + 1];
                acc[2] += w * env[idx + 2];
                wsum += w;
            }
            let out = (y * gw + x) * 3;
            tmp[out] = acc[0] / wsum;
            tmp[out + 1] = acc[1] / wsum;
            tmp[out + 2] = acc[2] / wsum;
        }
    }
    for y in 0..gh {
        for x in 0..gw {
            let mut acc = [0.0f32; 3];
            let mut wsum = 0.0f32;
            for (dy, w) in [(-1isize, 1.0f32), (0, 2.0), (1, 1.0)] {
                let yy = (y as isize + dy).clamp(0, gh as isize - 1) as usize;
                let idx = (yy * gw + x) * 3;
                acc[0] += w * tmp[idx];
                acc[1] += w * tmp[idx + 1];
                acc[2] += w * tmp[idx + 2];
                wsum += w;
            }
            let out = (y * gw + x) * 3;
            env[out] = (acc[0] / wsum).max(0.04);
            env[out + 1] = (acc[1] / wsum).max(0.04);
            env[out + 2] = (acc[2] / wsum).max(0.04);
        }
    }

    IlluminationGrid {
        width: grid_w,
        height: grid_h,
        rgb_linear: env,
    }
}

/// Builds a smooth `512x384` `IlluminationGrid` in **document space** by evaluating `grid`
/// (`eval_backward_coord`) at every document illumination node, ensuring warped captures never
/// sample off-page background/table pixels or divide by lighting from the wrong physical location.
pub fn build_illumination_grid_for_document(
    src: RawImageView<'_>,
    grid: &BackwardDisplacementGrid,
    grid_w: u32,
    grid_h: u32,
) -> IlluminationGrid {
    let gw = grid_w.max(1) as usize;
    let gh = grid_h.max(1) as usize;
    let mut env = vec![1.0f32; gw * gh * 3];
    if src.width == 0 || src.height == 0 || src.channels < 3 {
        return IlluminationGrid {
            width: grid_w,
            height: grid_h,
            rgb_linear: env,
        };
    }

    let doc_max_u = grid.output_doc_width.saturating_sub(1) as f32;
    let doc_max_v = grid.output_doc_height.saturating_sub(1) as f32;
    let step_u = (doc_max_u / 24.0).max(2.0);
    let step_v = (doc_max_v / 24.0).max(2.0);
    let max_sx = src.width as i32 - 1;
    let max_sy = src.height as i32 - 1;
    let srgb_lut = &*SRGB_U8_TO_LINEAR_LUT;

    for gy in 0..gh {
        let doc_v0 = if gh > 1 {
            (gy as f32 / (gh - 1) as f32) * doc_max_v
        } else {
            0.0
        };
        for gx in 0..gw {
            let doc_u0 = if gw > 1 {
                (gx as f32 / (gw - 1) as f32) * doc_max_u
            } else {
                0.0
            };
            let mut max_c = [0.04f32; 3];
            let mut sum_c = [0.0f32; 3];
            let mut cnt = 0.0f32;
            for dy in -2..=2 {
                let dv = (doc_v0 + dy as f32 * step_v).clamp(0.0, doc_max_v);
                for dx in -2..=2 {
                    let du = (doc_u0 + dx as f32 * step_u).clamp(0.0, doc_max_u);
                    let cam = eval_backward_coord(grid, du, dv);
                    let xx = (cam[0].round() as i32).clamp(0, max_sx) as usize;
                    let yy = (cam[1].round() as i32).clamp(0, max_sy) as usize;
                    let off = (yy * src.width as usize + xx) * src.channels;
                    let vr = srgb_lut[src.data[off] as usize];
                    let vg = srgb_lut[src.data[off + 1] as usize];
                    let vb = srgb_lut[src.data[off + 2] as usize];
                    max_c[0] = max_c[0].max(vr);
                    max_c[1] = max_c[1].max(vg);
                    max_c[2] = max_c[2].max(vb);
                    sum_c[0] += vr;
                    sum_c[1] += vg;
                    sum_c[2] += vb;
                    cnt += 1.0;
                }
            }
            let out_idx = (gy * gw + gx) * 3;
            for ch in 0..3 {
                let mean = sum_c[ch] / cnt.max(1.0);
                env[out_idx + ch] = (mean * 0.08 + max_c[ch] * 0.92).max(0.04);
            }
        }
    }

    finish_illumination_envelope(env, grid_w, grid_h)
}

/// Builds a smooth `512x384` `IlluminationGrid` directly over an axis-aligned / already-rectified frame.
pub fn build_illumination_grid(
    src: RawImageView<'_>,
    grid_w: u32,
    grid_h: u32,
) -> IlluminationGrid {
    let gw = grid_w.max(1) as usize;
    let gh = grid_h.max(1) as usize;
    let mut env = vec![1.0f32; gw * gh * 3];
    let step_x = ((src.width / 12) as i32).max(4);
    let step_y = ((src.height / 12) as i32).max(4);
    let srgb_lut = &*SRGB_U8_TO_LINEAR_LUT;

    // Stage 1: Initial downsampled linear-light high-percentile envelope.
    for gy in 0..gh {
        let sy0 = ((gy * src.height.saturating_sub(1) as usize) / (gh - 1).max(1)) as i32;
        for gx in 0..gw {
            let sx0 = ((gx * src.width.saturating_sub(1) as usize) / (gw - 1).max(1)) as i32;
            let mut max_c = [0.04f32; 3];
            let mut sum_c = [0.0f32; 3];
            let mut cnt = 0.0f32;
            for dy in -2..=2 {
                let yy = (sy0 + dy * step_y).clamp(0, src.height as i32 - 1) as usize;
                for dx in -2..=2 {
                    let xx = (sx0 + dx * step_x).clamp(0, src.width as i32 - 1) as usize;
                    let off = (yy * src.width as usize + xx) * src.channels;
                    let vr = srgb_lut[src.data[off] as usize];
                    let vg = srgb_lut[src.data[off + 1] as usize];
                    let vb = srgb_lut[src.data[off + 2] as usize];
                    max_c[0] = max_c[0].max(vr);
                    max_c[1] = max_c[1].max(vg);
                    max_c[2] = max_c[2].max(vb);
                    sum_c[0] += vr;
                    sum_c[1] += vg;
                    sum_c[2] += vb;
                    cnt += 1.0;
                }
            }
            let out_idx = (gy * gw + gx) * 3;
            for ch in 0..3 {
                let mean = sum_c[ch] / cnt.max(1.0);
                env[out_idx + ch] = (mean * 0.08 + max_c[ch] * 0.92).max(0.04);
            }
        }
    }

    finish_illumination_envelope(env, grid_w, grid_h)
}
