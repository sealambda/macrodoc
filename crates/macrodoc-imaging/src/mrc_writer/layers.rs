// SPDX-License-Identifier: MPL-2.0

//! MRC Layer 1/2/3 band packing, masked low-resolution box downsampling,
//! multi-grid harmonic pull-push hole fill, parallel layer encoding, and pure-Rust JPEG encoding.

use std::sync::LazyLock;

use gamut_core::{Dimensions, EncodeImage, ImageRef, Rgb8};
use gamut_jpeg::{ChromaSubsampling, JpegEncoder};

use crate::jbig2_seg39::{MaskEncodedStream, encode_lossless_mask_verified_packed};

use super::PdfBuildError;

pub(super) struct MrcLayerInputs {
    pub(super) packed_mask: Vec<u8>,
    pub(super) bg_low: Vec<u8>,
    pub(super) bg_hole: Vec<u8>,
    pub(super) fg_low: Vec<u8>,
    pub(super) fg_hole: Vec<u8>,
    pub(super) fg_cnt: Vec<u16>,
    pub(super) width: u32,
    pub(super) height: u32,
    pub(super) dpi: u32,
    pub(super) bg_w: u32,
    pub(super) bg_h: u32,
    pub(super) fg_w: u32,
    pub(super) fg_h: u32,
    pub(super) target_fg_w: u32,
    pub(super) target_fg_h: u32,
    pub(super) ink_tone: u8,
    pub(super) fg_sub: ChromaSubsampling,
    pub(super) fault_flip_jbig2_byte: Option<usize>,
}

pub(super) struct EncodedMrcLayers {
    pub(super) mask: MaskEncodedStream,
    pub(super) bg_jpeg: Vec<u8>,
    pub(super) fg_jpeg: Vec<u8>,
    pub(super) fg_w: u32,
    pub(super) fg_h: u32,
}

enum LayerEncodeJob {
    Mask {
        packed: Vec<u8>,
        w: u32,
        h: u32,
        dpi: u32,
        fault: Option<usize>,
    },
    Bg {
        rgb: Vec<u8>,
        hole: Vec<u8>,
        w: u32,
        h: u32,
    },
    Fg {
        rgb: Vec<u8>,
        hole: Vec<u8>,
        cnt: Vec<u16>,
        src_w: u32,
        src_h: u32,
        dst_w: u32,
        dst_h: u32,
        ink_tone: u8,
        sub: ChromaSubsampling,
    },
}

enum LayerEncodeOut {
    Mask(MaskEncodedStream),
    Bg(Vec<u8>),
    Fg(Vec<u8>, u32, u32),
}

/// Exact count-weighted masked box downsample from `150 DPI` -> `100 DPI` BEFORE harmonic fill
/// so single-pixel anti-aliased bar edges (`cnt=1`) never outweigh solid ink cores (`cnt=7`)
/// and diffused hole fills never bleed back into foreground strokes.
fn average_weighted_box(
    src: &[u8],
    src_hole: &[u8],
    src_cnt: &[u16],
    sw: usize,
    x_range: std::ops::Range<usize>,
    y_range: std::ops::Range<usize>,
) -> Option<[u8; 3]> {
    let mut sum = [0u64; 3];
    let mut w_tot = 0u64;
    for sy in y_range {
        let row = sy * sw;
        for sx in x_range.clone() {
            let idx = row + sx;
            if src_hole[idx] != 0 {
                continue;
            }
            let w = u64::from(src_cnt[idx].max(1));
            let o = idx * 3;
            sum[0] += u64::from(src[o]) * w;
            sum[1] += u64::from(src[o + 1]) * w;
            sum[2] += u64::from(src[o + 2]) * w;
            w_tot += w;
        }
    }
    let nz = std::num::NonZeroU64::new(w_tot)?;
    Some([
        (sum[0] / nz) as u8,
        (sum[1] / nz) as u8,
        (sum[2] / nz) as u8,
    ])
}

