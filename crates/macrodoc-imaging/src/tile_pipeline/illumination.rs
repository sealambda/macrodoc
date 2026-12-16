// SPDX-License-Identifier: MPL-2.0

//! Two-stage paper-masked normalized-convolution illumination envelope estimation and photometric
//! normalization (`Profile A` flatbed paper whitening vs. `Profile B` forensic continuous tone).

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

#[inline]
fn smoothstep(edge0: f32, edge1: f32, x: f32) -> f32 {
    let t = ((x - edge0) / (edge1 - edge0).max(1e-5)).clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

/// O(1)-per-pixel separable sliding box average over a 1-channel `w x h` grid (`2` passes
/// approximate a Gaussian kernel with `sigma ≈ radius * 0.82`).
fn box_blur_1ch(src: &[f32], w: usize, h: usize, radius: usize, passes: usize) -> Vec<f32> {
    let mut cur = src.to_vec();
    if w == 0 || h == 0 || radius == 0 || passes == 0 {
        return cur;
    }
    let mut tmp = vec![0.0f32; w * h];
    let r = radius as isize;
    let wm1 = (w - 1) as isize;
    let hm1 = (h - 1) as isize;
    let inv_k = 1.0 / ((2 * radius + 1) as f64);

    for _ in 0..passes {
        for y in 0..h {
            let row = y * w;
            let mut acc = 0.0f64;
            for dx in -r..=r {
                acc += cur[row + dx.clamp(0, wm1) as usize] as f64;
            }
            tmp[row] = (acc * inv_k) as f32;
            for x in 1..w {
                let rem = (x as isize - 1 - r).clamp(0, wm1) as usize;
                let add = (x + radius).min(w - 1);
                acc += cur[row + add] as f64 - cur[row + rem] as f64;
                tmp[row + x] = (acc * inv_k) as f32;
            }
        }
        let mut col = vec![0.0f64; w];
        for dy in -r..=r {
            let row = (dy.clamp(0, hm1) as usize) * w;
            for x in 0..w {
                col[x] += tmp[row + x] as f64;
            }
        }
        for x in 0..w {
            cur[x] = (col[x] * inv_k) as f32;
        }
        for y in 1..h {
            let rem_row = ((y as isize - 1 - r).clamp(0, hm1) as usize) * w;
            let add_row = (y + radius).min(h - 1) * w;
            let dst_row = y * w;
            for x in 0..w {
                col[x] += tmp[add_row + x] as f64 - tmp[rem_row + x] as f64;
                cur[dst_row + x] = (col[x] * inv_k) as f32;
            }
        }
    }
    cur
}

/// Separable sliding max filter over a 1-channel `w x h` grid.
fn dilate_1ch(src: &[f32], w: usize, h: usize, radius: usize) -> Vec<f32> {
    if w == 0 || h == 0 || radius == 0 {
        return src.to_vec();
    }
    let mut tmp = vec![0.0f32; w * h];
    let mut out = vec![0.0f32; w * h];
    let r = radius as isize;
    let wm1 = (w - 1) as isize;
    let hm1 = (h - 1) as isize;
    for y in 0..h {
        let row = y * w;
        for x in 0..w {
            let mut m = f32::NEG_INFINITY;
            let xi = x as isize;
            for dx in -r..=r {
                m = m.max(src[row + (xi + dx).clamp(0, wm1) as usize]);
            }
            tmp[row + x] = m;
        }
    }
    for y in 0..h {
        let yi = y as isize;
        for x in 0..w {
            let mut m = f32::NEG_INFINITY;
            for dy in -r..=r {
                m = m.max(tmp[(yi + dy).clamp(0, hm1) as usize * w + x]);
            }
            out[y * w + x] = m;
        }
    }
    out
}

fn rect_mean_rgb(
    lin_rgb: &[f32],
    gw: usize,
    x0: usize,
    x1: usize,
    y0: usize,
    y1: usize,
) -> [f32; 3] {
    let mut sum = [0.0f32; 3];
    let mut cnt = 0.0f32;
    for y in y0..y1 {
        for x in x0..x1 {
            let o = (y * gw + x) * 3;
            sum[0] += lin_rgb[o];
            sum[1] += lin_rgb[o + 1];
            sum[2] += lin_rgb[o + 2];
            cnt += 1.0;
        }
    }
    let inv = 1.0 / cnt.max(1.0);
    [sum[0] * inv, sum[1] * inv, sum[2] * inv]
}

/// Computes a smooth coarse paper envelope (`~gw/4 x gh/4`) via high-quantile cell sampling,
/// wide dilation (bridging dark logos/barcodes), and 2-pass smoothing, then bilinearly upsamples
/// back to `(gw, gh)`.
fn build_coarse_paper_envelope(lin_rgb: &[f32], gw: usize, gh: usize) -> Vec<[f32; 3]> {
    let cw = (gw / 4).clamp(4, 128).min(gw);
    let ch = (gh / 4).clamp(4, 128).min(gh);
    let mut coarse = [
        vec![0.04f32; cw * ch],
        vec![0.04f32; cw * ch],
        vec![0.04f32; cw * ch],
    ];
    for cy in 0..ch {
        let y0 = (cy * gh) / ch;
        let y1 = (((cy + 1) * gh) / ch).max(y0 + 1).min(gh);
        let y_mid = (y0 + y1) / 2;
        for cx in 0..cw {
            let x0 = (cx * gw) / cw;
            let x1 = (((cx + 1) * gw) / cw).max(x0 + 1).min(gw);
            let x_mid = (x0 + x1) / 2;
            // Average 4 sub-quadrants and pick the 3rd largest (75th-85th percentile): rejects
            // single-pixel bright noise while staying resilient to dense text inside the cell.
            let q_rgb = [
                rect_mean_rgb(lin_rgb, gw, x0, x_mid.max(x0 + 1), y0, y_mid.max(y0 + 1)),
                rect_mean_rgb(lin_rgb, gw, x_mid.min(x1 - 1), x1, y0, y_mid.max(y0 + 1)),
                rect_mean_rgb(lin_rgb, gw, x0, x_mid.max(x0 + 1), y_mid.min(y1 - 1), y1),
                rect_mean_rgb(lin_rgb, gw, x_mid.min(x1 - 1), x1, y_mid.min(y1 - 1), y1),
            ];
            let idx = cy * cw + cx;
            for c in 0..3 {
                let mut vals = [q_rgb[0][c], q_rgb[1][c], q_rgb[2][c], q_rgb[3][c]];
                vals.sort_by(f32::total_cmp);
                coarse[c][idx] = vals[2].max(0.04);
            }
        }
    }

    let r_dil = (cw.max(ch) / 8).clamp(1, 16);
    let r_blur = (cw.max(ch) / 12).clamp(1, 10);
    for plane in &mut coarse {
        let dil = dilate_1ch(plane, cw, ch, r_dil);
        *plane = box_blur_1ch(&dil, cw, ch, r_blur, 2);
    }

    let mut upsampled = vec![[0.04f32; 3]; gw * gh];
    let sx_scale = (cw.saturating_sub(1) as f32) / (gw.saturating_sub(1).max(1) as f32);
    let sy_scale = (ch.saturating_sub(1) as f32) / (gh.saturating_sub(1).max(1) as f32);
    for y in 0..gh {
        let fy_g = y as f32 * sy_scale;
        let y0 = (fy_g.floor() as usize).min(ch.saturating_sub(1));
        let y1 = (y0 + 1).min(ch.saturating_sub(1));
        let fy = fy_g - y0 as f32;
        for x in 0..gw {
            let fx_g = x as f32 * sx_scale;
            let x0 = (fx_g.floor() as usize).min(cw.saturating_sub(1));
            let x1 = (x0 + 1).min(cw.saturating_sub(1));
            let fx = fx_g - x0 as f32;
            let mut rgb = [0.04f32; 3];
            for c in 0..3 {
                let v00 = coarse[c][y0 * cw + x0];
                let v10 = coarse[c][y0 * cw + x1];
                let v01 = coarse[c][y1 * cw + x0];
                let v11 = coarse[c][y1 * cw + x1];
                let v0 = v00 * (1.0 - fx) + v10 * fx;
                let v1 = v01 * (1.0 - fx) + v11 * fx;
                rgb[c] = (v0 * (1.0 - fy) + v1 * fy).max(0.04);
            }
            upsampled[y * gw + x] = rgb;
        }
    }
    upsampled
}

/// Estimates the smooth document illumination surface from rectified linear-light RGB using
/// chroma-aware paper-masked normalized convolution (eliminating shadows and fold shading while
/// preventing halos around dark ink, solid logos, and colored stamps).
fn estimate_paper_masked_illumination(
    lin_rgb: Vec<f32>,
    grid_w: u32,
    grid_h: u32,
) -> IlluminationGrid {
    let gw = grid_w.max(1) as usize;
    let gh = grid_h.max(1) as usize;
    let total = gw * gh;
    if gw < 4 || gh < 4 {
        let env = lin_rgb.into_iter().map(|v| v.max(0.04)).collect();
        return IlluminationGrid {
            width: grid_w,
            height: grid_h,
            rgb_linear: env,
        };
    }

    let bg_coarse = build_coarse_paper_envelope(&lin_rgb, gw, gh);

    let y_lin: Vec<f32> = lin_rgb
        .as_chunks::<3>()
        .0
        .iter()
        .map(|&[r, g, b]| 0.2126 * r + 0.7152 * g + 0.0722 * b)
        .collect();
    let r_local = (gw.max(gh) / 48).clamp(2, 10);
    let local_max_y = dilate_1ch(&y_lin, gw, gh, r_local);

    let mut weights = vec![0.0f32; total];
    let mut w_r = vec![0.0f32; total];
    let mut w_g = vec![0.0f32; total];
    let mut w_b = vec![0.0f32; total];
    for i in 0..total {
        let o = i * 3;
        let r = lin_rgb[o];
        let g = lin_rgb[o + 1];
        let b = lin_rgb[o + 2];
        let c = bg_coarse[i];
        let y_c = (0.2126 * c[0] + 0.7152 * c[1] + 0.0722 * c[2]).max(0.04);
        let rel_local = y_lin[i] / local_max_y[i].max(0.04);
        let rel_coarse = y_lin[i] / y_c;
        let max_ch = r.max(g).max(b).max(0.04);
        let min_ch = r.min(g).min(b);
        let sat = (max_ch - min_ch) / max_ch;

        let w_local = smoothstep(0.68, 0.88, rel_local);
        let w_coarse = smoothstep(0.22, 0.45, rel_coarse);
        let w_chroma = 1.0 - smoothstep(0.22, 0.48, sat);
        let w = w_local * w_coarse * w_chroma;

        weights[i] = w;
        w_r[i] = w * r;
        w_g[i] = w * g;
        w_b[i] = w * b;
    }

    let r_nc = (gw.max(gh) / 36).clamp(2, 14);
    let w_blur = box_blur_1ch(&weights, gw, gh, r_nc, 2);
    let num_r = box_blur_1ch(&w_r, gw, gh, r_nc, 2);
    let num_g = box_blur_1ch(&w_g, gw, gh, r_nc, 2);
    let num_b = box_blur_1ch(&w_b, gw, gh, r_nc, 2);

    let mut env = vec![0.04f32; total * 3];
    for i in 0..total {
        let wb = w_blur[i];
        let alpha = (wb / 0.15).clamp(0.0, 1.0);
        let inv_wb = 1.0 / wb.max(1e-4);
        let c = bg_coarse[i];
        let o = i * 3;
        env[o] = (alpha * (num_r[i] * inv_wb) + (1.0 - alpha) * c[0]).max(0.04);
        env[o + 1] = (alpha * (num_g[i] * inv_wb) + (1.0 - alpha) * c[1]).max(0.04);
        env[o + 2] = (alpha * (num_b[i] * inv_wb) + (1.0 - alpha) * c[2]).max(0.04);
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
    if src.width == 0 || src.height == 0 || src.channels < 3 {
        return IlluminationGrid {
            width: grid_w,
            height: grid_h,
            rgb_linear: vec![1.0f32; gw * gh * 3],
        };
    }

    let doc_max_u = grid.output_doc_width.saturating_sub(1) as f32;
    let doc_max_v = grid.output_doc_height.saturating_sub(1) as f32;
    let max_sx = src.width.saturating_sub(1) as f32;
    let max_sy = src.height.saturating_sub(1) as f32;
    let sw = src.width as usize;
    let sh = src.height as usize;
    let srgb_lut = &*SRGB_U8_TO_LINEAR_LUT;

    let mut lin_rgb = vec![0.0f32; gw * gh * 3];
    for gy in 0..gh {
        let doc_v = if gh > 1 {
            (gy as f32 / (gh - 1) as f32) * doc_max_v
        } else {
            0.0
        };
        for gx in 0..gw {
            let doc_u = if gw > 1 {
                (gx as f32 / (gw - 1) as f32) * doc_max_u
            } else {
                0.0
            };
            let cam = eval_backward_coord(grid, doc_u, doc_v);
            let cx = cam[0].clamp(0.0, max_sx);
            let cy = cam[1].clamp(0.0, max_sy);
            let x0 = (cx.floor() as usize).min(sw.saturating_sub(1));
            let y0 = (cy.floor() as usize).min(sh.saturating_sub(1));
            let x1 = (x0 + 1).min(sw.saturating_sub(1));
            let y1 = (y0 + 1).min(sh.saturating_sub(1));
            let fx = cx - x0 as f32;
            let fy = cy - y0 as f32;
            let w00 = (1.0 - fx) * (1.0 - fy);
            let w10 = fx * (1.0 - fy);
            let w01 = (1.0 - fx) * fy;
            let w11 = fx * fy;
            let o00 = (y0 * sw + x0) * src.channels;
            let o10 = (y0 * sw + x1) * src.channels;
            let o01 = (y1 * sw + x0) * src.channels;
            let o11 = (y1 * sw + x1) * src.channels;
            let dst = (gy * gw + gx) * 3;
            for ch in 0..3 {
                lin_rgb[dst + ch] = w00 * srgb_lut[src.data[o00 + ch] as usize]
                    + w10 * srgb_lut[src.data[o10 + ch] as usize]
                    + w01 * srgb_lut[src.data[o01 + ch] as usize]
                    + w11 * srgb_lut[src.data[o11 + ch] as usize];
            }
        }
    }

    estimate_paper_masked_illumination(lin_rgb, grid_w, grid_h)
}

/// Builds a smooth `512x384` `IlluminationGrid` directly over an axis-aligned / already-rectified frame.
pub fn build_illumination_grid(
    src: RawImageView<'_>,
    grid_w: u32,
    grid_h: u32,
) -> IlluminationGrid {
    let gw = grid_w.max(1) as usize;
    let gh = grid_h.max(1) as usize;
    if src.width == 0 || src.height == 0 || src.channels < 3 {
        return IlluminationGrid {
            width: grid_w,
            height: grid_h,
            rgb_linear: vec![1.0f32; gw * gh * 3],
        };
    }

    let sw = src.width as usize;
    let sh = src.height as usize;
    let srgb_lut = &*SRGB_U8_TO_LINEAR_LUT;
    let mut lin_rgb = vec![0.0f32; gw * gh * 3];
    for gy in 0..gh {
        let y0 = (gy * sh) / gh;
        let y1 = (((gy + 1) * sh) / gh).max(y0 + 1).min(sh);
        for gx in 0..gw {
            let x0 = (gx * sw) / gw;
            let x1 = (((gx + 1) * sw) / gw).max(x0 + 1).min(sw);
            let mut sum = [0.0f32; 3];
            let mut cnt = 0.0f32;
            for y in y0..y1 {
                for x in x0..x1 {
                    let off = (y * sw + x) * src.channels;
                    sum[0] += srgb_lut[src.data[off] as usize];
                    sum[1] += srgb_lut[src.data[off + 1] as usize];
                    sum[2] += srgb_lut[src.data[off + 2] as usize];
                    cnt += 1.0;
                }
            }
            let inv = 1.0 / cnt.max(1.0);
            let dst = (gy * gw + gx) * 3;
            lin_rgb[dst] = sum[0] * inv;
            lin_rgb[dst + 1] = sum[1] * inv;
            lin_rgb[dst + 2] = sum[2] * inv;
        }
    }

    estimate_paper_masked_illumination(lin_rgb, grid_w, grid_h)
}
