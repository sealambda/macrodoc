// SPDX-License-Identifier: MPL-2.0

//! Static-shape `ONNX Runtime Mobile` (`ort` `default-features = false`), temperature-scaled ($T > 1$)
//! visual CTC decoding (zero language-model auto-correction), and two-perturbation (`+/-0.5 px` / `0.9x-1.0x`)
//! CTC consensus.

mod det;
#[cfg(test)]
mod tests;

use std::path::Path;

use macrodoc_imaging::Sha256Digest;
use ort::session::{RunOptions, Session};
use ort::value::Tensor;
use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::model_registry::{
    ModelPackError, ModelPackKind, OnnxModelKind, resolve_verified_model_file,
};
use crate::ort_runtime::{
    OrtRuntimeConfig, OrtRuntimeError, init_ort_environment, load_verified_onnx_session_from_root,
    make_arena_shrinkage_run_options, resize_rgb8_to_chw_f32,
};

pub use det::OcrDetSession;

/// Static input dimensions preventing ANE/Vulkan dynamic-shape recompilation stalls.
pub const OCR_DET_INPUT_HW: (usize, usize) = (960, 960);
pub const OCR_REC_WIDTH_BUCKETS: [usize; 3] = [160, 320, 640];
pub const OCR_REC_HEIGHT: usize = 48;

/// Required minimum calibrated character probability on critical financial/date/ID tokens.
pub const CTC_CONFIDENCE_THRESHOLD: f32 = 0.94;
pub const DEFAULT_CALIBRATION_TEMPERATURE: f32 = 1.35;

