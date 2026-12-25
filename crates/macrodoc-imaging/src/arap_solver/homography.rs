// SPDX-License-Identifier: MPL-2.0

//! Closed-form 8-DoF planar projective homography (`H`), Hartley-normalized DLT grid fitting,
//! and calibrated physical page aspect recovery.

/// 8-DoF planar projective homography mapping normalized document coords `(u, v) in [0, 1]^2`
/// into camera ROI pixel coordinates `(x, y)`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ProjectiveHomography {
    pub row_major: [f64; 9],
}

impl ProjectiveHomography {
    #[inline]
    pub fn eval(&self, u: f64, v: f64) -> [f64; 2] {
        let h = &self.row_major;
        let xw = h[0] * u + h[1] * v + h[2];
        let yw = h[3] * u + h[4] * v + h[5];
        let mut w = h[6] * u + h[7] * v + h[8];
        if !w.is_finite() || w.abs() < 1e-6 {
            w = if w < 0.0 { -1e-6 } else { 1e-6 };
        }
        [xw / w, yw / w]
    }

    #[inline]
    pub fn eval_w(&self, u: f64, v: f64) -> f64 {
        let h = &self.row_major;
        h[6] * u + h[7] * v + h[8]
    }
}

/// Computes signed area * 2 (2D cross product) of `(p0, p1, p2)`.
#[inline]
pub fn orient2d(p0: [f32; 2], p1: [f32; 2], p2: [f32; 2]) -> f32 {
    (p1[0] - p0[0]) * (p2[1] - p0[1]) - (p1[1] - p0[1]) * (p2[0] - p0[0])
}

#[inline]
fn orient2d_f64(p0: [f64; 2], p1: [f64; 2], p2: [f64; 2]) -> f64 {
    (p1[0] - p0[0]) * (p2[1] - p0[1]) - (p1[1] - p0[1]) * (p2[0] - p0[0])
}

/// Solves an `8x8` dense linear system `A x = b` via Gaussian elimination with partial pivoting.
fn solve_linear_8x8(mut a: [[f64; 8]; 8], mut b: [f64; 8]) -> Option<[f64; 8]> {
    for col in 0..8 {
        let mut pivot = col;
        let mut best = a[col][col].abs();
        for (r, row) in a.iter().enumerate().skip(col + 1) {
            let v = row[col].abs();
            if v > best {
                best = v;
                pivot = r;
            }
        }
        if !best.is_finite() || best < 1e-12 {
            return None;
        }
        if pivot != col {
            a.swap(col, pivot);
            b.swap(col, pivot);
        }
        let inv = 1.0 / a[col][col];
        for v in &mut a[col][col..8] {
            *v *= inv;
        }
        b[col] *= inv;
        let pivot_row = a[col];
        let pivot_b = b[col];
        for r in 0..8 {
            if r == col {
                continue;
            }
            let factor = a[r][col];
            if factor != 0.0 {
                for j in col..8 {
                    a[r][j] -= factor * pivot_row[j];
                }
                b[r] -= factor * pivot_b;
            }
        }
    }
    if b.iter().all(|v| v.is_finite()) {
        Some(b)
    } else {
        None
    }
}

/// Solves the exact 8-DoF projective homography mapping `[0,1]^2` corners `(TL, TR, BR, BL)`
/// to camera pixel corners `(tl, tr, br, bl)`.
pub fn solve_4corner_homography(
    tl: [f32; 2],
    tr: [f32; 2],
    br: [f32; 2],
    bl: [f32; 2],
) -> Option<ProjectiveHomography> {
    let corners = [tl, tr, br, bl];
    if corners
        .iter()
        .any(|c| !c[0].is_finite() || !c[1].is_finite())
    {
        return None;
    }
    if orient2d(tl, tr, br) <= 1e-4 || orient2d(tl, br, bl) <= 1e-4 {
        return None;
    }
    let uv_pts = [[0.0f64, 0.0], [1.0, 0.0], [1.0, 1.0], [0.0, 1.0]];
    let mut a = [[0.0f64; 8]; 8];
    let mut b = [0.0f64; 8];
    for i in 0..4 {
        let u = uv_pts[i][0];
        let v = uv_pts[i][1];
        let x = corners[i][0] as f64;
        let y = corners[i][1] as f64;
        let r0 = i * 2;
        let r1 = i * 2 + 1;
        a[r0] = [u, v, 1.0, 0.0, 0.0, 0.0, -x * u, -x * v];
        b[r0] = x;
        a[r1] = [0.0, 0.0, 0.0, u, v, 1.0, -y * u, -y * v];
        b[r1] = y;
    }
    let h = solve_linear_8x8(a, b)?;
    let hom = ProjectiveHomography {
        row_major: [h[0], h[1], h[2], h[3], h[4], h[5], h[6], h[7], 1.0],
    };
    if !is_valid_positive_homography(&hom) {
        return None;
    }
    Some(hom)
}