fn downsample_masked_rgb_plane_weighted(
    src: &[u8],
    src_hole: &[u8],
    src_cnt: &[u16],
    src_w: u32,
    src_h: u32,
    dst_w: u32,
    dst_h: u32,
) -> (Vec<u8>, Vec<u8>) {
    let sw = src_w as usize;
    let sh = src_h as usize;
    let dw = dst_w as usize;
    let dh = dst_h as usize;
    let mut out = vec![0u8; dw * dh * 3];
    let mut out_hole = vec![1u8; dw * dh];
    for dy in 0..dh {
        let sy0 = (dy * sh) / dh;
        let sy1 = ((dy + 1) * sh).div_ceil(dh).max(sy0 + 1).min(sh);
        for dx in 0..dw {
            let sx0 = (dx * sw) / dw;
            let sx1 = ((dx + 1) * sw).div_ceil(dw).max(sx0 + 1).min(sw);
            let d_idx = dy * dw + dx;
            if let Some(rgb) = average_weighted_box(src, src_hole, src_cnt, sw, sx0..sx1, sy0..sy1)
            {
                let d = d_idx * 3;
                out[d..d + 3].copy_from_slice(&rgb);
                out_hole[d_idx] = 0;
            }
        }
    }
    (out, out_hole)
}

fn execute_layer_encode_job(job: LayerEncodeJob) -> Result<LayerEncodeOut, PdfBuildError> {
    match job {
        LayerEncodeJob::Mask {
            packed,
            w,
            h,
            dpi,
            fault,
        } => encode_lossless_mask_verified_packed(&packed, w, h, dpi, fault)
            .map(LayerEncodeOut::Mask)
            .map_err(PdfBuildError::from),
        LayerEncodeJob::Bg {
            mut rgb,
            hole,
            w,
            h,
        } => {
            harmonic_fill_plane_striped(&mut rgb, &hole, w as usize, h as usize, [248, 248, 248]);
            drop(hole);
            encode_jpeg_rgb(&rgb, w, h, 80, ChromaSubsampling::Ycbcr420).map(LayerEncodeOut::Bg)
        }
        LayerEncodeJob::Fg {
            rgb,
            hole,
            cnt,
            src_w,
            src_h,
            dst_w,
            dst_h,
            ink_tone,
            sub,
        } => {
            let (mut fg_buf, fg_hole_final, final_fg_w, final_fg_h) =
                if src_w > dst_w || src_h > dst_h {
                    let (down_rgb, down_hole) = downsample_masked_rgb_plane_weighted(
                        &rgb, &hole, &cnt, src_w, src_h, dst_w, dst_h,
                    );
                    (down_rgb, down_hole, dst_w, dst_h)
                } else {
                    (rgb, hole, src_w, src_h)
                };
            drop(cnt);
            harmonic_fill_plane_striped(
                &mut fg_buf,
                &fg_hole_final,
                final_fg_w as usize,
                final_fg_h as usize,
                [ink_tone, ink_tone, ink_tone],
            );
            drop(fg_hole_final);
            encode_jpeg_rgb(&fg_buf, final_fg_w, final_fg_h, 75, sub)
                .map(|jpeg| LayerEncodeOut::Fg(jpeg, final_fg_w, final_fg_h))
        }
    }
}

