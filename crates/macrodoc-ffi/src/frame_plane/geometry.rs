// SPDX-License-Identifier: MPL-2.0

//! Neural `DocSeg`/`UVDoc` corner & mesh math, total-least-squares quad refinement,
//! camera-to-document ROI projection, and aspect-matched dewarped thumbnail rendering.

use macrodoc_engine::page_pipeline::grid_in_proxy_space;
use macrodoc_imaging::arap_solver::{
    ArapInputMesh, check_boundary_injectivity, sample_homography_grid, solve_4corner_homography,
};
use macrodoc_imaging::tile_pipeline::{RawImageView, TilePassAux, process_document_tile};
use macrodoc_imaging::{
    BackwardDisplacementGrid, CaptureProfile, EnhancementParams, IlluminationGrid, TileRect,
};
use macrodoc_ml::{DocSegOutput, UVDOC_GRID_HW, UvDocOutput};

use super::THUMB_MAX_DIM;

pub(super) fn rotate_rgb8_90_cw(rgb: &[u8], w: u32, h: u32) -> (Vec<u8>, u32, u32) {
    let wu = w as usize;
    let hu = h as usize;
    let total = wu * hu;
    if wu == 0 || hu == 0 || rgb.len() < total * 3 {
        return (vec![0u8; total * 3], h, w);
    }
    let out_w = hu;
    let out_h = wu;
    let mut out = vec![0u8; total * 3];
    // Matches np.rot90(sensor, k=-1): portrait[y_p, x_p] = sensor[h - 1 - x_p, y_p].
    for y_p in 0..out_h {
        let row_off = y_p * out_w;
        for x_p in 0..out_w {
            let src_y = hu - 1 - x_p;
            let src_idx = (src_y * wu + y_p) * 3;
            let dst_idx = (row_off + x_p) * 3;
            out[dst_idx..dst_idx + 3].copy_from_slice(&rgb[src_idx..src_idx + 3]);
        }
    }
    (out, h, w)
}

fn fit_tls_line_2d(pts: &[(f32, f32, f32)]) -> Option<[f32; 3]> {
    if pts.len() < 3 {
        return None;
    }
    let mut w_sum = 0.0f64;
    let mut mx = 0.0f64;
    let mut my = 0.0f64;
    for &(x, y, w) in pts {
        if !x.is_finite() || !y.is_finite() || !w.is_finite() || w <= 0.0 {
            continue;
        }
        let wd = w as f64;
        w_sum += wd;
        mx += wd * x as f64;
        my += wd * y as f64;
    }
    if w_sum <= 1e-9 {
        return None;
    }
    mx /= w_sum;
    my /= w_sum;

    let mut cxx = 0.0f64;
    let mut cxy = 0.0f64;
    let mut cyy = 0.0f64;
    for &(x, y, w) in pts {
        if !x.is_finite() || !y.is_finite() || !w.is_finite() || w <= 0.0 {
            continue;
        }
        let wd = w as f64;
        let dx = x as f64 - mx;
        let dy = y as f64 - my;
        cxx += wd * dx * dx;
        cxy += wd * dx * dy;
        cyy += wd * dy * dy;
    }
    let trace = cxx + cyy;
    if trace <= 1e-12 {
        return None;
    }
    let diff = cxx - cyy;
    let disc = (diff * diff + 4.0 * cxy * cxy).sqrt();
    let lambda_min = 0.5 * (trace - disc);
    // Normal vector (nx, ny) corresponds to smallest-variance eigenvector of covariance matrix.
    let (nx, ny) = if cxy.abs() > 1e-12 {
        if (cxx - lambda_min).abs() >= (cyy - lambda_min).abs() {
            (-cxy, cxx - lambda_min)
        } else {
            (cyy - lambda_min, -cxy)
        }
    } else if cxx <= cyy {
        (1.0, 0.0)
    } else {
        (0.0, 1.0)
    };
    let n_len = (nx * nx + ny * ny).sqrt();
    if n_len <= 1e-12 {
        return None;
    }
    let nx = nx / n_len;
    let ny = ny / n_len;
    let d = -(nx * mx + ny * my);
    Some([nx as f32, ny as f32, d as f32])
}