fn is_valid_positive_homography(h: &ProjectiveHomography) -> bool {
    if !h.row_major.iter().all(|v| v.is_finite()) {
        return false;
    }
    let corners = [(0.0, 0.0), (1.0, 0.0), (1.0, 1.0), (0.0, 1.0), (0.5, 0.5)];
    for &(u, v) in &corners {
        if h.eval_w(u, v) <= 1e-4 {
            return false;
        }
    }
    let p00 = h.eval(0.0, 0.0);
    let p10 = h.eval(1.0, 0.0);
    let p11 = h.eval(1.0, 1.0);
    let p01 = h.eval(0.0, 1.0);
    orient2d_f64(p00, p10, p11) > 1e-3 && orient2d_f64(p00, p11, p01) > 1e-3
}

/// Fits a Hartley-normalized 8-DoF projective homography `H` (`[0, 1]^2 -> uv`) from an arbitrary
/// `rows x cols` grid (`UVDoc` residual adapter). Falls back to convex 4-corner `H` when degenerate.
pub fn fit_dlt_homography_from_grid(
    uv: &[[f32; 2]],
    rows: usize,
    cols: usize,
) -> Option<ProjectiveHomography> {
    if rows < 2 || cols < 2 || uv.len() != rows * cols {
        return None;
    }
    let mut sum_x = 0.0f64;
    let mut sum_y = 0.0f64;
    let mut count = 0usize;
    for &[x, y] in uv {
        if x.is_finite() && y.is_finite() {
            sum_x += x as f64;
            sum_y += y as f64;
            count += 1;
        }
    }
    if count < 4 {
        return None;
    }
    let mx = sum_x / (count as f64);
    let my = sum_y / (count as f64);
    let mut rms2 = 0.0f64;
    for &[x, y] in uv {
        if x.is_finite() && y.is_finite() {
            let dx = x as f64 - mx;
            let dy = y as f64 - my;
            rms2 += dx * dx + dy * dy;
        }
    }
    let rms = (rms2 / (count as f64)).sqrt().max(1.0);
    let s_xy = std::f64::consts::SQRT_2 / rms;

    // Normalize both UV (centroid 0.5, scale sqrt(2)/sqrt(var)) and XY around centroids.
    let s_uv = 2.0f64;
    let mut ata = [[0.0f64; 8]; 8];
    let mut atb = [0.0f64; 8];
    for r in 0..rows {
        let v = (r as f64) / ((rows - 1) as f64);
        let vn = (v - 0.5) * s_uv;
        for c in 0..cols {
            let p = uv[r * cols + c];
            if !p[0].is_finite() || !p[1].is_finite() {
                continue;
            }
            let u = (c as f64) / ((cols - 1) as f64);
            let un = (u - 0.5) * s_uv;
            let xn = (p[0] as f64 - mx) * s_xy;
            let yn = (p[1] as f64 - my) * s_xy;
            let r0 = [un, vn, 1.0, 0.0, 0.0, 0.0, -xn * un, -xn * vn];
            let r1 = [0.0, 0.0, 0.0, un, vn, 1.0, -yn * un, -yn * vn];
            for i in 0..8 {
                atb[i] += r0[i] * xn + r1[i] * yn;
                for j in 0..8 {
                    ata[i][j] += r0[i] * r0[j] + r1[i] * r1[j];
                }
            }
        }
    }

    if let Some(hn) = solve_linear_8x8(ata, atb) {
        // Unnormalize: H = T_xy^{-1} * H_n * T_uv
        // T_uv = [[s_uv, 0, -0.5*s_uv], [0, s_uv, -0.5*s_uv], [0, 0, 1]]
        // T_xy^{-1} = [[1/s_xy, 0, mx], [0, 1/s_xy, my], [0, 0, 1]]
        let inv_s = 1.0 / s_xy;
        let hn_m = [
            [hn[0], hn[1], hn[2]],
            [hn[3], hn[4], hn[5]],
            [hn[6], hn[7], 1.0],
        ];
        let t_uv = [
            [s_uv, 0.0, -0.5 * s_uv],
            [0.0, s_uv, -0.5 * s_uv],
            [0.0, 0.0, 1.0],
        ];
        let t_xy_inv = [[inv_s, 0.0, mx], [0.0, inv_s, my], [0.0, 0.0, 1.0]];
        let mut tmp = [[0.0f64; 3]; 3];
        for i in 0..3 {
            for j in 0..3 {
                tmp[i][j] =
                    hn_m[i][0] * t_uv[0][j] + hn_m[i][1] * t_uv[1][j] + hn_m[i][2] * t_uv[2][j];
            }
        }
        let mut out = [[0.0f64; 3]; 3];
        for i in 0..3 {
            for j in 0..3 {
                out[i][j] = t_xy_inv[i][0] * tmp[0][j]
                    + t_xy_inv[i][1] * tmp[1][j]
                    + t_xy_inv[i][2] * tmp[2][j];
            }
        }
        let denom = out[2][2];
        if denom.is_finite() && denom.abs() > 1e-12 {
            let inv_d = 1.0 / denom;
            let cand = ProjectiveHomography {
                row_major: [
                    out[0][0] * inv_d,
                    out[0][1] * inv_d,
                    out[0][2] * inv_d,
                    out[1][0] * inv_d,
                    out[1][1] * inv_d,
                    out[1][2] * inv_d,
                    out[2][0] * inv_d,
                    out[2][1] * inv_d,
                    1.0,
                ],
            };
            if is_valid_positive_homography(&cand) {
                return Some(cand);
            }
        }
    }

    let tl = uv[0];
    let tr = uv[cols - 1];
    let bl = uv[(rows - 1) * cols];
    let br = uv[rows * cols - 1];
    solve_4corner_homography(tl, tr, br, bl)
}

