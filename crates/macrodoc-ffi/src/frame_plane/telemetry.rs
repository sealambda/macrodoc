// SPDX-License-Identifier: MPL-2.0

//! Minimal viewfinder specular-glare telemetry.
//!
//! Legacy skin-color heuristics, shadow-as-ink moats, vacuous bounding-box fallbacks, and
//! `two_page_book_detected` width-ratio checks were deleted: document quads come strictly from
//! the platform detector (`Vision` on iOS, ONNX detector on Android) and occluded pixels are
//! never synthesized or hard-blocked.

/// Fraction of pixels in `rgb8` with specular highlight clipping (all RGB channels `>= 252`).
pub(super) fn compute_glare_clipped_ratio(rgb8: &[u8], w: u32, h: u32) -> f32 {
    let total = (w as usize).saturating_mul(h as usize);
    if total == 0 || rgb8.len() < total * 3 {
        return 0.0;
    }
    let clipped = rgb8
        .as_chunks::<3>()
        .0
        .iter()
        .take(total)
        .filter(|px| px[0] >= 252 && px[1] >= 252 && px[2] >= 252)
        .count();
    clipped as f32 / total as f32
}