pub(super) fn encode_mrc_layers_parallel(
    inputs: MrcLayerInputs,
) -> Result<EncodedMrcLayers, PdfBuildError> {
    let jobs = vec![
        LayerEncodeJob::Mask {
            packed: inputs.packed_mask,
            w: inputs.width,
            h: inputs.height,
            dpi: inputs.dpi,
            fault: inputs.fault_flip_jbig2_byte,
        },
        LayerEncodeJob::Bg {
            rgb: inputs.bg_low,
            hole: inputs.bg_hole,
            w: inputs.bg_w,
            h: inputs.bg_h,
        },
        LayerEncodeJob::Fg {
            rgb: inputs.fg_low,
            hole: inputs.fg_hole,
            cnt: inputs.fg_cnt,
            src_w: inputs.fg_w,
            src_h: inputs.fg_h,
            dst_w: inputs.target_fg_w,
            dst_h: inputs.target_fg_h,
            ink_tone: inputs.ink_tone,
            sub: inputs.fg_sub,
        },
    ];
    let encoded_layers = crate::tile_pipeline::run_parallel_jobs(jobs, execute_layer_encode_job);

    let mut mask_stream = None;
    let mut bg_jpeg = None;
    let mut fg_out = None;
    for res in encoded_layers {
        match res? {
            LayerEncodeOut::Mask(m) => mask_stream = Some(m),
            LayerEncodeOut::Bg(b) => bg_jpeg = Some(b),
            LayerEncodeOut::Fg(j, w, h) => fg_out = Some((j, w, h)),
        }
    }
    let mask_stream = mask_stream
        .ok_or_else(|| PdfBuildError::Jpeg("mask encode job did not return".to_owned()))?;
    let bg_jpeg =
        bg_jpeg.ok_or_else(|| PdfBuildError::Jpeg("bg encode job did not return".to_owned()))?;
    let (fg_jpeg, final_fg_w, final_fg_h) =
        fg_out.ok_or_else(|| PdfBuildError::Jpeg("fg encode job did not return".to_owned()))?;
    Ok(EncodedMrcLayers {
        mask: mask_stream,
        bg_jpeg,
        fg_jpeg,
        fg_w: final_fg_w,
        fg_h: final_fg_h,
    })
}

pub(super) fn pack_band_mask_rows(
    band_mask: &[u8],
    packed_mask: &mut [u8],
    w: usize,
    y_start: usize,
    bh: usize,
) {
    let row_bytes = w.div_ceil(8);
    for ly in 0..bh {
        let gy = y_start + ly;
        let src_row = &band_mask[ly * w..(ly + 1) * w];
        let dst_row = &mut packed_mask[gy * row_bytes..(gy + 1) * row_bytes];
        for (x, &m) in src_row.iter().enumerate() {
            if (m & 1) != 0 {
                dst_row[x >> 3] |= 1 << (7 - (x & 7));
            }
        }
    }
}

static SRGB_U8_TO_LINEAR_LUT: LazyLock<[f32; 256]> = LazyLock::new(|| {
    std::array::from_fn(|i| {
        let c = (i as f32) / 255.0;
        if c <= 0.04045 {
            c / 12.92
        } else {
            ((c + 0.055) / 1.055).powf(2.4)
        }
    })
});

#[inline]
fn srgb_u8_to_linear(v: u8) -> f32 {
    SRGB_U8_TO_LINEAR_LUT[v as usize]
}

#[inline]
fn linear_to_srgb_u8(c: f32) -> u8 {
    let c = c.clamp(0.0, 1.0);
    let s = if c <= 0.0031308 {
        c * 12.92
    } else {
        1.055 * c.powf(1.0 / 2.4) - 0.055
    };
    (s * 255.0).round().clamp(0.0, 255.0) as u8
}