/// Evaluates `H` across all `rows x cols` grid vertices.
pub fn sample_homography_grid(rows: usize, cols: usize, h: &ProjectiveHomography) -> Vec<[f32; 2]> {
    let mut out = Vec::with_capacity(rows * cols);
    for r in 0..rows {
        let v = (r as f64) / ((rows - 1) as f64);
        for c in 0..cols {
            let u = (c as f64) / ((cols - 1) as f64);
            let p = h.eval(u, v);
            out.push([p[0] as f32, p[1] as f32]);
        }
    }
    out
}

/// Builds a safe, finite, positive-orientation projective homography `H` from `cam_uv_init`.
pub(super) fn build_safe_projective_reference(
    rows: usize,
    cols: usize,
    uv: &[[f32; 2]],
) -> ProjectiveHomography {
    let tl = uv[0];
    let tr = uv[cols - 1];
    let bl = uv[(rows - 1) * cols];
    let br = uv[rows * cols - 1];
    let corners_finite_convex = tl[0].is_finite()
        && tl[1].is_finite()
        && tr[0].is_finite()
        && tr[1].is_finite()
        && bl[0].is_finite()
        && bl[1].is_finite()
        && br[0].is_finite()
        && br[1].is_finite()
        && orient2d(tl, tr, br) > 1e-4
        && orient2d(tl, br, bl) > 1e-4;

    if corners_finite_convex {
        if let Some(h_dlt) = fit_dlt_homography_from_grid(uv, rows, cols) {
            return h_dlt;
        }
        if let Some(h_4pt) = solve_4corner_homography(tl, tr, br, bl) {
            return h_4pt;
        }
    }

    // Fallback bounding rectangle homography guaranteed positive and finite.
    let mut min_x = f32::INFINITY;
    let mut min_y = f32::INFINITY;
    let mut max_x = f32::NEG_INFINITY;
    let mut max_y = f32::NEG_INFINITY;
    let mut has_finite = false;
    for &[x, y] in uv {
        if x.is_finite() && y.is_finite() {
            has_finite = true;
            min_x = min_x.min(x);
            min_y = min_y.min(y);
            max_x = max_x.max(x);
            max_y = max_y.max(y);
        }
    }
    if !has_finite {
        min_x = 0.0;
        min_y = 0.0;
        max_x = (cols as f32) * 8.0;
        max_y = (rows as f32) * 8.0;
    }
    let w = (max_x - min_x).max((cols as f32) * 8.0);
    let h = (max_y - min_y).max((rows as f32) * 8.0);
    solve_4corner_homography(
        [min_x, min_y],
        [min_x + w, min_y],
        [min_x + w, min_y + h],
        [min_x, min_y + h],
    )
    .unwrap_or(ProjectiveHomography {
        row_major: [
            w as f64,
            0.0,
            min_x as f64,
            0.0,
            h as f64,
            min_y as f64,
            0.0,
            0.0,
            1.0,
        ],
    })
}

