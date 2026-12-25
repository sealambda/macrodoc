// SPDX-License-Identifier: MPL-2.0

//! Viewfinder pixel telemetry: focus MTF, glare ratio, paper white-point–normalized
//! finger-moat connected-component detection, and two-page book spine heuristics.

#[inline]
fn rgb_luma(rgb: &[u8]) -> f32 {
    (rgb[0] as f32 * 0.2126 + rgb[1] as f32 * 0.7152 + rgb[2] as f32 * 0.0722) / 255.0
}

#[inline]
fn is_balanced_skin_rgb(r: f32, g: f32, b: f32, wb_r: f32, wb_g: f32, wb_b: f32) -> bool {
    r > 85.0
        && r > g * 1.12
        && g > b * 1.04
        && (90.0..=232.0).contains(&wb_r)
        && (50.0..=190.0).contains(&wb_g)
        && (30.0..=160.0).contains(&wb_b)
        && (wb_r - wb_g) >= 18.0
        && (wb_r - wb_b) >= 35.0
        && (wb_r - wb_b) <= 145.0
        && (wb_g - wb_b) >= 8.0
}

pub(super) struct PreviewTelemetry {
    pub(super) doc_confidence: f32,
    pub(super) focus_mtf_center: f32,
    pub(super) focus_mtf_corner_ratio: f32,
    pub(super) glare_clipped_ratio: f32,
    pub(super) shadow_range_ratio: f32,
    pub(super) two_page_book_detected: bool,
    pub(super) thumb_touches_ink_moat: bool,
    pub(super) margin_thumb_warning: bool,
    pub(super) quad_uv: [[f32; 2]; 4],
}

fn estimate_luma_percentiles_and_wb(
    rgb8: &[u8],
    luma: &[f32],
    hist: &[u32; 256],
    total: usize,
) -> (f32, f32, (f32, f32, f32)) {
    let p05_target = (total as f32 * 0.05) as u32;
    let p85_target = (total as f32 * 0.85) as u32;
    let p95_target = (total as f32 * 0.95) as u32;
    let mut acc = 0u32;
    let mut p05 = 0.0f32;
    let mut p85 = 0.85f32;
    let mut p95 = 1.0f32;
    let mut got_p05 = false;
    let mut got_p85 = false;
    for (bin, &cnt) in hist.iter().enumerate() {
        acc += cnt;
        if !got_p05 && acc >= p05_target {
            p05 = bin as f32 / 255.0;
            got_p05 = true;
        }
        if !got_p85 && acc >= p85_target {
            p85 = bin as f32 / 255.0;
            got_p85 = true;
        }
        if acc >= p95_target {
            p95 = bin as f32 / 255.0;
            break;
        }
    }

    let wp_luma_min = p85.max(0.50);
    let (mut wp_r_sum, mut wp_g_sum, mut wp_b_sum, mut wp_cnt) = (0.0f64, 0.0f64, 0.0f64, 0usize);
    if p95 > 0.55 {
        for (i, px) in rgb8.as_chunks::<3>().0.iter().enumerate() {
            if luma[i] >= wp_luma_min {
                wp_r_sum += px[0] as f64;
                wp_g_sum += px[1] as f64;
                wp_b_sum += px[2] as f64;
                wp_cnt += 1;
            }
        }
    }
    let wb = if wp_cnt >= (total / 20).max(1) {
        let mr = (wp_r_sum / wp_cnt as f64) as f32;
        let mg = (wp_g_sum / wp_cnt as f64) as f32;
        let mb = (wp_b_sum / wp_cnt as f64) as f32;
        (
            (240.0 / mr.max(80.0)).clamp(0.75, 1.50),
            (240.0 / mg.max(80.0)).clamp(0.75, 1.50),
            (240.0 / mb.max(80.0)).clamp(0.75, 1.50),
        )
    } else {
        (1.0, 1.0, 1.0)
    };
    (p05, (p95 - p05).clamp(0.0, 1.0), wb)
}

