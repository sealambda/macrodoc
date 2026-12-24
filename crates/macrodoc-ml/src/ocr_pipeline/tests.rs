// SPDX-License-Identifier: MPL-2.0

use std::path::PathBuf;

use crate::ort_runtime::OrtRuntimeConfig;

use super::crop_windows::{
    append_window_segment, plan_wide_crop_windows, remap_window_char_box,
    trim_vertical_blank_margins,
};
use super::det::extract_connected_text_boxes;
use super::{
    OcrCharBox, OcrDetSession, OcrPipelineError, OcrRecSession, OcrSessionConfig,
    align_perturbation_word, line_has_candidate_extraction_token, softmax_temperature,
    split_ocr_line_words,
};

#[test]
fn ocr_sessions_fail_explicitly_when_ort_or_packs_absent() {
    let cfg = OrtRuntimeConfig {
        dylib_path: Some(PathBuf::from("/nonexistent/libonnxruntime.so")),
        models_root: Some(PathBuf::from("/nonexistent/models")),
        intra_threads: 2,
    };
    assert!(matches!(
        OcrDetSession::load(&cfg, None),
        Err(OcrPipelineError::ModelPackNotInstalled(_))
    ));
    assert!(matches!(
        OcrRecSession::load(&cfg, OcrSessionConfig::default(), None, None),
        Err(OcrPipelineError::ModelPackNotInstalled(_))
    ));
}

#[test]
fn wide_a4_line_crop_splits_at_whitespace_instead_of_squashing_into_640px() {
    let w = 1800u32;
    let h = 48u32;
    // Dark ink bands with clear white gutters at x=560..580 and x=1160..1180.
    let mut rgb = vec![20u8; (w * h * 3) as usize];
    for y in 0..h {
        for x in (560..580).chain(1160..1180) {
            let off = ((y * w + x) * 3) as usize;
            rgb[off] = 250;
            rgb[off + 1] = 250;
            rgb[off + 2] = 250;
        }
    }
    let windows = plan_wide_crop_windows(&rgb, w, h, 1.0);
    assert!(
        windows.len() >= 3,
        "1800x48 line must split into >=3 <=640px windows, got {windows:?}"
    );
    assert_eq!(windows.first().unwrap().0, 0);
    assert_eq!(windows.last().unwrap().1, w);
    for &(a, b, _) in &windows {
        assert!(b > a && (b - a) <= 640, "window ({a}, {b}) exceeds 640px");
    }
    // First split must land inside the white gutter [560..580] and mark word-space join.
    assert!(
        (561..=581).contains(&windows[0].1),
        "expected split in whitespace gutter 560..580, got {}",
        windows[0].1
    );
    assert!(!windows[0].2);
    assert!(
        windows[1].2,
        "20px white gutter must set preceded_by_word_space=true"
    );

    // Continuous non-space token (e.g. long IBAN/URL with only 2px inter-glyph gaps)
    // must NOT inject a spurious space between windows.
    let mut tight = vec![20u8; (w * h * 3) as usize];
    for y in 0..h {
        for x in [560u32, 561, 1160, 1161] {
            let off = ((y * w + x) * 3) as usize;
            tight[off] = 250;
            tight[off + 1] = 250;
            tight[off + 2] = 250;
        }
    }
    let tight_windows = plan_wide_crop_windows(&tight, w, h, 1.0);
    assert!(tight_windows.len() >= 3);
    assert!(
        !tight_windows[1].2,
        "2px inter-glyph gap must NOT hallucinate a word space"
    );

    // Window-normalized char boxes must stay in [0.0, 1.0], never pixel-shifted > 1.0.
    let remapped = remap_window_char_box(
        OcrCharBox {
            ch: 'A',
            x_start_px: 0.25,
            x_end_px: 0.50,
            calibrated_prob: 0.99,
        },
        600,
        1200,
        1800,
    );
    assert!((remapped.x_start_px - (750.0 / 1800.0)).abs() < 1e-5);
    assert!((remapped.x_end_px - (900.0 / 1800.0)).abs() < 1e-5);
}