fn intersect_lines_2d(l1: [f32; 3], l2: [f32; 3]) -> Option<[f32; 2]> {
    let det = l1[0] as f64 * l2[1] as f64 - l1[1] as f64 * l2[0] as f64;
    if det.abs() <= 1e-5 {
        return None;
    }
    let x = (l1[1] as f64 * l2[2] as f64 - l2[1] as f64 * l1[2] as f64) / det;
    let y = (l2[0] as f64 * l1[2] as f64 - l1[0] as f64 * l2[2] as f64) / det;
    if x.is_finite() && y.is_finite() {
        Some([x as f32, y as f32])
    } else {
        None
    }
}

fn largest_foreground_component(raw_mask: &[bool], oh: usize, ow: usize) -> Vec<usize> {
    let plane = oh * ow;
    let mut visited = vec![false; plane];
    let mut best_comp: Vec<usize> = Vec::new();
    let mut queue: Vec<usize> = Vec::new();
    for start in 0..plane {
        if !raw_mask[start] || visited[start] {
            continue;
        }
        queue.clear();
        queue.push(start);
        visited[start] = true;
        let mut comp: Vec<usize> = Vec::new();
        let mut head = 0usize;
        while head < queue.len() {
            let cur = queue[head];
            head += 1;
            comp.push(cur);
            let cy_p = cur / ow;
            let cx_p = cur % ow;
            let nbs = [
                (cy_p > 0).then(|| cur - ow),
                (cy_p + 1 < oh).then(|| cur + ow),
                (cx_p > 0).then(|| cur - 1),
                (cx_p + 1 < ow).then(|| cur + 1),
            ];
            for nb in nbs.into_iter().flatten() {
                if raw_mask[nb] && !visited[nb] {
                    visited[nb] = true;
                    queue.push(nb);
                }
            }
        }
        if comp.len() > best_comp.len() {
            best_comp = comp;
        }
    }
    best_comp
}

fn initial_quad_corners(boundary: &[(f32, f32, f32)], cx: f32, cy: f32) -> [[f32; 2]; 4] {
    let mut best_q = [([0.0f32; 2], -1.0f32); 4];
    for &(px, py, _) in boundary {
        let dx = px - cx;
        let dy = py - cy;
        let r2 = dx * dx + dy * dy;
        let q_idx = match (dx >= 0.0, dy >= 0.0) {
            (false, false) => 0,
            (true, false) => 1,
            (false, true) => 2,
            (true, true) => 3,
        };
        if r2 > best_q[q_idx].1 {
            best_q[q_idx] = ([px, py], r2);
        }
    }
    if best_q.iter().all(|q| q.1 >= 0.0) {
        return [best_q[0].0, best_q[1].0, best_q[2].0, best_q[3].0];
    }
    let (mut tl, mut br, mut tr, mut bl) = (boundary[0], boundary[0], boundary[0], boundary[0]);
    for &pt in boundary {
        if pt.0 + pt.1 < tl.0 + tl.1 {
            tl = pt;
        }
        if pt.0 + pt.1 > br.0 + br.1 {
            br = pt;
        }
        if pt.0 - pt.1 > tr.0 - tr.1 {
            tr = pt;
        }
        if pt.0 - pt.1 < bl.0 - bl.1 {
            bl = pt;
        }
    }
    [[tl.0, tl.1], [tr.0, tr.1], [bl.0, bl.1], [br.0, br.1]]
}