fn classify_preview_pixels(
    rgb8: &[u8],
    luma: &[f32],
    wb: (f32, f32, f32),
    total: usize,
) -> (Vec<u8>, usize, usize) {
    let (wb_sr, wb_sg, wb_sb) = wb;
    let mut cls = vec![0u8; total];
    let mut paper_count = 0usize;
    let mut skin_count = 0usize;
    for (i, px) in rgb8.as_chunks::<3>().0.iter().enumerate() {
        let r = px[0] as f32;
        let g = px[1] as f32;
        let b = px[2] as f32;
        let wb_r = (r * wb_sr).min(255.0);
        let wb_g = (g * wb_sg).min(255.0);
        let wb_b = (b * wb_sb).min(255.0);
        if is_balanced_skin_rgb(r, g, b, wb_r, wb_g, wb_b) {
            cls[i] = 3;
            skin_count += 1;
        } else {
            let wb_y = (wb_r * 0.2126 + wb_g * 0.7152 + wb_b * 0.0722) / 255.0;
            let wb_chroma = wb_r.max(wb_g).max(wb_b) - wb_r.min(wb_g).min(wb_b);
            if wb_y >= 0.70 && wb_chroma <= 42.0 {
                cls[i] = 1;
                paper_count += 1;
            } else {
                let raw_chroma = r.max(g).max(b) - r.min(g).min(b);
                if luma[i] < 0.32 && raw_chroma <= 55.0 {
                    cls[i] = 2;
                }
            }
        }
    }
    (cls, paper_count, skin_count)
}

fn pixel_contacts_ink_and_paper(
    cls: &[u8],
    wu: usize,
    hu: usize,
    x: usize,
    y: usize,
) -> (bool, bool) {
    let mut near_ink = false;
    let mut near_paper = false;
    for ny in y.saturating_sub(2)..=(y + 2).min(hu - 1) {
        let row = ny * wu;
        for nx in x.saturating_sub(2)..=(x + 2).min(wu - 1) {
            match cls[row + nx] {
                2 => near_ink = true,
                1 => near_paper = true,
                _ => {}
            }
        }
    }
    (near_ink, near_paper)
}

fn enqueue_skin_neighbors(
    cls: &[u8],
    visited: &mut [bool],
    queue: &mut Vec<usize>,
    idx: usize,
    wu: usize,
    hu: usize,
) {
    let y = idx / wu;
    let x = idx % wu;
    let candidates = [
        (x > 0).then(|| idx - 1),
        (x + 1 < wu).then(|| idx + 1),
        (y > 0).then(|| idx - wu),
        (y + 1 < hu).then(|| idx + wu),
    ];
    for nb in candidates.into_iter().flatten() {
        if cls[nb] == 3 && !visited[nb] {
            visited[nb] = true;
            queue.push(nb);
        }
    }
}

fn detect_skin_blob_ink_overlap(cls: &[u8], wu: usize, hu: usize) -> bool {
    let total = wu * hu;
    let min_blob_area = ((total as f32) * 0.008).max(16.0) as usize;
    let min_contact_px = ((wu.min(hu) as f32) * 0.06).max(6.0) as usize;
    let max_edge_w = ((wu as f32) * 0.55) as usize;
    let max_edge_h = ((hu as f32) * 0.55) as usize;
    let mut visited = vec![false; total];
    let mut queue = Vec::<usize>::with_capacity(1024);

    for start in 0..total {
        if cls[start] != 3 || visited[start] {
            continue;
        }
        visited[start] = true;
        queue.clear();
        queue.push(start);
        let mut head = 0usize;
        let (mut area, mut ink_contact, mut paper_contact) = (0usize, 0usize, 0usize);
        let (mut c_min_x, mut c_max_x) = (wu, 0usize);
        let (mut c_min_y, mut c_max_y) = (hu, 0usize);
        let (mut t_l, mut t_r, mut t_t, mut t_b) = (false, false, false, false);

        while head < queue.len() {
            let idx = queue[head];
            head += 1;
            area += 1;
            let y = idx / wu;
            let x = idx % wu;
            c_min_x = c_min_x.min(x);
            c_max_x = c_max_x.max(x);
            c_min_y = c_min_y.min(y);
            c_max_y = c_max_y.max(y);
            t_l |= x <= 1;
            t_r |= x + 2 >= wu;
            t_t |= y <= 1;
            t_b |= y + 2 >= hu;

            let (near_ink, near_paper) = pixel_contacts_ink_and_paper(cls, wu, hu, x, y);
            ink_contact += usize::from(near_ink);
            paper_contact += usize::from(near_paper);
            enqueue_skin_neighbors(cls, &mut visited, &mut queue, idx, wu, hu);
        }

        let edges_touched =
            usize::from(t_l) + usize::from(t_r) + usize::from(t_t) + usize::from(t_b);
        let spans_too_much_edge = ((t_t || t_b) && (c_max_x - c_min_x + 1) > max_edge_w)
            || ((t_l || t_r) && (c_max_y - c_min_y + 1) > max_edge_h);
        if area >= min_blob_area
            && edges_touched <= 1
            && !spans_too_much_edge
            && ink_contact >= min_contact_px
            && paper_contact >= min_contact_px
        {
            return true;
        }
    }
    false
}

