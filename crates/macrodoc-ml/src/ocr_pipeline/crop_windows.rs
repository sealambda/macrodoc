// SPDX-License-Identifier: MPL-2.0

//! Text-line crop preprocessing for `PP-OCRv5_mobile_rec`: zero-copy vertical blank-margin
//! trimming, ink-free gutter scanning, word-space-first `<= 640 px` window planning, and
//! lockstep character-box stitching across horizontal windows.

use super::{OCR_REC_HEIGHT, OcrCharBox};

/// Remaps a window-normalized `[0.0, 1.0]` `OcrCharBox` into full-line `[0.0, 1.0]` coordinates.
pub(super) fn remap_window_char_box(
    mut b: OcrCharBox,
    x0: u32,
    x1: u32,
    crop_w: u32,
) -> OcrCharBox {
    let denom = (crop_w.max(1)) as f32;
    let offset = (x0 as f32) / denom;
    let scale = (x1.saturating_sub(x0) as f32) / denom;
    b.x_start_px = (offset + b.x_start_px * scale).clamp(0.0, 1.0);
    b.x_end_px = (offset + b.x_end_px * scale).clamp(0.0, 1.0);
    b
}

/// Appends one recognized horizontal window segment into `(combined_text, combined_boxes, min_conf)`,
/// trimming leading/trailing whitespace in lockstep on both `seg_text` and `seg_boxes` and pushing
/// a matching synthetic space box when joining across a word-space gutter so `combined_boxes[i]`
/// always aligns 1:1 with `combined_text.chars().nth(i)`.
pub(super) fn append_window_segment(
    combined_text: &mut String,
    combined_boxes: &mut Vec<OcrCharBox>,
    min_conf: &mut f32,
    seg_text: &str,
    seg_boxes: Vec<OcrCharBox>,
    window: (u32, u32, bool),
    crop_w: u32,
) {
    let (x0, x1, preceded_by_word_space) = window;
    let trimmed = seg_text.trim();
    if trimmed.is_empty() {
        return;
    }
    let lead_ws = seg_text.chars().take_while(|c| c.is_whitespace()).count();
    let trim_chars = trimmed.chars().count();
    let box_start = lead_ws.min(seg_boxes.len());
    let box_end = (lead_ws + trim_chars).min(seg_boxes.len());
    if !combined_text.is_empty() && preceded_by_word_space {
        combined_text.push(' ');
        let split_norm = (x0 as f32) / (crop_w.max(1) as f32);
        combined_boxes.push(OcrCharBox {
            ch: ' ',
            x_start_px: split_norm,
            x_end_px: split_norm,
            calibrated_prob: 1.0,
        });
    }
    combined_text.push_str(trimmed);
    for b in seg_boxes
        .into_iter()
        .skip(box_start)
        .take(box_end - box_start)
    {
        *min_conf = (*min_conf).min(b.calibrated_prob);
        combined_boxes.push(remap_window_char_box(b, x0, x1, crop_w));
    }
}

/// Zero-copy trims excess top/bottom white-paper margins from a generously unclipped DBNet crop,
/// retaining a symmetric ~16% margin around the true ink rows so `PP-OCRv5_mobile_rec` sees
/// vertically centered glyphs (~36 px inside its 48 px height) and accurate aspect ratios.
/// Passes dark-background / inverted banners through unchanged.
pub(super) fn trim_vertical_blank_margins(
    crop_rgb8: &[u8],
    crop_w: u32,
    crop_h: u32,
) -> (&[u8], u32) {
    let cw = crop_w as usize;
    let ch = crop_h as usize;
    let row_bytes = cw * 3;
    if cw < 4 || ch < 12 || crop_rgb8.len() < row_bytes * ch {
        return (crop_rgb8, crop_h);
    }
    // Only trim bright-paper crops (top/bottom border rows average >= 200 RGB).
    let row_mean = |y: usize| -> u64 {
        let row = &crop_rgb8[y * row_bytes..(y + 1) * row_bytes];
        row.iter().map(|&b| u64::from(b)).sum::<u64>() / (row_bytes as u64)
    };
    if row_mean(0) < 200 || row_mean(ch - 1) < 200 {
        return (crop_rgb8, crop_h);
    }
    let min_dark_cols = (cw / 256).max(2);
    let mut first_ink: Option<usize> = None;
    let mut last_ink: usize = 0;
    for y in 0..ch {
        let row = &crop_rgb8[y * row_bytes..(y + 1) * row_bytes];
        let mut dark = 0usize;
        for px in row.as_chunks::<3>().0 {
            if u32::from(px[0]) + u32::from(px[1]) + u32::from(px[2]) < 3 * 180 {
                dark += 1;
                if dark >= min_dark_cols {
                    break;
                }
            }
        }
        if dark >= min_dark_cols {
            if first_ink.is_none() {
                first_ink = Some(y);
            }
            last_ink = y;
        }
    }
    let Some(y0) = first_ink else {
        return (crop_rgb8, crop_h);
    };
    let ink_h = last_ink - y0 + 1;
    if ink_h < 6 {
        return (crop_rgb8, crop_h);
    }
    let pad = ((ink_h as f32) * 0.16).round().max(3.0) as usize;
    let ty0 = y0.saturating_sub(pad);
    let ty1 = (last_ink + 1 + pad).min(ch);
    let new_h = ty1.saturating_sub(ty0);
    if new_h < 8 || new_h >= ch {
        return (crop_rgb8, crop_h);
    }
    (&crop_rgb8[ty0 * row_bytes..ty1 * row_bytes], new_h as u32)
}