fn refine_quad_with_tls(
    boundary: &[(f32, f32, f32)],
    init: [[f32; 2]; 4],
    centroid: (f32, f32),
    dims: (usize, usize),
) -> Option<[[f32; 2]; 4]> {
    let (cx, cy) = centroid;
    let (oh, ow) = dims;
    let segs = [
        (init[0], init[1]),
        (init[1], init[3]),
        (init[3], init[2]),
        (init[2], init[0]),
    ];
    let mut side_pts: [Vec<(f32, f32, f32)>; 4] = Default::default();
    for &(px, py, w) in boundary {
        let mut best_side = None;
        let mut best_dist = f32::INFINITY;
        let mut best_t = 0.0f32;
        let mut best_len = 0.0f32;
        for (s_idx, &(a, b)) in segs.iter().enumerate() {
            let (vx, vy) = (b[0] - a[0], b[1] - a[1]);
            let len2 = vx * vx + vy * vy;
            if len2 <= 4.0 {
                continue;
            }
            let t = ((px - a[0]) * vx + (py - a[1]) * vy) / len2;
            let t_c = t.clamp(0.0, 1.0);
            let d = (px - (a[0] + t_c * vx)).hypot(py - (a[1] + t_c * vy));
            if d < best_dist {
                best_dist = d;
                best_side = Some(s_idx);
                best_t = t;
                best_len = len2.sqrt();
            }
        }
        if let Some(s_idx) = best_side
            && (0.10..=0.90).contains(&best_t)
            && best_dist <= (best_len * 0.08).max(6.0)
        {
            side_pts[s_idx].push((px, py, w));
        }
    }

    let mut l_top = fit_tls_line_2d(&side_pts[0])?;
    let mut l_right = fit_tls_line_2d(&side_pts[1])?;
    let mut l_bot = fit_tls_line_2d(&side_pts[2])?;
    let mut l_left = fit_tls_line_2d(&side_pts[3])?;
    let max_rms = [&l_top, &l_right, &l_bot, &l_left]
        .into_iter()
        .zip(side_pts.iter())
        .map(|(ln, pts)| {
            let sum_sq: f32 = pts
                .iter()
                .map(|&(px, py, _)| (ln[0] * px + ln[1] * py + ln[2]).powi(2))
                .sum();
            (sum_sq / pts.len() as f32).sqrt()
        })
        .fold(0.0f32, f32::max);
    if max_rms > 0.50 {
        return None;
    }
    for ln in [&mut l_top, &mut l_right, &mut l_bot, &mut l_left] {
        if ln[0] * cx + ln[1] * cy + ln[2] < 0.0 {
            ln[0] = -ln[0];
            ln[1] = -ln[1];
            ln[2] = -ln[2];
        }
        ln[2] += 0.50;
    }
    let candidates = [
        intersect_lines_2d(l_top, l_left)?,
        intersect_lines_2d(l_top, l_right)?,
        intersect_lines_2d(l_bot, l_left)?,
        intersect_lines_2d(l_bot, l_right)?,
    ];
    let in_bounds = candidates.iter().all(|c| {
        c[0] >= -(ow as f32) * 0.1
            && c[0] <= (ow as f32) * 1.1
            && c[1] >= -(oh as f32) * 0.1
            && c[1] <= (oh as f32) * 1.1
    });
    let [tl, tr, bl, br] = candidates;
    let area2 = ((tr[0] - tl[0]) * (br[1] - tl[1]) - (tr[1] - tl[1]) * (br[0] - tl[0]))
        + ((br[0] - tl[0]) * (bl[1] - tl[1]) - (br[1] - tl[1]) * (bl[0] - tl[0]));
    let max_shift_px = candidates
        .iter()
        .zip(init.iter())
        .map(|(c, o)| {
            ((c[0] - o[0]) * (320.0 / ow as f32)).hypot((c[1] - o[1]) * (240.0 / oh as f32))
        })
        .fold(0.0f32, f32::max);
    (in_bounds && area2 > 0.05 * (ow * oh) as f32 && max_shift_px <= 4.5).then_some(candidates)
}