struct GradientBorderStats {
    focus_mtf_center: f32,
    focus_mtf_corner_ratio: f32,
    quad_uv: [[f32; 2]; 4],
    border_skin_or_finger: usize,
    border_samples: usize,
    border_desk_surround: bool,
}

fn scan_gradients_and_borders(
    luma: &[f32],
    cls: &[u8],
    wu: usize,
    hu: usize,
    p05: f32,
) -> GradientBorderStats {
    let (cx0, cx1, cy0, cy1) = (wu / 4, (wu * 3) / 4, hu / 4, (hu * 3) / 4);
    let (mut center_grad, mut center_cnt) = (0.0f32, 0usize);
    let (mut outer_grad, mut outer_cnt) = (0.0f32, 0usize);
    let (mut min_x, mut max_x, mut min_y, mut max_y) = (wu, 0usize, hu, 0usize);
    let (mut border_skin_or_finger, mut border_samples) = (0usize, 0usize);
    let (moat_x, moat_y) = ((wu / 16).max(2), (hu / 16).max(2));
    let (mut left_skin, mut left_tot) = (0usize, 0usize);
    let (mut right_skin, mut right_tot) = (0usize, 0usize);
    let (mut top_skin, mut top_tot) = (0usize, 0usize);
    let (mut bot_skin, mut bot_tot) = (0usize, 0usize);

    for y in 1..hu.saturating_sub(1) {
        for x in 1..wu.saturating_sub(1) {
            let idx = y * wu + x;
            let gx = luma[idx + 1] - luma[idx - 1];
            let gy = luma[(y + 1) * wu + x] - luma[(y - 1) * wu + x];
            let g = gx.hypot(gy);
            if x >= cx0 && x < cx1 && y >= cy0 && y < cy1 {
                center_grad += g;
                center_cnt += 1;
            } else {
                outer_grad += g;
                outer_cnt += 1;
            }
            if g > 0.08 || luma[idx] > (p05 + 0.15).min(0.85) {
                min_x = min_x.min(x);
                max_x = max_x.max(x);
                min_y = min_y.min(y);
                max_y = max_y.max(y);
            }
            let is_skin = usize::from(cls[idx] == 3);
            if x < moat_x {
                border_samples += 1;
                left_tot += 1;
                border_skin_or_finger += is_skin;
                left_skin += is_skin;
            } else if x >= wu - moat_x {
                border_samples += 1;
                right_tot += 1;
                border_skin_or_finger += is_skin;
                right_skin += is_skin;
            } else if y < moat_y {
                border_samples += 1;
                top_tot += 1;
                border_skin_or_finger += is_skin;
                top_skin += is_skin;
            } else if y >= hu - moat_y {
                border_samples += 1;
                bot_tot += 1;
                border_skin_or_finger += is_skin;
                bot_skin += is_skin;
            }
        }
    }

    let focus_mtf_center = if center_cnt > 0 {
        ((center_grad / center_cnt as f32) * 3.2).clamp(0.0, 1.0)
    } else {
        0.0
    };
    let outer_mean = if outer_cnt > 0 {
        (outer_grad / outer_cnt as f32) * 3.2
    } else {
        0.0
    };
    let focus_mtf_corner_ratio = if focus_mtf_center > 1e-4 {
        (outer_mean / focus_mtf_center).clamp(0.0, 1.0)
    } else {
        0.0
    };
    let (u0, v0, u1, v1) = if max_x > min_x + 8 && max_y > min_y + 8 {
        (
            (min_x as f32 / (wu - 1) as f32).clamp(0.02, 0.25),
            (min_y as f32 / (hu - 1) as f32).clamp(0.02, 0.25),
            (max_x as f32 / (wu - 1) as f32).clamp(0.75, 0.98),
            (max_y as f32 / (hu - 1) as f32).clamp(0.75, 0.98),
        )
    } else {
        (0.04, 0.04, 0.96, 0.96)
    };
    let left_edge_hit = left_tot > 0 && (left_skin as f32 / left_tot as f32) > 0.15;
    let right_edge_hit = right_tot > 0 && (right_skin as f32 / right_tot as f32) > 0.15;
    let top_edge_hit = top_tot > 0 && (top_skin as f32 / top_tot as f32) > 0.15;
    let bot_edge_hit = bot_tot > 0 && (bot_skin as f32 / bot_tot as f32) > 0.15;

    GradientBorderStats {
        focus_mtf_center,
        focus_mtf_corner_ratio,
        quad_uv: [[u0, v0], [u1, v0], [u0, v1], [u1, v1]],
        border_skin_or_finger,
        border_samples,
        border_desk_surround: (left_edge_hit && right_edge_hit) || (top_edge_hit && bot_edge_hit),
    }
}