fn pull_pyramid_level(prev: &[[f32; 4]], cw: usize, ch: usize) -> (usize, usize, Vec<[f32; 4]>) {
    let nw = cw.div_ceil(2);
    let nh = ch.div_ceil(2);
    let mut next = vec![[0.0f32; 4]; nw * nh];
    for ny in 0..nh {
        let sy0 = ny * 2;
        let sy1 = (sy0 + 1).min(ch - 1);
        for nx in 0..nw {
            let sx0 = nx * 2;
            let sx1 = (sx0 + 1).min(cw - 1);
            let coords = [
                (sx0, sy0),
                (if sx0 + 1 < cw { sx1 } else { usize::MAX }, sy0),
                (sx0, if sy0 + 1 < ch { sy1 } else { usize::MAX }),
                (
                    if sx0 + 1 < cw { sx1 } else { usize::MAX },
                    if sy0 + 1 < ch { sy1 } else { usize::MAX },
                ),
            ];
            let mut sum_rgb = [0.0f32; 3];
            let mut sum_w = 0.0f32;
            for (cx, cy) in coords {
                if cx == usize::MAX || cy == usize::MAX {
                    continue;
                }
                let p = prev[cy * cw + cx];
                if p[3] > 0.0 {
                    sum_rgb[0] += p[0] * p[3];
                    sum_rgb[1] += p[1] * p[3];
                    sum_rgb[2] += p[2] * p[3];
                    sum_w += p[3];
                }
            }
            if sum_w > 0.0 {
                let inv = 1.0 / sum_w;
                next[ny * nw + nx] = [
                    sum_rgb[0] * inv,
                    sum_rgb[1] * inv,
                    sum_rgb[2] * inv,
                    (sum_w * 0.25).clamp(0.0, 1.0),
                ];
            }
        }
    }
    (nw, nh, next)
}

fn push_pyramid_level(
    up: &[[f32; 4]],
    uw: usize,
    uh: usize,
    cur: &mut [[f32; 4]],
    cw: usize,
    ch: usize,
) {
    for y in 0..ch {
        let fy_pos = ((y as f32 + 0.5) * 0.5 - 0.5).clamp(0.0, (uh - 1) as f32);
        let y0 = fy_pos.floor() as usize;
        let y1 = (y0 + 1).min(uh - 1);
        let fy = fy_pos - y0 as f32;
        for x in 0..cw {
            let p = &mut cur[y * cw + x];
            if p[3] >= 1.0 {
                continue;
            }
            let fx_pos = ((x as f32 + 0.5) * 0.5 - 0.5).clamp(0.0, (uw - 1) as f32);
            let x0 = fx_pos.floor() as usize;
            let x1 = (x0 + 1).min(uw - 1);
            let fx = fx_pos - x0 as f32;

            let p00 = up[y0 * uw + x0];
            let p10 = up[y0 * uw + x1];
            let p01 = up[y1 * uw + x0];
            let p11 = up[y1 * uw + x1];
            for c in 0..3 {
                let top = p00[c] * (1.0 - fx) + p10[c] * fx;
                let bot = p01[c] * (1.0 - fx) + p11[c] * fx;
                let coarse_v = top * (1.0 - fy) + bot * fy;
                p[c] = coarse_v * (1.0 - p[3]) + p[c] * p[3];
            }
            p[3] = 1.0;
        }
    }
}

fn relax_harmonic_holes(
    mut cur: Vec<[f32; 4]>,
    mask: &[u8],
    width: usize,
    height: usize,
    hole_mask_val: u8,
) -> Vec<[f32; 4]> {
    let mut next = cur.clone();
    for _ in 0..4 {
        for y in 0..height {
            let ym = y.saturating_sub(1);
            let yp = (y + 1).min(height - 1);
            for x in 0..width {
                let idx = y * width + x;
                if (mask[idx] & 1) != hole_mask_val {
                    continue;
                }
                let xm = x.saturating_sub(1);
                let xp = (x + 1).min(width - 1);
                let l = cur[y * width + xm];
                let r = cur[y * width + xp];
                let u = cur[ym * width + x];
                let d = cur[yp * width + x];
                for c in 0..3 {
                    next[idx][c] = 0.25 * (l[c] + r[c] + u[c] + d[c]);
                }
            }
        }
        std::mem::swap(&mut cur, &mut next);
    }
    cur
}

