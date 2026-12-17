// SPDX-License-Identifier: MPL-2.0

//! Neural `DocSeg` corner math and total-least-squares quad refinement.

use macrodoc_ml::DocSegOutput;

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

/// Extracts a projective document quad `(confidence, [TL, TR, BL, BR])` in sensor-ROI UV space
/// from `DocSeg` outputs alone (never OR-ed with a vacuous heuristic fallback, and with zero
/// finger-halo hard-blocking).
pub(super) fn extract_docseg_quad_sensor_uv(ds: &DocSegOutput) -> Option<(f32, [[f32; 2]; 4])> {
    let (oh, ow) = (120usize, 160usize);
    let plane = oh * ow;
    if ds.p_doc.len() < plane {
        return None;
    }
    extract_projective_quad_uv(&ds.p_doc, &ds.d_edge, oh, ow)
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