pub(super) fn compute_preview_telemetry(rgb8: &[u8], w: u32, h: u32) -> PreviewTelemetry {
    let wu = w as usize;
    let hu = h as usize;
    let total = (wu * hu).max(1);
    let mut luma = vec![0.0f32; total];
    let mut hist = [0u32; 256];
    let mut glare_clipped = 0usize;

    for (i, px) in rgb8.as_chunks::<3>().0.iter().enumerate() {
        let y = rgb_luma(px);
        luma[i] = y;
        let bin = (y * 255.0).round().clamp(0.0, 255.0) as usize;
        hist[bin] += 1;
        if px[0] >= 250 && px[1] >= 250 && px[2] >= 250 {
            glare_clipped += 1;
        }
    }

    let (p05, shadow_range_ratio, wb) = estimate_luma_percentiles_and_wb(rgb8, &luma, &hist, total);
    let glare_clipped_ratio = (glare_clipped as f32) / (total as f32);
    let (cls, paper_count, skin_count) = classify_preview_pixels(rgb8, &luma, wb, total);
    let grad = scan_gradients_and_borders(&luma, &cls, wu, hu, p05);

    let paper_frac = paper_count as f32 / total as f32;
    let skin_frac = skin_count as f32 / total as f32;
    let has_document_paper = paper_frac >= 0.35;
    let thumb_touches_ink_moat = has_document_paper
        && (0.008..=0.28).contains(&skin_frac)
        && wu >= 8
        && hu >= 8
        && detect_skin_blob_ink_overlap(&cls, wu, hu);

    let area_frac =
        (grad.quad_uv[1][0] - grad.quad_uv[0][0]) * (grad.quad_uv[2][1] - grad.quad_uv[0][1]);
    // Sensor noise in a dark frame (phone lying on the desk) has gradients everywhere and would
    // otherwise score like a page.
    let lit = hist[90..].iter().sum::<u32>() as f32 / total as f32;
    let doc_confidence = if lit < 0.10 {
        0.0
    } else {
        (0.45 * area_frac.clamp(0.0, 1.0)
            + 0.35 * shadow_range_ratio
            + 0.20 * (1.0 - glare_clipped_ratio))
            .clamp(0.0, 1.0)
    };

    let mut two_page = false;
    if wu > hu && (wu as f32 / hu as f32) > 1.25 {
        let (cx0, cx1, cy0, cy1) = (wu / 4, (wu * 3) / 4, hu / 4, (hu * 3) / 4);
        let mid_x = wu / 2;
        let mut spine_sum = 0.0f32;
        let mut flank_sum = 0.0f32;
        for y in cy0..cy1 {
            spine_sum += luma[y * wu + mid_x];
            flank_sum += 0.5 * (luma[y * wu + cx0] + luma[y * wu + cx1.min(wu - 1)]);
        }
        let rows = (cy1 - cy0).max(1) as f32;
        let spine_drop = (flank_sum - spine_sum) / rows;
        two_page = spine_drop > 0.04 || (wu as f32 / hu as f32) > 1.28;
    }

    let margin_thumb_warning = has_document_paper
        && skin_frac <= 0.28
        && !grad.border_desk_surround
        && grad.border_samples > 0
        && (grad.border_skin_or_finger as f32 / grad.border_samples as f32) > 0.08;

    PreviewTelemetry {
        doc_confidence,
        focus_mtf_center: grad.focus_mtf_center,
        focus_mtf_corner_ratio: grad.focus_mtf_corner_ratio,
        glare_clipped_ratio,
        shadow_range_ratio,
        two_page_book_detected: two_page,
        thumb_touches_ink_moat,
        margin_thumb_warning,
        quad_uv: grad.quad_uv,
    }
}