/// Band-local multi-grid harmonic pull-push (`\nabla^2 R_c = 0`) paper/ink hole fill.
fn harmonic_pull_push_fill_rgb8(
    rgb8: &mut [u8],
    mask: &[u8],
    width: usize,
    height: usize,
    hole_mask_val: u8,
    fallback_rgb: [u8; 3],
) {
    if width == 0 || height == 0 || mask.len() != width * height || rgb8.len() != width * height * 3
    {
        return;
    }

    let n = width * height;
    let mut has_any_hole = false;
    let mut has_any_known = false;
    let mut level0 = vec![[0.0f32; 4]; n];
    for i in 0..n {
        if (mask[i] & 1) == hole_mask_val {
            has_any_hole = true;
        } else {
            has_any_known = true;
            level0[i] = [
                srgb_u8_to_linear(rgb8[i * 3]),
                srgb_u8_to_linear(rgb8[i * 3 + 1]),
                srgb_u8_to_linear(rgb8[i * 3 + 2]),
                1.0,
            ];
        }
    }
    if !has_any_hole {
        return;
    }
    if !has_any_known {
        for i in 0..n {
            rgb8[i * 3] = fallback_rgb[0];
            rgb8[i * 3 + 1] = fallback_rgb[1];
            rgb8[i * 3 + 2] = fallback_rgb[2];
        }
        return;
    }

    let mut levels: Vec<(usize, usize, Vec<[f32; 4]>)> = vec![(width, height, level0)];
    while let Some(&(cw, ch, _)) = levels.last() {
        if cw == 1 && ch == 1 {
            break;
        }
        let next = if let Some((_, _, prev)) = levels.last() {
            pull_pyramid_level(prev, cw, ch)
        } else {
            break;
        };
        levels.push(next);
    }

    if let Some((_, _, root)) = levels.last_mut()
        && root[0][3] <= 0.0
    {
        root[0] = [
            srgb_u8_to_linear(fallback_rgb[0]),
            srgb_u8_to_linear(fallback_rgb[1]),
            srgb_u8_to_linear(fallback_rgb[2]),
            1.0,
        ];
    }

    for lvl in (0..levels.len() - 1).rev() {
        let (left, right) = levels.split_at_mut(lvl + 1);
        let (uw, uh, ref up) = right[0];
        let (cw, ch, ref mut cur) = left[lvl];
        push_pyramid_level(up, uw, uh, cur, cw, ch);
    }

    let Some((_, _, base)) = levels.into_iter().next() else {
        return;
    };
    let cur = relax_harmonic_holes(base, mask, width, height, hole_mask_val);

    for i in 0..n {
        if (mask[i] & 1) == hole_mask_val {
            rgb8[i * 3] = linear_to_srgb_u8(cur[i][0]);
            rgb8[i * 3 + 1] = linear_to_srgb_u8(cur[i][1]);
            rgb8[i * 3 + 2] = linear_to_srgb_u8(cur[i][2]);
        }
    }
}

/// Runs harmonic pull-push hole fill over a low-resolution MRC plane in bounded 256-row strips
/// so peak working RAM stays `< 6 MiB` even at `150 DPI` (`1536x1920`).
fn harmonic_fill_plane_striped(
    plane_rgb8: &mut [u8],
    hole_mask: &[u8],
    width: usize,
    height: usize,
    fallback_rgb: [u8; 3],
) {
    const STRIP_H: usize = 256;
    let mut y = 0usize;
    while y < height {
        let sh = (height - y).min(STRIP_H);
        let px0 = y * width;
        let px1 = (y + sh) * width;
        harmonic_pull_push_fill_rgb8(
            &mut plane_rgb8[px0 * 3..px1 * 3],
            &hole_mask[px0..px1],
            width,
            sh,
            1,
            fallback_rgb,
        );
        y += sh;
    }
}