/// Scans an RGB8 text-line crop and returns contiguous ink-free column gutters `(start, end_incl)`
/// plus per-column RGB brightness sums (used only when no ink-free cut exists).
fn scan_ink_free_gutters(crop_rgb8: &[u8], cw: usize, ch: usize) -> (Vec<(u32, u32)>, Vec<u64>) {
    // Classify ink-free columns by dark-pixel count (not column mean), so short horizontal
    // strokes like the flag of `'1'`, hyphens, or periods are never mistaken for whitespace.
    let max_speckle_px = usize::from(ch >= 32);
    let mut col_sum = vec![0u64; cw];
    let mut gutters: Vec<(u32, u32)> = Vec::new();
    let mut g_start: Option<u32> = None;
    for (cx, sum_slot) in col_sum.iter_mut().enumerate().take(cw) {
        let mut dark = 0usize;
        let mut sum = 0u64;
        for y in 0..ch {
            let off = (y * cw + cx) * 3;
            let px_sum = u64::from(crop_rgb8[off])
                + u64::from(crop_rgb8[off + 1])
                + u64::from(crop_rgb8[off + 2]);
            sum += px_sum;
            if px_sum < 3 * 180 {
                dark += 1;
            }
        }
        *sum_slot = sum;
        if dark <= max_speckle_px {
            if g_start.is_none() {
                g_start = Some(cx as u32);
            }
        } else if let Some(s) = g_start.take() {
            gutters.push((s, (cx - 1) as u32));
        }
    }
    if let Some(s) = g_start {
        gutters.push((s, (cw - 1) as u32));
    }
    (gutters, col_sum)
}

/// Splits wide text lines whose aspect-scaled width exceeds the `640 px` static bucket
/// into horizontal windows `(x0, x1, preceded_by_word_space)` so full-width A4 lines are never
/// squashed 3x. Prefers splitting at the midpoint of a genuine ink-free word space so unbroken
/// tokens (IBANs, invoice IDs, URLs) stay intact, and falls back to the widest ink-free
/// inter-glyph gap with `preceded_by_word_space = false` only when a single token exceeds a window.
pub(super) fn plan_wide_crop_windows(
    crop_rgb8: &[u8],
    crop_w: u32,
    crop_h: u32,
    scale_x: f32,
) -> Vec<(u32, u32, bool)> {
    if crop_w == 0 || crop_h == 0 {
        return Vec::new();
    }
    let ratio = (crop_w as f32) / (crop_h as f32);
    let unclamped_w = (OCR_REC_HEIGHT as f32) * ratio * scale_x.max(0.1);
    if unclamped_w <= 640.0 || crop_rgb8.len() < (crop_w as usize) * (crop_h as usize) * 3 {
        return vec![(0, crop_w, false)];
    }

    let max_win_w = ((640.0 / ((OCR_REC_HEIGHT as f32) * scale_x.max(0.1))) * (crop_h as f32))
        .floor()
        .max(16.0) as u32;
    let (gutters, col_sum) = scan_ink_free_gutters(crop_rgb8, crop_w as usize, crop_h as usize);

    // Real word spaces span ~0.32..0.42*crop_h while inter-glyph gaps stay <= 0.18*crop_h.
    let min_word_space_cols = ((crop_h as f32) * 0.28).round().max(4.0) as u32;

    let mut windows = Vec::new();
    let mut x = 0u32;
    let mut next_preceded_by_space = false;
    while x < crop_w {
        let hard_end = (x + max_win_w).min(crop_w);
        if hard_end >= crop_w {
            windows.push((x, crop_w, next_preceded_by_space));
            break;
        }

        // Priority 1: rightmost genuine word space inside `(x + max_win_w/8, hard_end)` so
        // unbroken tokens (IBANs/URLs) remain intact in one window whenever possible.
        let min_word_split = x + (max_win_w / 8).max(1);
        let word_split = gutters
            .iter()
            .filter(|&&(gs, ge)| {
                let width = ge - gs + 1;
                let mid = gs + (ge - gs) / 2;
                width >= min_word_space_cols
                    && gs > x
                    && ge + 1 < crop_w
                    && mid >= min_word_split
                    && mid < hard_end
            })
            .map(|&(gs, ge)| gs + (ge - gs) / 2 + 1)
            .max();

        let (end, is_word_space) = if let Some(split_x) = word_split {
            (split_x.min(hard_end).max(x + 1), true)
        } else {
            // Priority 2: widest ink-free inter-glyph gap in the trailing quarter (no word space).
            let search_lo = x + (max_win_w * 3) / 4;
            let inter_glyph_split = gutters
                .iter()
                .filter_map(|&(gs, ge)| {
                    let cs = gs.max(search_lo);
                    let ce = ge.min(hard_end.saturating_sub(1));
                    (cs <= ce).then(|| (ge - gs + 1, cs + (ce - cs) / 2 + 1))
                })
                .max();

            if let Some((gutter_w, split_x)) = inter_glyph_split {
                // A word space centered past `hard_end` lands here and still separates two words.
                (
                    split_x.min(hard_end).max(x + 1),
                    gutter_w >= min_word_space_cols,
                )
            } else {
                // Priority 3: brightest column in the trailing quarter (no ink-free cut exists).
                let best_cx = (search_lo..hard_end)
                    .max_by_key(|&cx| (col_sum[cx as usize], cx))
                    .unwrap_or_else(|| hard_end.saturating_sub(1));
                ((best_cx + 1).min(hard_end).max(x + 1), false)
            }
        };

        windows.push((x, end, next_preceded_by_space));
        next_preceded_by_space = is_word_space;
        x = end;
    }
    windows
}