#[inline]
fn dot3(a: [f64; 3], b: [f64; 3]) -> f64 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}

#[inline]
fn cross3(a: [f64; 3], b: [f64; 3]) -> [f64; 3] {
    [
        a[1] * b[2] - a[2] * b[1],
        a[2] * b[0] - a[0] * b[2],
        a[0] * b[1] - a[1] * b[0],
    ]
}

#[inline]
fn norm3(a: [f64; 3]) -> f64 {
    dot3(a, a).sqrt()
}

/// Estimates true physical document aspect (`width / height`) and lossless output dimensions `(doc_w, doc_h)`
/// from 4 corners `[tl, tr, bl, br]` + `focal_length_px` (with 3D edge fallback), snapping to ISO 216 or
/// ANSI Letter **only** within ±1.5% when all 4 corners lie strictly inside the frame.
pub fn estimate_page_aspect_and_dims(
    corners_tl_tr_bl_br: [[f32; 2]; 4],
    src_w: u32,
    src_h: u32,
    focal_length_px: f32,
    world_3d_corners: Option<[[f32; 3]; 4]>,
) -> (f32, [u32; 2]) {
    let [tl, tr, bl, br] = corners_tl_tr_bl_br;
    let top_px = (tr[0] - tl[0]).hypot(tr[1] - tl[1]).max(1.0) as f64;
    let bot_px = (br[0] - bl[0]).hypot(br[1] - bl[1]).max(1.0) as f64;
    let left_px = (bl[0] - tl[0]).hypot(bl[1] - tl[1]).max(1.0) as f64;
    let right_px = (br[0] - tr[0]).hypot(br[1] - tr[1]).max(1.0) as f64;
    let mut aspect = ((top_px.max(bot_px)) / (left_px.max(right_px))).clamp(0.15, 6.5);

    // Closed-form projective rectangle aspect recovery using calibrated focal length.
    let mut resolved_3d = false;
    if focal_length_px.is_finite() && focal_length_px >= 100.0 && src_w >= 8 && src_h >= 8 {
        let f = focal_length_px as f64;
        let cx = (src_w.saturating_sub(1) as f64) * 0.5;
        let cy = (src_h.saturating_sub(1) as f64) * 0.5;
        if let Some(a3d) = estimate_aspect_from_camera_rays(corners_tl_tr_bl_br, cx, cy, f) {
            aspect = a3d;
            resolved_3d = true;
        }
    }

    if !resolved_3d && let Some([w_tl, w_tr, w_bl, w_br]) = world_3d_corners {
        let d3 = |a: [f32; 3], b: [f32; 3]| {
            (((a[0] - b[0]) as f64).powi(2)
                + ((a[1] - b[1]) as f64).powi(2)
                + ((a[2] - b[2]) as f64).powi(2))
            .sqrt()
        };
        let w3 = 0.5 * (d3(w_tl, w_tr) + d3(w_bl, w_br));
        let h3 = 0.5 * (d3(w_tl, w_bl) + d3(w_tr, w_br));
        if w3 > 1e-4 && h3 > 1e-4 {
            aspect = (w3 / h3).clamp(0.15, 6.5);
        }
    }

    // Snap to ISO 216 or ANSI Letter ONLY within +/-1.5% when all 4 corners lie strictly interior.
    let margin = ((src_w.min(src_h) as f32) * 0.005).clamp(1.5, 8.0);
    let all_corners_interior = src_w >= 32
        && src_h >= 32
        && corners_tl_tr_bl_br.iter().all(|&[x, y]| {
            x.is_finite()
                && y.is_finite()
                && x >= margin
                && x <= (src_w as f32 - 1.0 - margin)
                && y >= margin
                && y <= (src_h as f32 - 1.0 - margin)
        });
    if all_corners_interior {
        let iso_p = 1.0f64 / std::f64::consts::SQRT_2;
        let iso_l = std::f64::consts::SQRT_2;
        let letter_p = 8.5f64 / 11.0;
        let letter_l = 11.0f64 / 8.5;
        let standards = [iso_p, iso_l, letter_p, letter_l];
        let mut best_std = None;
        let mut best_rel = f64::INFINITY;
        for &s in &standards {
            let rel = (aspect - s).abs() / s;
            if rel <= 0.015 && rel < best_rel {
                best_rel = rel;
                best_std = Some(s);
            }
        }
        if let Some(s) = best_std {
            aspect = s;
        }
    }

    // Set output pixel density so neither axis upsamples past resolved source pixels
    // and clamping to the source size never distorts physical `aspect`. A page turned 90 degrees in
    // the frame has its width along the sensor's height, so its limits swap.
    let turned = (tr[1] - tl[1]).abs() > (tr[0] - tl[0]).abs();
    let (max_w, max_h) = if turned {
        (src_h.max(32), src_w.max(32))
    } else {
        (src_w.max(32), src_h.max(32))
    };
    let w_px = top_px.max(bot_px).max(32.0);
    let h_px = left_px.max(right_px).max(32.0);
    let scale = (w_px / aspect)
        .min(h_px)
        .min(max_w as f64 / aspect)
        .min(max_h as f64)
        .max(32.0);
    let mut doc_w = ((scale * aspect).round() as u32).clamp(32, max_w);
    let mut doc_h = (scale.round() as u32).clamp(32, max_h);
    doc_w &= !1;
    doc_h &= !1;
    (aspect as f32, [doc_w.max(32), doc_h.max(32)])
}

