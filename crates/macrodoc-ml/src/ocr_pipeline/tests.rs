// SPDX-License-Identifier: MPL-2.0

use std::path::PathBuf;

use crate::ort_runtime::OrtRuntimeConfig;

use super::{
    OcrCharBox, OcrDetSession, OcrPipelineError, OcrRecSession, OcrSessionConfig,
    align_perturbation_word, line_has_candidate_extraction_token, plan_wide_crop_windows,
    remap_window_char_box, softmax_temperature, split_ocr_line_words,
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