fn extract_projective_quad_uv(
    p_doc: &[f32],
    d_edge: &[f32],
    oh: usize,
    ow: usize,
) -> Option<(f32, [[f32; 2]; 4])> {
    let plane = oh * ow;
    if p_doc.len() < plane || oh < 8 || ow < 8 {
        return None;
    }
    let has_edge_sdf = d_edge.len() >= plane
        && d_edge[..plane]
            .iter()
            .any(|v| v.is_finite() && v.abs() > 1e-4);
    let raw_mask: Vec<bool> = p_doc[..plane]
        .iter()
        .map(|&p| p.is_finite() && p >= 0.5)
        .collect();
    let best_comp = largest_foreground_component(&raw_mask, oh, ow);

    let mut mask = vec![false; plane];
    let mut fg_count = 0usize;
    let (mut sum_x, mut sum_y) = (0.0f32, 0.0f32);
    let (mut min_x, mut max_x, mut min_y, mut max_y) = (ow, 0usize, oh, 0usize);
    for idx in best_comp {
        mask[idx] = true;
        fg_count += 1;
        let y = idx / ow;
        let x = idx % ow;
        sum_x += x as f32 + 0.5;
        sum_y += y as f32 + 0.5;
        min_x = min_x.min(x);
        max_x = max_x.max(x);
        min_y = min_y.min(y);
        max_y = max_y.max(y);
    }
    let fg_frac = fg_count as f32 / plane as f32;
    if fg_frac < 0.05 || max_x <= min_x + 4 || max_y <= min_y + 4 {
        return None;
    }
    let (cx, cy) = (sum_x / fg_count as f32, sum_y / fg_count as f32);

    let mut boundary: Vec<(f32, f32, f32)> = Vec::new();
    for y in 0..oh {
        for x in 0..ow {
            let idx = y * ow + x;
            if !mask[idx] {
                continue;
            }
            let is_border = x == 0
                || x + 1 == ow
                || y == 0
                || y + 1 == oh
                || !mask[idx - 1]
                || !mask[idx + 1]
                || !mask[idx - ow]
                || !mask[idx + ow];
            if is_border {
                let w = if has_edge_sdf && d_edge[idx].is_finite() {
                    1.0 / (1.0 + 40.0 * d_edge[idx].abs())
                } else {
                    1.0
                };
                boundary.push((x as f32 + 0.5, y as f32 + 0.5, w));
            }
        }
    }
    if boundary.len() < 12 {
        return None;
    }

    let mut init = initial_quad_corners(&boundary, cx, cy);
    if let Some(refined) = refine_quad_with_tls(&boundary, init, (cx, cy), (oh, ow)) {
        init = refined;
    } else {
        for c in &mut init {
            let (dx, dy) = (c[0] - cx, c[1] - cy);
            let rn = dx.hypot(dy);
            if rn > 1e-6 {
                c[0] += 0.60 * dx / rn;
                c[1] += 0.60 * dy / rn;
            }
        }
    }

    let mut out_uv = [[0.0f32; 2]; 4];
    for (idx, c) in init.iter().enumerate() {
        out_uv[idx] = [
            (c[0] / ow as f32).clamp(0.0, 1.0),
            (c[1] / oh as f32).clamp(0.0, 1.0),
        ];
    }
    let min_u = out_uv.iter().map(|p| p[0]).fold(1.0f32, f32::min);
    let max_u = out_uv.iter().map(|p| p[0]).fold(0.0f32, f32::max);
    let min_v = out_uv.iter().map(|p| p[1]).fold(1.0f32, f32::min);
    let max_v = out_uv.iter().map(|p| p[1]).fold(0.0f32, f32::max);
    if max_u - min_u < 0.20 || max_v - min_v < 0.20 {
        return None;
    }
    Some(((fg_frac * 1.4).clamp(0.0, 1.0), out_uv))
}