#[test]
fn wide_crop_prefers_earlier_word_space_and_never_slices_short_glyph_strokes() {
    // Models "IBAN: DE89370400440532013000" (1106x71): one 28px word space at x=197..=224,
    // plus a thin 8-row horizontal serif/flag stroke ("1") at x=901..=912 inside the trailing
    // quarter (high column mean brightness, but genuine ink) and a 11px inter-glyph gap at 924..=934.
    let w = 1106u32;
    let h = 71u32;
    let mut rgb = vec![255u8; (w * h * 3) as usize];
    for y in 10..60 {
        for x in 18..197 {
            let off = ((y * w + x) * 3) as usize;
            rgb[off..off + 3].fill(20);
        }
        for x in (225..895).chain(913..924).chain(935..1088) {
            let off = ((y * w + x) * 3) as usize;
            rgb[off..off + 3].fill(20);
        }
    }
    // 8-row flag of digit '1' at x=901..=912.
    for y in 18..26 {
        for x in 901..=912 {
            let off = ((y * w + x) * 3) as usize;
            rgb[off..off + 3].fill(20);
        }
    }
    let windows = plan_wide_crop_windows(&rgb, w, h, 1.0);
    assert_eq!(
        windows.len(),
        2,
        "must split into 2 intact windows: {windows:?}"
    );
    assert!(
        (197..=225).contains(&windows[0].1),
        "must split at the real word space x=197..224 instead of chopping the IBAN, got {}",
        windows[0].1
    );
    assert!(windows[1].2, "word-space split must join with space");

    // When no word space exists (single 1106px token), the 8-row flag of '1' must NOT be treated
    // as a word space or sliced across; fallback must cut cleanly in the ink-free gap without space.
    for y in 10..60 {
        for x in 197..225 {
            let off = ((y * w + x) * 3) as usize;
            rgb[off..off + 3].fill(20);
        }
    }
    let no_space_windows = plan_wide_crop_windows(&rgb, w, h, 1.0);
    assert_eq!(no_space_windows.len(), 2, "got {no_space_windows:?}");
    assert!(
        (924..=935).contains(&no_space_windows[0].1),
        "must cut in the widest ink-free gap 924..934 instead of slicing the '1' flag, got {}",
        no_space_windows[0].1
    );
    assert!(
        !no_space_windows[1].2,
        "11px inter-glyph gap must never inject a spurious word space"
    );
}

#[test]
fn vertical_blank_margin_trim_centers_unclipped_text_and_skips_dark_banners() {
    let w = 200u32;
    let h = 120u32;
    let mut rgb = vec![250u8; (w * h * 3) as usize];
    for y in 20..70 {
        for x in 10..190 {
            let off = ((y * w + x) * 3) as usize;
            rgb[off..off + 3].fill(20);
        }
    }
    let (trimmed, th) = trim_vertical_blank_margins(&rgb, w, h);
    // 50px ink + 2 * round(50 * 0.16 = 8) = 66px centered slice.
    assert_eq!(th, 66);
    assert_eq!(trimmed.len(), (w * th * 3) as usize);

    // Inverted white-on-black banner must pass through untouched.
    let dark_banner = vec![15u8; (w * h * 3) as usize];
    let (untouched, dh) = trim_vertical_blank_margins(&dark_banner, w, h);
    assert_eq!(dh, h);
    assert_eq!(untouched.len(), dark_banner.len());
}

#[test]
fn word_space_centered_past_the_window_limit_still_separates_words() {
    let (w, h) = (1000u32, 48u32);
    let mut rgb = vec![20u8; (w * h * 3) as usize];
    for y in 0..h {
        for x in 632..660 {
            let off = ((y * w + x) * 3) as usize;
            rgb[off..off + 3].fill(250);
        }
    }
    let windows = plan_wide_crop_windows(&rgb, w, h, 1.0);
    assert_eq!(windows.len(), 2, "{windows:?}");
    assert!((632..=640).contains(&windows[0].1), "{windows:?}");
    assert!(windows[1].2, "a 28px gutter is a word space: {windows:?}");
}

#[test]
fn append_window_segment_keeps_char_boxes_aligned_across_trim_and_word_join() {
    let make_boxes = |s: &str, probs: &[f32]| -> Vec<OcrCharBox> {
        s.chars()
            .zip(probs.iter().copied())
            .map(|(ch, calibrated_prob)| OcrCharBox {
                ch,
                x_start_px: 0.1,
                x_end_px: 0.9,
                calibrated_prob,
            })
            .collect()
    };
    let mut text = String::new();
    let mut boxes = Vec::new();
    let mut min_conf = 1.0f32;

    // Window 1 has a low-confidence trailing space that trim() strips.
    append_window_segment(
        &mut text,
        &mut boxes,
        &mut min_conf,
        "IBAN: ",
        make_boxes("IBAN: ", &[0.99, 0.99, 0.99, 0.99, 0.95, 0.40]),
        (0, 210, false),
        1100,
    );
    // Window 2 has a low-confidence leading space and joins across a word-space gutter.
    append_window_segment(
        &mut text,
        &mut boxes,
        &mut min_conf,
        " DE89",
        make_boxes(" DE89", &[0.35, 0.98, 0.97, 0.99, 0.96]),
        (210, 1100, true),
        1100,
    );

    assert_eq!(text, "IBAN: DE89");
    assert_eq!(boxes.len(), text.chars().count());
    let box_chars: String = boxes.iter().map(|b| b.ch).collect();
    assert_eq!(box_chars, text);
    // Neither trimmed boundary space (0.40, 0.35) may leak into min_conf or token slices.
    assert!(
        min_conf >= 0.95,
        "trimmed space leaked into min_conf={min_conf}"
    );
    let tok_min = boxes[6..10]
        .iter()
        .map(|b| b.calibrated_prob)
        .fold(1.0f32, f32::min);
    assert!((tok_min - 0.96).abs() < 1e-6);
}