#[derive(Debug, Error)]
pub enum OcrPipelineError {
    #[error("invalid ONNX runtime session config: {0}")]
    OrtConfig(String),
    #[error("missing local model pack artifact: {0}")]
    MissingModelPack(String),
    #[error("OCR model pack or ORT runtime not installed: {0}")]
    ModelPackNotInstalled(String),
    #[error("ONNX runtime error: {0}")]
    OrtRuntime(#[from] OrtRuntimeError),
    #[error("empty CTC logit timestep slice")]
    EmptyLogits,
}

/// Canonical `ort` SessionBuilder configuration enforcing `enable_memory_arena_shrinkage = "cpu:0"`
/// (`XNNPACK` / CPU) and platform EP metadata without bundling proprietary Google GMS binaries.
#[derive(Debug, Clone)]
pub struct OcrSessionConfig {
    pub arena_shrinkage_spec: &'static str,
    pub temperature: f32,
}

impl Default for OcrSessionConfig {
    fn default() -> Self {
        Self {
            arena_shrinkage_spec: "cpu:0",
            temperature: DEFAULT_CALIBRATION_TEMPERATURE,
        }
    }
}

impl OcrSessionConfig {
    /// Selects the smallest static width bucket `{160, 320, 640}` containing `raw_crop_width`.
    pub fn select_rec_width_bucket(raw_crop_width: usize) -> usize {
        for &b in &OCR_REC_WIDTH_BUCKETS {
            if raw_crop_width <= b {
                return b;
            }
        }
        640
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OcrCharBox {
    pub ch: char,
    pub x_start_px: f32,
    pub x_end_px: f32,
    pub calibrated_prob: f32,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OcrToken {
    pub text: String,
    pub char_offsets: [usize; 2],
    pub bbox_norm: [f32; 4],
    pub reading_order_id: u32,
    pub min_char_confidence: f32,
    pub glare_occluded: bool,
    pub finger_hazard: bool,
    pub perturbation_text_a: Option<String>,
    pub perturbation_text_b: Option<String>,
}

/// Applies numerically stable temperature-scaled softmax (`T > 1.0`) over raw CTC logits,
/// or temperature scaling (`p^(1/T)` normalized) when the ONNX head already outputs softmax probabilities.
pub fn softmax_temperature(logits: &[f32], temperature: f32) -> Vec<f32> {
    if logits.is_empty() {
        return Vec::new();
    }
    let t = temperature.max(1.0);

    // Detect post-softmax ONNX probability vectors (all in [0, 1], sum ≈ 1.0 on multi-class heads).
    let mut min_v = f32::INFINITY;
    let mut max_v = f32::NEG_INFINITY;
    let mut raw_sum = 0.0f32;
    for &v in logits {
        min_v = min_v.min(v);
        max_v = max_v.max(v);
        raw_sum += v;
    }
    if logits.len() > 16 && min_v >= -1e-5 && max_v <= 1.0 + 1e-5 && (raw_sum - 1.0).abs() <= 1e-2 {
        // Apply genuine calibrated temperature scaling `T > 1.0` (`AGENTS.md §4`) over competing
        // classes (`p >= 1e-4`), folding the sub-`1e-4` tail into one residual mass bucket `p_rem^(1/T)`
        // so 18,385-class CJK vocabularies neither suffer `K^(1 - 1/T)` tail blowup nor ignore tail uncertainty.
        const ACTIVE_SUPPORT_MIN_PROB: f32 = 1e-4;
        let inv_t = 1.0 / t;
        let mut active_sum = 0.0f32;
        let mut active_count = 0usize;
        for &p in logits {
            if p >= ACTIVE_SUPPORT_MIN_PROB {
                active_sum += p;
                active_count += 1;
            }
        }
        let mut scaled: Vec<f32> = if active_count > 0 {
            logits
                .iter()
                .map(|&p| {
                    if p >= ACTIVE_SUPPORT_MIN_PROB {
                        p.powf(inv_t)
                    } else {
                        0.0
                    }
                })
                .collect()
        } else {
            logits
                .iter()
                .map(|&p| if p > 0.0 { p.powf(inv_t) } else { 0.0 })
                .collect()
        };
        let residual_mass = (1.0 - active_sum).max(0.0);
        let residual_term = if active_count > 0 && residual_mass > 1e-9 {
            residual_mass.powf(inv_t)
        } else {
            0.0
        };
        let sum: f32 = (scaled.iter().sum::<f32>() + residual_term).max(1e-12);
        for p in &mut scaled {
            *p /= sum;
        }
        return scaled;
    }

    let scaled_max = logits
        .iter()
        .map(|&v| v / t)
        .fold(f32::NEG_INFINITY, f32::max);
    let mut exps: Vec<f32> = logits
        .iter()
        .map(|&v| ((v / t) - scaled_max).exp())
        .collect();
    let sum: f32 = exps.iter().sum::<f32>().max(1e-12);
    for p in &mut exps {
        *p /= sum;
    }
    exps
}

/// Pure visual CTC greedy prefix decoder (`blank_id = 0`, zero LM / dictionary auto-correction).
/// Collapses consecutive identical non-blank classes and returns decoded text + minimum calibrated char prob.
pub fn decode_ctc_greedy_calibrated(
    logits_t_by_c: &[&[f32]],
    alphabet: &[char],
    temperature: f32,
) -> Result<(String, Vec<OcrCharBox>, f32), OcrPipelineError> {
    if logits_t_by_c.is_empty() {
        return Err(OcrPipelineError::EmptyLogits);
    }
    let mut text = String::new();
    let mut boxes = Vec::new();
    let mut min_prob = 1.0f32;
    let mut prev_idx = 0usize;
    let total_t = logits_t_by_c.len() as f32;

    for (t_idx, step_logits) in logits_t_by_c.iter().enumerate() {
        let probs = softmax_temperature(step_logits, temperature);
        let (best_idx, &best_p) = probs
            .iter()
            .enumerate()
            .max_by(|(_, a), (_, b)| a.total_cmp(b))
            .ok_or(OcrPipelineError::EmptyLogits)?;

        if best_idx != 0
            && best_idx != prev_idx
            && let Some(&ch) = alphabet.get(best_idx - 1)
        {
            text.push(ch);
            min_prob = min_prob.min(best_p);
            boxes.push(OcrCharBox {
                ch,
                x_start_px: (t_idx as f32) / total_t,
                x_end_px: ((t_idx + 1) as f32) / total_t,
                calibrated_prob: best_p,
            });
        }
        prev_idx = best_idx;
    }

    if text.is_empty() {
        min_prob = 0.0;
    }
    Ok((text, boxes, min_prob))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TwoPerturbationResult {
    VerifiedConsensus,
    DisagreementNeedsReview,
}

/// Enforces two-perturbation (`+/-0.5 px` shift / `0.9x-1.0x` scale) CTC consensus on
/// un-witnessed critical tokens: rejects whenever perturbations disagree or conf < thresh.
pub fn evaluate_two_perturbation_consensus(
    primary_text: &str,
    perturb_a_text: &str,
    perturb_b_text: &str,
    min_char_conf: f32,
    required_conf: f32,
) -> TwoPerturbationResult {
    if !primary_text.is_empty()
        && primary_text == perturb_a_text
        && primary_text == perturb_b_text
        && min_char_conf >= required_conf
    {
        TwoPerturbationResult::VerifiedConsensus
    } else {
        TwoPerturbationResult::DisagreementNeedsReview
    }
}

/// Real `ort::Session` runner for `PP-OCRv5_mobile_rec` using static width buckets `{160, 320, 640}`,
/// temperature-scaled CTC decoding ($T > 1$, zero LM auto-correction), and two-perturbation consensus.
pub struct OcrRecSession {
    session: Session,
    run_options: RunOptions,
    alphabet: Vec<char>,
    config: OcrSessionConfig,
}

fn split_ocr_line_words(line: &str) -> Vec<&str> {
    let mut words = Vec::new();
    for raw in line.split_whitespace() {
        if let Some(colon) = raw.find(':') {
            let prefix = &raw[..colon];
            let suffix = &raw[colon + 1..];
            if !prefix.is_empty()
                && prefix.bytes().all(|b| b.is_ascii_alphabetic())
                && !suffix.is_empty()
                && suffix.as_bytes()[0].is_ascii_alphanumeric()
            {
                words.push(&raw[..=colon]);
                words.push(suffix);
                continue;
            }
        }
        words.push(raw);
    }
    words
}

impl OcrRecSession {
    pub fn load(
        cfg: &OrtRuntimeConfig,
        ocr_cfg: OcrSessionConfig,
        expected_model_sha256: Option<&Sha256Digest>,
        dict_relpath: Option<&str>,
    ) -> Result<Self, OcrPipelineError> {
        let session = load_verified_onnx_session_from_root(
            cfg,
            OnnxModelKind::PpOcrV5MobileRec,
            None,
            expected_model_sha256,
        )
        .map_err(map_ort_err)?;

        let models_root = cfg.models_root.as_deref().ok_or_else(|| {
            OcrPipelineError::ModelPackNotInstalled("MACRODOC_MODELS_DIR unset".to_owned())
        })?;
        let dict_rel = dict_relpath.unwrap_or("ppocrv5_keys.txt");
        let dict_path = resolve_verified_model_file(
            models_root,
            Some(&ModelPackKind::PpOcrV5Base),
            dict_rel,
            None,
        )
        .map_err(|e| OcrPipelineError::ModelPackNotInstalled(format!("{e}")))?;
        let alphabet = load_ctc_alphabet(&dict_path)?;
        let _ = init_ort_environment(cfg.dylib_path.as_deref()).map_err(map_ort_err)?;
        let run_options =
            make_arena_shrinkage_run_options(ocr_cfg.arena_shrinkage_spec).map_err(map_ort_err)?;

        Ok(Self {
            session,
            run_options,
            alphabet,
            config: ocr_cfg,
        })
    }

    fn run_single_crop_logits(
        &mut self,
        crop_rgb8: &[u8],
        crop_w: u32,
        crop_h: u32,
        shift_x_px: f32,
        scale_x: f32,
    ) -> Result<(String, Vec<OcrCharBox>, f32), OcrPipelineError> {
        let windows = plan_wide_crop_windows(crop_rgb8, crop_w, crop_h, scale_x);
        if windows.len() <= 1 {
            return self
                .run_single_bucket_crop_logits(crop_rgb8, crop_w, crop_h, shift_x_px, scale_x);
        }

        let cw = crop_w as usize;
        let ch = crop_h as usize;
        let mut combined_text = String::new();
        let mut combined_boxes = Vec::new();
        let mut min_conf = 1.0f32;

        for (x0, x1, preceded_by_word_space) in windows {
            let win_w = x1 - x0;
            let mut sub = Vec::with_capacity((win_w as usize) * ch * 3);
            for y in 0..ch {
                let row_start = (y * cw + x0 as usize) * 3;
                let row_end = (y * cw + x1 as usize) * 3;
                sub.extend_from_slice(&crop_rgb8[row_start..row_end]);
            }
            let (seg_text, seg_boxes, seg_min) =
                self.run_single_bucket_crop_logits(&sub, win_w, crop_h, shift_x_px, scale_x)?;
            let trimmed = seg_text.trim();
            if !trimmed.is_empty() {
                if !combined_text.is_empty() && preceded_by_word_space {
                    combined_text.push(' ');
                }
                combined_text.push_str(trimmed);
                min_conf = min_conf.min(seg_min);
                for b in seg_boxes {
                    combined_boxes.push(remap_window_char_box(b, x0, x1, crop_w));
                }
            }
        }
        if combined_text.is_empty() {
            min_conf = 0.0;
        }
        Ok((combined_text, combined_boxes, min_conf))
    }

    fn run_single_bucket_crop_logits(
        &mut self,
        crop_rgb8: &[u8],
        crop_w: u32,
        crop_h: u32,
        shift_x_px: f32,
        scale_x: f32,
    ) -> Result<(String, Vec<OcrCharBox>, f32), OcrPipelineError> {
        // Aspect-preserving scaling to height 48 px (`PP-OCRv5_mobile_rec`) inside static bucket {160, 320, 640}.
        let ratio = (crop_w as f32) / (crop_h.max(1) as f32);
        let scaled_w = ((OCR_REC_HEIGHT as f32) * ratio * scale_x)
            .round()
            .clamp(8.0, 640.0) as usize;
        let bucket_w = OcrSessionConfig::select_rec_width_bucket(scaled_w);
        let target_w = scaled_w.min(bucket_w);
        let resized = resize_rgb8_to_chw_f32(crop_rgb8, crop_w, crop_h, target_w, OCR_REC_HEIGHT);

        let mut padded = vec![0.0f32; 3 * OCR_REC_HEIGHT * bucket_w];
        let src_plane = OCR_REC_HEIGHT * target_w;
        let dst_plane = OCR_REC_HEIGHT * bucket_w;
        let shift_i = shift_x_px.round() as isize;
        // Convert RGB CHW -> BGR CHW normalized to [-1.0, 1.0] (matching `PP-OCRv5_mobile_rec`).
        for (dst_ch, src_ch) in [(0usize, 2usize), (1usize, 1usize), (2usize, 0usize)] {
            for y in 0..OCR_REC_HEIGHT {
                for x in 0..target_w {
                    let sx = (x as isize + shift_i).clamp(0, target_w as isize - 1) as usize;
                    let v = resized[src_ch * src_plane + y * target_w + sx];
                    padded[dst_ch * dst_plane + y * bucket_w + x] = v * 2.0 - 1.0;
                }
            }
        }

        let input = Tensor::<f32>::from_array(([1usize, 3, OCR_REC_HEIGHT, bucket_w], padded))
            .map_err(|e| OcrPipelineError::OrtConfig(format!("{e}")))?;
        let outputs = self
            .session
            .run_with_options(ort::inputs![input], &self.run_options)
            .map_err(|e| OcrPipelineError::OrtConfig(format!("{e}")))?;
        if outputs.len() == 0 {
            return Err(OcrPipelineError::EmptyLogits);
        }

        let (shape, logits_flat) = outputs[0]
            .try_extract_tensor::<f32>()
            .map_err(|e| OcrPipelineError::OrtConfig(format!("{e}")))?;
        let dims: &[i64] = shape;
        if dims.len() < 2 {
            return Err(OcrPipelineError::EmptyLogits);
        }
        let steps = dims[dims.len() - 2] as usize;
        let classes = dims[dims.len() - 1] as usize;
        if steps == 0 || classes == 0 || logits_flat.len() < steps * classes {
            return Err(OcrPipelineError::EmptyLogits);
        }
        let slices: Vec<&[f32]> = logits_flat[..steps * classes]
            .chunks_exact(classes)
            .collect();
        let (text, boxes, min_p) =
            decode_ctc_greedy_calibrated(&slices, &self.alphabet, self.config.temperature)?;
        Ok((text, boxes, min_p))
    }

    /// Recognizes a detected text line crop `(crop_rgb8, crop_w, crop_h)` and splits recognized
    /// multi-word lines into individual `OcrToken` entries with exact `char_offsets`, running the
    /// two perturbation passes lazily only when `primary_text` contains a candidate extraction token
    /// on candidate financial/ID lines, with normalized token boundary alignment and zero LM auto-correction.
    pub fn recognize_crop_tokens_with_perturbations(
        &mut self,
        crop_rgb8: &[u8],
        crop_w: u32,
        crop_h: u32,
        bbox_norm: [f32; 4],
        next_reading_order_id: &mut u32,
        char_offset_cursor: &mut usize,
    ) -> Result<Vec<OcrToken>, OcrPipelineError> {
        let (primary_text, char_boxes, min_char_confidence) =
            self.run_single_crop_logits(crop_rgb8, crop_w, crop_h, 0.0, 1.0)?;
        let need_perturb = line_has_candidate_extraction_token(&primary_text);
        let (perturb_a, perturb_b) = if need_perturb {
            let (pa, _, _) = self.run_single_crop_logits(crop_rgb8, crop_w, crop_h, 1.0, 1.0)?;
            let (pb, _, _) = self.run_single_crop_logits(crop_rgb8, crop_w, crop_h, 0.0, 0.95)?;
            (Some(pa), Some(pb))
        } else {
            (None, None)
        };

        let words = split_ocr_line_words(&primary_text);
        let pa_words = perturb_a
            .as_deref()
            .map(split_ocr_line_words)
            .unwrap_or_default();
        let pb_words = perturb_b
            .as_deref()
            .map(split_ocr_line_words)
            .unwrap_or_default();
        let total_chars = primary_text.len().max(1) as f32;
        let x0 = bbox_norm[0];
        let span_x = (bbox_norm[2] - bbox_norm[0]).max(0.0);

        let mut out = Vec::with_capacity(words.len());
        let mut local_cursor = 0usize;
        for (i, w) in words.iter().enumerate() {
            let rel_start = primary_text[local_cursor..]
                .find(w)
                .map(|p| local_cursor + p)
                .unwrap_or(local_cursor);
            let rel_end = rel_start + w.len();
            local_cursor = rel_end;

            let char_start = primary_text[..rel_start].chars().count();
            let char_end = (char_start + w.chars().count()).min(char_boxes.len());
            let tok_min_conf = if char_start < char_end {
                char_boxes[char_start..char_end]
                    .iter()
                    .map(|b| b.calibrated_prob)
                    .fold(1.0f32, f32::min)
            } else {
                min_char_confidence
            };

            let c0 = *char_offset_cursor;
            let c1 = c0 + w.len();
            *char_offset_cursor = c1 + 1;

            let frac0 = (rel_start as f32) / total_chars;
            let frac1 = (rel_end as f32) / total_chars;
            let mid_frac = 0.5 * (frac0 + frac1);
            let tok_bbox = [
                x0 + span_x * frac0,
                bbox_norm[1],
                x0 + span_x * frac1,
                bbox_norm[3],
            ];
            let ro = *next_reading_order_id;
            *next_reading_order_id += 1;

            let pt_a = perturb_a.as_deref().map(|pa_text| {
                align_perturbation_word(w, mid_frac, words.len(), pa_text, &pa_words, i).to_owned()
            });
            let pt_b = perturb_b.as_deref().map(|pb_text| {
                align_perturbation_word(w, mid_frac, words.len(), pb_text, &pb_words, i).to_owned()
            });

            out.push(OcrToken {
                text: (*w).to_owned(),
                char_offsets: [c0, c1],
                bbox_norm: tok_bbox,
                reading_order_id: ro,
                min_char_confidence: tok_min_conf,
                glare_occluded: false,
                finger_hazard: false,
                perturbation_text_a: pt_a,
                perturbation_text_b: pt_b,
            });
        }
        Ok(out)
    }
}

/// Returns `true` when an OCR line contains a digit, currency symbol, or long identifier
/// candidate that warrants two-perturbation consensus verification.
pub fn line_has_candidate_extraction_token(line: &str) -> bool {
    if line
        .chars()
        .any(|c| c.is_ascii_digit() || matches!(c, '$' | '€' | '£'))
    {
        return true;
    }
    split_ocr_line_words(line)
        .into_iter()
        .any(|w| w.len() >= 15 && w.chars().all(|c| c.is_ascii_alphanumeric()))
}

#[inline]
fn normalize_token_core(w: &str) -> &str {
    w.trim_matches(|c: char| matches!(c, ',' | ';' | ':' | '(' | ')'))
}

fn align_perturbation_word<'a>(
    primary_word: &str,
    primary_frac: f32,
    primary_count: usize,
    perturb_text: &'a str,
    perturb_words: &[&'a str],
    idx: usize,
) -> &'a str {
    if perturb_words.is_empty() {
        return "";
    }
    if perturb_words.len() == primary_count {
        return perturb_words.get(idx).copied().unwrap_or(perturb_text);
    }

    let p_core = normalize_token_core(primary_word);
    let total_len = perturb_text.len().max(1) as f32;
    let mut cursor = 0usize;
    let mut best_exact: Option<(f32, &'a str)> = None;
    let mut best_norm: Option<(f32, &'a str)> = None;
    let mut best_dist: Option<(f32, &'a str)> = None;

    for &pw in perturb_words {
        let start = perturb_text[cursor..]
            .find(pw)
            .map(|o| cursor + o)
            .unwrap_or(cursor);
        let end = start + pw.len();
        cursor = end;
        let frac = ((start + end) as f32 * 0.5) / total_len;
        let dist = (frac - primary_frac).abs();
        if dist <= 0.30 {
            if pw == primary_word && best_exact.is_none_or(|(bd, _)| dist < bd) {
                best_exact = Some((dist, pw));
            }
            if !p_core.is_empty()
                && normalize_token_core(pw) == p_core
                && best_norm.is_none_or(|(bd, _)| dist < bd)
            {
                best_norm = Some((dist, pw));
            }
        }
        let pw_core = normalize_token_core(pw);
        if !pw_core.is_empty() && best_dist.is_none_or(|(bd, _)| dist < bd) {
            best_dist = Some((dist, pw));
        }
    }

    best_exact
        .or(best_norm)
        .or(best_dist)
        .map(|(_, w)| w)
        .or_else(|| perturb_words.get(idx).copied())
        .unwrap_or("")
}

/// Remaps a window-normalized `[0.0, 1.0]` `OcrCharBox` into full-line `[0.0, 1.0]` coordinates.
fn remap_window_char_box(mut b: OcrCharBox, x0: u32, x1: u32, crop_w: u32) -> OcrCharBox {
    let denom = (crop_w.max(1)) as f32;
    let offset = (x0 as f32) / denom;
    let scale = (x1.saturating_sub(x0) as f32) / denom;
    b.x_start_px = (offset + b.x_start_px * scale).clamp(0.0, 1.0);
    b.x_end_px = (offset + b.x_end_px * scale).clamp(0.0, 1.0);
    b
}

/// Splits wide text lines whose aspect-scaled width exceeds the `640 px` static bucket
/// into horizontal windows `(x0, x1, preceded_by_word_space)` so full-width A4 lines are never
/// squashed 3x, inserting a space between windows ONLY when the split falls inside a genuine
/// multi-column whitespace gutter (never splitting an IBAN/URL/token with a spurious space).
fn plan_wide_crop_windows(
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
    let cw = crop_w as usize;
    let ch = crop_h as usize;

    let col_brightness = |cx: u32| -> u64 {
        let mut sum = 0u64;
        for y in 0..ch {
            let off = (y * cw + cx as usize) * 3;
            sum += u64::from(crop_rgb8[off])
                + u64::from(crop_rgb8[off + 1])
                + u64::from(crop_rgb8[off + 2]);
        }
        sum
    };

    // A genuine word space is a contiguous run of near-paper-bright columns (mean RGB >= 210)
    // at least `crop_h / 6` (min 3) columns wide; tighter cuts are inter-glyph fallbacks.
    let bright_col_thresh = (ch as u64) * 3 * 210;
    let min_word_space_cols = (crop_h / 6).max(3);

    let mut windows = Vec::new();
    let mut x = 0u32;
    let mut next_preceded_by_space = false;
    while x < crop_w {
        let hard_end = (x + max_win_w).min(crop_w);
        if hard_end >= crop_w {
            windows.push((x, crop_w, next_preceded_by_space));
            break;
        }
        // Prefer splitting at the brightest (whitespace) column in the trailing quarter of the window.
        let search_lo = x + (max_win_w * 3) / 4;
        let mut best_cx = hard_end.saturating_sub(1);
        let mut best_col_sum = 0u64;
        for cx in search_lo..=hard_end.saturating_sub(1) {
            let col_sum = col_brightness(cx);
            if col_sum >= best_col_sum {
                best_col_sum = col_sum;
                best_cx = cx;
            }
        }
        // Measure contiguous bright gutter width around `best_cx` to distinguish word space vs glyph gap.
        let mut is_word_space = false;
        if best_col_sum >= bright_col_thresh {
            let mut left = best_cx;
            while left > x && col_brightness(left - 1) >= bright_col_thresh {
                left -= 1;
            }
            let mut right = best_cx;
            while right + 1 < crop_w && col_brightness(right + 1) >= bright_col_thresh {
                right += 1;
            }
            is_word_space = (right - left + 1) >= min_word_space_cols;
        }
        let end = (best_cx + 1).min(crop_w).max(x + 1);
        windows.push((x, end, next_preceded_by_space));
        next_preceded_by_space = is_word_space;
        x = end;
    }
    windows
}

fn load_ctc_alphabet(path: &Path) -> Result<Vec<char>, OcrPipelineError> {
    let content = std::fs::read_to_string(path).map_err(|e| {
        OcrPipelineError::MissingModelPack(format!("CTC dictionary {}: {e}", path.display()))
    })?;
    let mut chars = Vec::new();
    for line in content.lines() {
        if let Some(ch) = line.chars().next() {
            chars.push(ch);
        }
    }
    if chars.is_empty() {
        return Err(OcrPipelineError::MissingModelPack(format!(
            "empty CTC dictionary at {}",
            path.display()
        )));
    }
    Ok(chars)
}

pub(super) fn map_ort_err(err: OrtRuntimeError) -> OcrPipelineError {
    match err {
        OrtRuntimeError::ModelPackNotInstalled(msg) => OcrPipelineError::ModelPackNotInstalled(msg),
        OrtRuntimeError::Pack(ModelPackError::ModelPackNotInstalled(msg)) => {
            OcrPipelineError::ModelPackNotInstalled(msg)
        }
        other => OcrPipelineError::OrtRuntime(other),
    }
}