pub(super) fn apply_docseg_to_telemetry(
    ds: &DocSegOutput,
    doc_confidence: &mut f32,
    thumb_touches_ink_moat: &mut bool,
    margin_thumb_warning: &mut bool,
    quad_uv: &mut [[f32; 2]; 4],
) {
    let (oh, ow) = (120usize, 160usize);
    let plane = oh * ow;
    if ds.p_doc.len() < plane || ds.p_finger.len() < plane {
        return;
    }

    if let Some((conf, extracted_quad)) = extract_projective_quad_uv(&ds.p_doc, &ds.d_edge, oh, ow)
    {
        *quad_uv = extracted_quad;
        *doc_confidence = (*doc_confidence).max(conf);
    }

    let mut margin_hits = 0usize;
    let mut margin_total = 0usize;
    let mut interior_overlap_hits = 0usize;
    for y in 0..oh {
        for x in 0..ow {
            let pf = ds.p_finger[y * ow + x];
            let finger_on = pf.is_finite() && pf >= 0.5;
            if x < 8 || x >= ow - 8 || y < 6 || y >= oh - 6 {
                margin_total += 1;
                if finger_on {
                    margin_hits += 1;
                }
            } else if finger_on {
                let pd = ds.p_doc[y * ow + x];
                if pd.is_finite() && pd >= 0.5 {
                    interior_overlap_hits += 1;
                }
            }
        }
    }
    // DocSeg neural `p_finger` is authoritative when installed, clearing any fallback false positives.
    *margin_thumb_warning = margin_total > 0 && (margin_hits as f32 / margin_total as f32) > 0.05;
    *thumb_touches_ink_moat = interior_overlap_hits >= 12;
}

/// Reorders a `[tl, tr, bl, br]` sensor quad so the page comes out upright. Phone sensors are
/// mounted landscape, so a portrait-held phone sees the page turned 90 degrees counter-clockwise;
/// this is the same 90-degree CW convention as `rotate_rgb8_90_cw` on the `UVDoc` path.
pub(super) fn upright_quad(quad_uv: [[f32; 2]; 4], src_w: u32, src_h: u32) -> [[f32; 2]; 4] {
    let [tl, tr, bl, br] = quad_uv;
    if src_w > src_h {
        [bl, tl, br, tr]
    } else {
        quad_uv
    }
}

pub(super) fn uvdoc_output_to_arap_mesh(
    uv: &UvDocOutput,
    src_w: u32,
    src_h: u32,
    rotated_cw: bool,
) -> Option<ArapInputMesh> {
    let (rows, cols) = UVDOC_GRID_HW;
    let plane = rows * cols;
    if uv.w_3d.len() != 3 * plane || uv.g0_uv.len() != 2 * plane || uv.c_crease.len() != 2 * plane {
        return None;
    }
    if !uv.w_3d.iter().all(|v| v.is_finite())
        || !uv.g0_uv.iter().all(|v| v.is_finite())
        || !uv.c_crease.iter().all(|v| v.is_finite())
    {
        return None;
    }

    let sx_max = src_w.saturating_sub(1).max(1) as f32;
    let sy_max = src_h.saturating_sub(1).max(1) as f32;

    let mut world_3d = Vec::with_capacity(plane);
    let mut cam_uv_init = Vec::with_capacity(plane);
    for idx in 0..plane {
        world_3d.push([uv.w_3d[idx], uv.w_3d[plane + idx], uv.w_3d[2 * plane + idx]]);
        let u_norm = ((uv.g0_uv[idx] + 1.0) * 0.5).clamp(0.0, 1.0);
        let v_norm = ((uv.g0_uv[plane + idx] + 1.0) * 0.5).clamp(0.0, 1.0);
        if rotated_cw {
            // Inverse 90-deg CW portrait -> landscape sensor mapping (det J > 0 preserved).
            cam_uv_init.push([v_norm * sx_max, (1.0 - u_norm) * sy_max]);
        } else {
            cam_uv_init.push([u_norm * sx_max, v_norm * sy_max]);
        }
    }

    if !check_boundary_injectivity(rows, cols, &cam_uv_init) {
        return None;
    }

    let mut horiz_crease_prob = Vec::with_capacity((rows - 1) * cols);
    for r in 0..(rows - 1) {
        for c in 0..cols {
            horiz_crease_prob.push(uv.c_crease[r * cols + c].clamp(0.0, 1.0));
        }
    }

    let mut vert_crease_prob = Vec::with_capacity(rows * (cols - 1));
    for r in 0..rows {
        for c in 0..(cols - 1) {
            vert_crease_prob.push(uv.c_crease[plane + r * cols + c].clamp(0.0, 1.0));
        }
    }

    Some(ArapInputMesh {
        rows,
        cols,
        world_3d,
        cam_uv_init,
        vertex_weights: vec![1.0; plane],
        horiz_crease_prob,
        vert_crease_prob,
        textline_rows: vec![],
    })
}

