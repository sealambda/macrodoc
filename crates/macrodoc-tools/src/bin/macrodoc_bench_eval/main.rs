// SPDX-License-Identifier: MPL-2.0

//! Neutral 300 DPI competitor evaluation CLI (`rxing` + `PP-OCRv5` + `GroundedExtraction`).

#![forbid(unsafe_code)]

mod image_decode;
mod scoring;
#[cfg(test)]
mod tests;

use std::fs;
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use macrodoc_ml::{
    OcrDetSession, OcrPipelineError, OcrRecSession, OcrSessionConfig, OcrToken, OrtRuntimeConfig,
    resize_rgb8_to_chw_f32,
};

use image_decode::{crop_rgb8_box, decode_all_barcodes_on_page, decode_image_rgb8};
use scoring::{
    BenchEvalReport, GroundTruthDocument, score_against_ground_truth, validate_ocr_tokens_for_eval,
};

fn print_usage() {
    eprintln!(
        "Usage: macrodoc-bench-eval --image <page_300dpi.png> [--models-dir <dir>] [--ground-truth <gt.json>] [--out <eval.json>]\n\
         \n\
         Options:\n\
         \t--image <path>         300 DPI PNG page render to evaluate\n\
         \t--models-dir <dir>     Optional models root directory containing ppocrv5-base\n\
         \t--ground-truth <path>  Optional ground_truth.json for critical-field & barcode scoring\n\
         \t--out <path>           Optional JSON evaluation output path\n\
         \t--help, -h             Show this usage message"
    );
}

fn recognize_page_with_ort(
    rgb8: &[u8],
    width_px: u32,
    height_px: u32,
    det: &mut OcrDetSession,
    rec: &mut OcrRecSession,
) -> Result<(String, Vec<OcrToken>), String> {
    let det_chw = resize_rgb8_to_chw_f32(rgb8, width_px, height_px, 960, 960);
    let boxes = det
        .detect_boxes_from_chw_960(&det_chw, width_px, height_px, 0.30)
        .map_err(|e| format!("OCR det failed: {e}"))?;
    let mut ocr_text = String::new();
    let mut ocr_tokens = Vec::new();
    let mut char_cursor = 0usize;
    let mut next_ro = 0u32;
    for rect @ [x0, y0, x1, y1] in boxes {
        let cw = x1.saturating_sub(x0);
        let ch = y1.saturating_sub(y0);
        if cw == 0 || ch == 0 {
            continue;
        }
        let crop = crop_rgb8_box(rgb8, width_px, rect);
        let bbox_norm = [
            x0 as f32 / width_px.max(1) as f32,
            y0 as f32 / height_px.max(1) as f32,
            x1 as f32 / width_px.max(1) as f32,
            y1 as f32 / height_px.max(1) as f32,
        ];
        let toks = rec
            .recognize_crop_tokens_with_perturbations(
                &crop,
                cw,
                ch,
                bbox_norm,
                &mut next_ro,
                &mut char_cursor,
            )
            .map_err(|e| format!("OCR rec failed: {e}"))?;
        for tok in toks.into_iter().filter(|t| !t.text.is_empty()) {
            if !ocr_text.is_empty() {
                ocr_text.push(' ');
            }
            ocr_text.push_str(&tok.text);
            ocr_tokens.push(tok);
        }
    }
    Ok((ocr_text, ocr_tokens))
}