pub(super) fn flush_masked_downsample_carry(
    carry: &mut Option<(u32, Vec<[u32; 4]>)>,
    dst_rgb8: &mut [u8],
    dst_hole: &mut [u8],
    mut dst_cnt: Option<&mut [u16]>,
    dst_w: u32,
) {
    let Some((dy, acc)) = carry.take() else {
        return;
    };
    let row_px = (dy as usize) * (dst_w as usize);
    for (dx, slot) in acc.iter().enumerate() {
        let cnt = slot[3];
        let p_idx = row_px + dx;
        if let Some(nz) = std::num::NonZeroU32::new(cnt) {
            let d = nz.get();
            let d_off = p_idx * 3;
            dst_rgb8[d_off] = (slot[0] / d) as u8;
            dst_rgb8[d_off + 1] = (slot[1] / d) as u8;
            dst_rgb8[d_off + 2] = (slot[2] / d) as u8;
            dst_hole[p_idx] = 0;
            if let Some(cnt_buf) = dst_cnt.as_deref_mut() {
                cnt_buf[p_idx] = cnt.min(u32::from(u16::MAX)) as u16;
            }
        } else {
            dst_hole[p_idx] = 1;
            if let Some(cnt_buf) = dst_cnt.as_deref_mut() {
                cnt_buf[p_idx] = 0;
            }
        }
    }
}

#[derive(Clone, Copy)]
pub(super) struct BandSlice<'a> {
    pub(super) rgb8: &'a [u8],
    pub(super) mask: &'a [u8],
    pub(super) src_w: u32,
    pub(super) y_start: u32,
    pub(super) band_h: u32,
    pub(super) total_h: u32,
}

pub(super) struct MaskedPlaneAccum<'a> {
    pub(super) rgb8: &'a mut [u8],
    pub(super) hole: &'a mut [u8],
    pub(super) cnt: Option<&'a mut [u16]>,
    pub(super) dst_w: u32,
    pub(super) dst_h: u32,
    pub(super) carry: &'a mut Option<(u32, Vec<[u32; 4]>)>,
}

fn sum_masked_box(
    band: BandSlice<'_>,
    keep_mask_val: u8,
    ly0: usize,
    ly1: usize,
    sx0: usize,
    sx1: usize,
) -> [u32; 4] {
    let w = band.src_w as usize;
    let mut sum = [0u32; 4];
    for yy in ly0..ly1 {
        let row_base = yy * w;
        for xx in sx0..sx1 {
            let idx = row_base + xx;
            if (band.mask[idx] & 1) == keep_mask_val {
                let s_off = idx * 3;
                sum[0] += band.rgb8[s_off] as u32;
                sum[1] += band.rgb8[s_off + 1] as u32;
                sum[2] += band.rgb8[s_off + 2] as u32;
                sum[3] += 1;
            }
        }
    }
    sum
}

fn write_downsampled_row(
    band: BandSlice<'_>,
    keep_mask_val: u8,
    plane: &mut MaskedPlaneAccum<'_>,
    dy: u32,
    ly0: usize,
    ly1: usize,
) {
    let row_px = (dy as usize) * (plane.dst_w as usize);
    for dx in 0..plane.dst_w {
        let sx0 = ((dx as u64 * band.src_w as u64) / plane.dst_w as u64) as usize;
        let sx1 = (((dx + 1) as u64 * band.src_w as u64) / plane.dst_w as u64)
            .max(sx0 as u64 + 1)
            .min(band.src_w as u64) as usize;
        let sum = sum_masked_box(band, keep_mask_val, ly0, ly1, sx0, sx1);
        let p_idx = row_px + dx as usize;
        let Some(nz) = std::num::NonZeroU32::new(sum[3]) else {
            plane.hole[p_idx] = 1;
            if let Some(cnt_buf) = plane.cnt.as_deref_mut() {
                cnt_buf[p_idx] = 0;
            }
            continue;
        };
        let d = nz.get();
        let r = (sum[0] / d) as u8;
        let g = (sum[1] / d) as u8;
        let b = (sum[2] / d) as u8;
        // Avoid seeding ImFg from a lone bright-gray anti-aliased stroke edge pixel;
        // leaving it as a hole lets harmonic fill extend the solid ink color cleanly.
        if keep_mask_val == 1 && d == 1 && r.min(g).min(b) > 140 {
            plane.hole[p_idx] = 1;
            if let Some(cnt_buf) = plane.cnt.as_deref_mut() {
                cnt_buf[p_idx] = 0;
            }
            continue;
        }
        let d_off = p_idx * 3;
        plane.rgb8[d_off] = r;
        plane.rgb8[d_off + 1] = g;
        plane.rgb8[d_off + 2] = b;
        plane.hole[p_idx] = 0;
        if let Some(cnt_buf) = plane.cnt.as_deref_mut() {
            cnt_buf[p_idx] = sum[3].min(u32::from(u16::MAX)) as u16;
        }
    }
}