pub(crate) fn build_arap_mesh_from_quad(
    rows: usize,
    cols: usize,
    doc_w: u32,
    doc_h: u32,
    src_w: u32,
    src_h: u32,
    quad_uv: [[f32; 2]; 4],
) -> ArapInputMesh {
    let n = rows * cols;
    let mut world_3d = Vec::with_capacity(n);
    let [tl, tr, bl, br] = quad_uv;
    let sx_max = (src_w - 1) as f32;
    let sy_max = (src_h - 1) as f32;
    let dw_max = (doc_w - 1) as f32;
    let dh_max = (doc_h - 1) as f32;

    for r in 0..rows {
        let v = r as f32 / (rows - 1) as f32;
        for c in 0..cols {
            let u = c as f32 / (cols - 1) as f32;
            world_3d.push([u * dw_max, v * dh_max, 0.0]);
        }
    }

    let tl_px = [tl[0] * sx_max, tl[1] * sy_max];
    let tr_px = [tr[0] * sx_max, tr[1] * sy_max];
    let br_px = [br[0] * sx_max, br[1] * sy_max];
    let bl_px = [bl[0] * sx_max, bl[1] * sy_max];

    let cam_uv_init = if let Some(h) = solve_4corner_homography(tl_px, tr_px, br_px, bl_px) {
        sample_homography_grid(rows, cols, &h)
    } else {
        let mut fallback = Vec::with_capacity(n);
        for r in 0..rows {
            let v = r as f32 / (rows - 1) as f32;
            for c in 0..cols {
                let u = c as f32 / (cols - 1) as f32;
                let top_x = tl_px[0] * (1.0 - u) + tr_px[0] * u;
                let top_y = tl_px[1] * (1.0 - u) + tr_px[1] * u;
                let bot_x = bl_px[0] * (1.0 - u) + br_px[0] * u;
                let bot_y = bl_px[1] * (1.0 - u) + br_px[1] * u;
                fallback.push([top_x * (1.0 - v) + bot_x * v, top_y * (1.0 - v) + bot_y * v]);
            }
        }
        fallback
    };

    ArapInputMesh {
        rows,
        cols,
        world_3d,
        cam_uv_init,
        vertex_weights: vec![1.0; n],
        horiz_crease_prob: vec![0.0; (rows - 1) * cols],
        vert_crease_prob: vec![0.0; rows * (cols - 1)],
        textline_rows: vec![],
    }
}