#[test]
fn dbnet_unclip_ratio_expands_shrunk_text_line_without_clipping_caps() {
    // Shrunk DBNet probability component: 200x16 map pixels inside a 960x960 map
    // (maps to 2048x2560 document space -> raw_y = [533, 576], unclip ~= 11.1 map px ~= 30 doc px).
    let (map_w, map_h) = (960usize, 960usize);
    let mut prob_map = vec![0.0f32; map_w * map_h];
    for y in 200..216 {
        for x in 100..300 {
            prob_map[y * map_w + x] = 0.9;
        }
    }
    let boxes = extract_connected_text_boxes(&prob_map, map_w, map_h, 2048, 2560, 0.30);
    assert_eq!(boxes.len(), 1);
    let [x0, y0, x1, y1] = boxes[0];
    // Must expand well past the old 0.20*h (~9 px) padding so ascenders/caps stay intact.
    assert!(y0 <= 510, "top edge under-unclipped: y0={y0}");
    assert!(y1 >= 600, "bottom edge under-unclipped: y1={y1}");
    assert!(
        x0 < 200 && x1 > 650,
        "horizontal unclip out of range: [{x0}, {x1}]"
    );
}

#[test]
fn softmax_temperature_actually_calibrates_large_vocabulary_heads() {
    let mut probs = vec![0.0f32; 1024];
    probs[5] = 0.96;
    probs[6] = 0.04;
    let cal = softmax_temperature(&probs, 1.35);
    assert!(
        cal[5] < 0.945 && cal[5] > 0.85,
        "expected genuine T=1.35 temperature calibration on 1024-class head, got {}",
        cal[5]
    );

    // Realistic 18,385-class PP-OCRv5 post-softmax vector with uniform ~8e-7 CJK tail noise:
    // a sharp 0.985 peak must soften smoothly without collapsing under K^(1-1/T) tail blowup,
    // while an uncertain 0.90 peak must still calibrate below 0.94.
    let mut sharp_18k = vec![0.015f32 / 18_384.0; 18_385];
    sharp_18k[42] = 0.985;
    let cal_sharp = softmax_temperature(&sharp_18k, 1.5);
    assert!(
        cal_sharp[42] > 0.94 && cal_sharp[42] < 0.985,
        "sharp 18k-vocab peak must stay >0.94 and genuinely soften below 0.985, got {}",
        cal_sharp[42]
    );

    let mut weak_18k = vec![0.10f32 / 18_384.0; 18_385];
    weak_18k[42] = 0.90;
    let cal_weak = softmax_temperature(&weak_18k, 1.5);
    assert!(
        cal_weak[42] < 0.90 && cal_weak[42] > 0.75,
        "uncertain 18k-vocab peak must calibrate below 0.90, got {}",
        cal_weak[42]
    );
}

#[test]
fn lazy_perturbation_trigger_and_normalized_word_alignment() {
    assert!(!line_has_candidate_extraction_token(
        "Thank you for shopping at Macrodoc Market"
    ));
    assert!(line_has_candidate_extraction_token("Total Payable $14.50"));
    assert!(line_has_candidate_extraction_token("Date 25.12.2026"));
    assert!(line_has_candidate_extraction_token("€ 178,50"));
    assert!(line_has_candidate_extraction_token(
        "DE89370400440532013000"
    ));

    let pa_text = "Total : $14.50";
    let pa_words = split_ocr_line_words(pa_text);
    assert_eq!(
        align_perturbation_word("$14.50", 0.78, 2, pa_text, &pa_words, 1),
        "$14.50"
    );
    let pb_text = "Total : $14.58";
    let pb_words = split_ocr_line_words(pb_text);
    assert_eq!(
        align_perturbation_word("$14.50", 0.78, 2, pb_text, &pb_words, 1),
        "$14.58"
    );
}