pub(super) fn downsample_band_masked_into_plane(
    band: BandSlice<'_>,
    keep_mask_val: u8,
    mut plane: MaskedPlaneAccum<'_>,
) {
    let y_end = band.y_start + band.band_h;

    for dy in 0..plane.dst_h {
        let sy0 = ((dy as u64 * band.total_h as u64) / plane.dst_h as u64) as u32;
        let sy1 = (((dy + 1) as u64 * band.total_h as u64) / plane.dst_h as u64)
            .max(sy0 as u64 + 1)
            .min(band.total_h as u64) as u32;
        if sy1 <= band.y_start {
            continue;
        }
        if sy0 >= y_end {
            break;
        }
        let oy0 = sy0.max(band.y_start);
        let oy1 = sy1.min(y_end);
        let ly0 = (oy0 - band.y_start) as usize;
        let ly1 = (oy1 - band.y_start) as usize;

        if sy0 >= band.y_start && sy1 <= y_end {
            write_downsampled_row(band, keep_mask_val, &mut plane, dy, ly0, ly1);
            continue;
        }

        if plane.carry.as_ref().is_some_and(|(cdy, _)| *cdy != dy) {
            flush_masked_downsample_carry(
                plane.carry,
                plane.rgb8,
                plane.hole,
                plane.cnt.as_deref_mut(),
                plane.dst_w,
            );
        }
        let (_, acc) = plane
            .carry
            .get_or_insert_with(|| (dy, vec![[0u32; 4]; plane.dst_w as usize]));
        for dx in 0..plane.dst_w {
            let sx0 = ((dx as u64 * band.src_w as u64) / plane.dst_w as u64) as usize;
            let sx1 = (((dx + 1) as u64 * band.src_w as u64) / plane.dst_w as u64)
                .max(sx0 as u64 + 1)
                .min(band.src_w as u64) as usize;
            let s = sum_masked_box(band, keep_mask_val, ly0, ly1, sx0, sx1);
            let slot = &mut acc[dx as usize];
            slot[0] += s[0];
            slot[1] += s[1];
            slot[2] += s[2];
            slot[3] += s[3];
        }
        if oy1 >= sy1 {
            flush_masked_downsample_carry(
                plane.carry,
                plane.rgb8,
                plane.hole,
                plane.cnt.as_deref_mut(),
                plane.dst_w,
            );
        }
    }
}

pub(super) fn encode_jpeg_rgb(
    rgb: &[u8],
    w: u32,
    h: u32,
    quality: u8,
    subsampling: ChromaSubsampling,
) -> Result<Vec<u8>, PdfBuildError> {
    let dims = Dimensions::new(w, h).map_err(|e| PdfBuildError::Jpeg(format!("{e}")))?;
    let image =
        ImageRef::<Rgb8>::new(rgb, dims).map_err(|e| PdfBuildError::Jpeg(format!("{e}")))?;
    let mut out = Vec::new();
    JpegEncoder::new()
        .with_quality(quality)
        .with_subsampling(subsampling)
        .encode_image(image, &mut out)
        .map_err(|e| PdfBuildError::Jpeg(format!("{e}")))?;
    Ok(out)
}