pub(super) fn render_dewarped_thumbnail_rgba8(
    proxy_rgb8: &[u8],
    proxy_dims: [u32; 2],
    src_dims: [u32; 2],
    grid: &BackwardDisplacementGrid,
    illum: &IlluminationGrid,
    profile: CaptureProfile,
) -> (Vec<u8>, u32, u32) {
    let [proxy_w, proxy_h] = proxy_dims;
    let [src_w, src_h] = src_dims;
    let doc_w = grid.output_doc_width.max(2);
    let doc_h = grid.output_doc_height.max(2);
    let (tw, th) = if doc_w >= doc_h {
        let h = ((doc_h as u64 * THUMB_MAX_DIM as u64) / doc_w as u64).max(32) as u32;
        (THUMB_MAX_DIM, h)
    } else {
        let w = ((doc_w as u64 * THUMB_MAX_DIM as u64) / doc_h as u64).max(32) as u32;
        (w, THUMB_MAX_DIM)
    };

    // Map dense doc grid onto thumbnail dimensions so `process_document_tile` runs real gather + MRC!
    let thumb_grid = BackwardDisplacementGrid {
        output_doc_width: tw,
        output_doc_height: th,
        ..grid_in_proxy_space(grid, proxy_w, proxy_h, src_w, src_h)
    };
    let proxy_view = RawImageView {
        width: proxy_w,
        height: proxy_h,
        channels: 3,
        data: proxy_rgb8,
    };
    let params = EnhancementParams {
        profile,
        ..EnhancementParams::default()
    };
    let out = process_document_tile(
        proxy_view,
        &thumb_grid,
        illum,
        &params,
        TileRect {
            x: 0,
            y: 0,
            width: tw,
            height: th,
            halo_px: 0,
        },
        &TilePassAux::default(),
    );
    let mut rgba = Vec::with_capacity((tw * th * 4) as usize);
    for px in out.strip_rgb8.as_chunks::<3>().0 {
        rgba.extend_from_slice(&[px[0], px[1], px[2], 255]);
    }
    (rgba, tw, th)
}

pub(super) fn map_camera_roi_bbox_to_doc_norm(
    grid: &BackwardDisplacementGrid,
    src_w: u32,
    src_h: u32,
    cam_bbox_norm: [f32; 4],
) -> [f32; 4] {
    let x0 = cam_bbox_norm[0].min(cam_bbox_norm[2]).clamp(0.0, 1.0);
    let y0 = cam_bbox_norm[1].min(cam_bbox_norm[3]).clamp(0.0, 1.0);
    let x1 = cam_bbox_norm[0].max(cam_bbox_norm[2]).clamp(0.0, 1.0);
    let y1 = cam_bbox_norm[1].max(cam_bbox_norm[3]).clamp(0.0, 1.0);
    let cx0 = x0 * src_w.saturating_sub(1) as f32;
    let cy0 = y0 * src_h.saturating_sub(1) as f32;
    let cx1 = x1 * src_w.saturating_sub(1) as f32;
    let cy1 = y1 * src_h.saturating_sub(1) as f32;

    let gw = grid.width as usize;
    let gh = grid.height as usize;
    if gw < 2 || gh < 2 || grid.coords_xy.len() < gw * gh * 2 {
        return [x0, y0, x1, y1];
    }
    let mut min_u = 1.0f32;
    let mut min_v = 1.0f32;
    let mut max_u = 0.0f32;
    let mut max_v = 0.0f32;
    let mut hits = 0usize;
    let inv_w = 1.0 / (gw - 1) as f32;
    let inv_h = 1.0 / (gh - 1) as f32;

    for gy in (0..gh).step_by(2) {
        let v = gy as f32 * inv_h;
        for gx in (0..gw).step_by(2) {
            let off = (gy * gw + gx) * 2;
            let sx = grid.coords_xy[off];
            let sy = grid.coords_xy[off + 1];
            if sx >= cx0 && sx <= cx1 && sy >= cy0 && sy <= cy1 {
                let u = gx as f32 * inv_w;
                min_u = min_u.min(u);
                max_u = max_u.max(u);
                min_v = min_v.min(v);
                max_v = max_v.max(v);
                hits += 1;
            }
        }
    }
    if hits > 0 && max_u > min_u && max_v > min_v {
        [min_u, min_v, max_u, max_v]
    } else {
        [x0, y0, x1, y1]
    }
}