fn estimate_aspect_from_camera_rays(
    [tl, tr, bl, br]: [[f32; 2]; 4],
    cx: f64,
    cy: f64,
    f: f64,
) -> Option<f64> {
    let ray = |p: [f32; 2]| [(p[0] as f64 - cx) / f, (p[1] as f64 - cy) / f, 1.0];
    let q1 = ray(tl);
    let q2 = ray(tr);
    let q3 = ray(bl);
    let q4 = ray(br);
    let n34 = cross3(q3, q4);
    let n24 = cross3(q2, q4);
    let d2 = dot3(q2, n34);
    let d3 = dot3(q3, n24);
    if d2.abs() <= 1e-8 || d3.abs() <= 1e-8 {
        return None;
    }
    let s2 = dot3(q1, n34) / d2;
    let s3 = dot3(q1, n24) / d3;
    if !(s2.is_finite() && s3.is_finite() && s2 > 0.05 && s3 > 0.05 && s2 < 20.0 && s3 < 20.0) {
        return None;
    }
    let w_vec = [s2 * q2[0] - q1[0], s2 * q2[1] - q1[1], s2 * q2[2] - q1[2]];
    let h_vec = [s3 * q3[0] - q1[0], s3 * q3[1] - q1[1], s3 * q3[2] - q1[2]];
    let w_len = norm3(w_vec);
    let h_len = norm3(h_vec);
    if w_len <= 1e-6 || h_len <= 1e-6 {
        return None;
    }
    let cos_ortho = (dot3(w_vec, h_vec) / (w_len * h_len)).abs();
    (cos_ortho < 0.35).then(|| (w_len / h_len).clamp(0.15, 6.5))
}