pub(crate) fn evaluate_page(
    image_path: &Path,
    models_dir: Option<&Path>,
    ground_truth_path: Option<&Path>,
) -> Result<BenchEvalReport, String> {
    let (width_px, height_px, rgb8) = decode_image_rgb8(image_path)?;
    let decoded_barcodes = decode_all_barcodes_on_page(&rgb8, width_px, height_px);

    let mut ort_cfg = OrtRuntimeConfig::from_env();
    if let Some(dir) = models_dir {
        ort_cfg.models_root = Some(dir.to_path_buf());
    }

    let (ocr_backend, ocr_text, ocr_tokens) = match (
        OcrDetSession::load(&ort_cfg, None),
        OcrRecSession::load(&ort_cfg, OcrSessionConfig::default(), None, None),
    ) {
        (Ok(mut det), Ok(mut rec)) => {
            let (text, tokens) =
                recognize_page_with_ort(&rgb8, width_px, height_px, &mut det, &mut rec)?;
            ("ort".to_owned(), text, tokens)
        }
        (Err(OcrPipelineError::ModelPackNotInstalled(_)), _)
        | (_, Err(OcrPipelineError::ModelPackNotInstalled(_))) => {
            ("unavailable".to_owned(), String::new(), Vec::new())
        }
        (Err(e), _) | (_, Err(e)) => {
            return Err(format!("OCR initialization error: {e}"));
        }
    };

    let extractions = validate_ocr_tokens_for_eval(&ocr_text, &ocr_tokens, &decoded_barcodes);

    let (barcode_match, critical_fields) = if let Some(gt_path) = ground_truth_path {
        let gt_bytes = fs::read(gt_path).map_err(|e| format!("read {}: {e}", gt_path.display()))?;
        let gt: GroundTruthDocument = serde_json::from_slice(&gt_bytes)
            .map_err(|e| format!("parse {}: {e}", gt_path.display()))?;
        let (bm, cf) = score_against_ground_truth(&gt, &decoded_barcodes, &ocr_text, &extractions);
        (Some(bm), Some(cf))
    } else {
        (None, None)
    };

    Ok(BenchEvalReport {
        image_path: image_path.to_string_lossy().into_owned(),
        width_px,
        height_px,
        ocr_backend,
        ocr_text,
        decoded_barcodes,
        barcode_match,
        critical_fields,
        extractions,
    })
}

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.iter().any(|a| a == "--help" || a == "-h") {
        print_usage();
        return ExitCode::SUCCESS;
    }
    if args.is_empty() {
        print_usage();
        return ExitCode::from(2);
    }

    let mut image_path: Option<PathBuf> = None;
    let mut models_dir: Option<PathBuf> = None;
    let mut gt_path: Option<PathBuf> = None;
    let mut out_path: Option<PathBuf> = None;

    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--image" | "--models-dir" | "--ground-truth" | "--out" => {
                let flag = &args[i];
                let Some(val) = args.get(i + 1) else {
                    eprintln!("ERROR: missing value for {flag}");
                    print_usage();
                    return ExitCode::from(2);
                };
                match flag.as_str() {
                    "--image" => image_path = Some(PathBuf::from(val)),
                    "--models-dir" => models_dir = Some(PathBuf::from(val)),
                    "--ground-truth" => gt_path = Some(PathBuf::from(val)),
                    "--out" => out_path = Some(PathBuf::from(val)),
                    _ => {}
                }
                i += 2;
            }
            other => {
                eprintln!("ERROR: unknown argument '{other}'");
                print_usage();
                return ExitCode::from(2);
            }
        }
    }

    let Some(img) = image_path else {
        eprintln!("ERROR: --image is required");
        print_usage();
        return ExitCode::from(2);
    };

    match evaluate_page(&img, models_dir.as_deref(), gt_path.as_deref()) {
        Ok(report) => {
            let json = match serde_json::to_string_pretty(&report) {
                Ok(j) => j,
                Err(e) => {
                    eprintln!("ERROR: serialize eval report: {e}");
                    return ExitCode::from(1);
                }
            };
            if let Some(out) = out_path {
                if let Some(parent) = out.parent()
                    && !parent.as_os_str().is_empty()
                    && let Err(e) = fs::create_dir_all(parent)
                {
                    eprintln!("ERROR: mkdir {}: {e}", parent.display());
                    return ExitCode::from(1);
                }
                if let Err(e) = fs::write(&out, &json) {
                    eprintln!("ERROR: write {}: {e}", out.display());
                    return ExitCode::from(1);
                }
            } else {
                println!("{json}");
            }
            ExitCode::SUCCESS
        }
        Err(e) => {
            eprintln!("ERROR: {e}");
            ExitCode::from(1)
        }
    }
}
