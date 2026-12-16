// SPDX-License-Identifier: MPL-2.0

//! Five-gate deterministic `GroundedExtraction` anti-hallucination validators.
//!
//! Zero `O->0` / `S->5` character coercion. Every field must either point to an exact OCR slice
//! and pass optical/mathematical validation (`Verified`), emit an explicit unverified UI prefill
//! when anchored by a keyword (`CandidatePrefill`), or fail closed with `null` (`NeedsReview`).

mod arithmetic;
mod check_digits;
#[cfg(test)]
mod tests;

use serde::{Deserialize, Serialize};

use crate::barcode_gate::DecodedBarcode;
use crate::ocr_pipeline::{
    CTC_CONFIDENCE_THRESHOLD, OcrToken, TwoPerturbationResult, evaluate_two_perturbation_consensus,
};

pub use arithmetic::{AmountWitness, parse_strict_minor_units, validate_amount_equation};
pub use check_digits::{
    extract_barcode_field, validate_check_digit_iban, validate_check_digit_luhn,
    validate_date_token, validate_gs1_mod10, validate_mrz_icao9303,
};

use arithmetic::{
    BatchMoneyCandidate, MoneyRole, classify_money_role_and_field, evaluate_batch_total_candidate,
    infer_batch_currency, preceding_label_words_upper, token_currency_code,
    two_perturbation_agrees,
};
use check_digits::{try_extract_date_field, try_extract_iban_field};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum ExtractionStatus {
    Verified,
    CandidatePrefill,
    NeedsReview,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum NormalizedFieldValue {
    Money {
        amount_minor_units: i64,
        decimal_scale: u8,
        currency: String,
    },
    IsoDate(String),
    Identifier(String),
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct GroundedExtraction {
    pub field: String,
    pub status: ExtractionStatus,
    pub token_span: Option<[usize; 2]>,
    pub char_offsets: Option<[usize; 2]>,
    pub page_index: usize,
    pub bbox_norm: [f32; 4],
    pub verbatim_ocr_text: String,
    pub min_char_ocr_confidence: f32,
    pub glare_or_crease_hazard: bool,
    pub normalized_value: Option<NormalizedFieldValue>,
    pub validator_proof: String,
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum TokenSpanError {
    #[error("token_span [{0}, {1}] out of bounds for {2} OCR token(s)")]
    OutOfBounds(usize, usize, usize),
    #[error("char offsets [{0}, {1}] invalid for OCR text len {2}")]
    InvalidCharOffsets(usize, usize, usize),
}

/// Per-page OCR + barcode input supplied to `extract_batch_grounded_fields`.
#[derive(Debug, Clone, Copy)]
pub struct PageOcrInput<'a> {
    pub page_index: usize,
    pub full_ocr_text: &'a str,
    pub tokens: &'a [OcrToken],
    pub decoded_barcode: Option<&'a DecodedBarcode>,
}

/// Gate 1 + Gate 2: Exact substring pointer, calibrated confidence `>= 0.94`, hazard flags,
/// plus two-perturbation consensus when `has_arithmetic_or_checksum_witness == false`.
pub fn validate_pointer_and_confidence(
    full_ocr_text: &str,
    tokens: &[OcrToken],
    span: [usize; 2],
    has_arithmetic_or_checksum_witness: bool,
    min_conf_threshold: f32,
) -> Result<(), String> {
    let [t0, t1] = span;
    if t0 > t1 || t1 >= tokens.len() {
        return Err("token_span out of bounds".into());
    }
    let first = &tokens[t0];
    let last = &tokens[t1];
    let c0 = first.char_offsets[0];
    let c1 = last.char_offsets[1];
    if c0 > c1
        || c1 > full_ocr_text.len()
        || !full_ocr_text.is_char_boundary(c0)
        || !full_ocr_text.is_char_boundary(c1)
    {
        return Err("char_offsets invalid".into());
    }
    let slice = &full_ocr_text[c0..c1];

    for tok in &tokens[t0..=t1] {
        if tok.glare_occluded || tok.finger_hazard {
            return Err("glare_or_finger_hazard".into());
        }
        if tok.min_char_confidence < min_conf_threshold {
            return Err(format!(
                "calibrated confidence {:.3} < {:.3}",
                tok.min_char_confidence, min_conf_threshold
            ));
        }
        if !has_arithmetic_or_checksum_witness {
            let pa = tok.perturbation_text_a.as_deref().unwrap_or("");
            let pb = tok.perturbation_text_b.as_deref().unwrap_or("");
            if evaluate_two_perturbation_consensus(
                &tok.text,
                pa,
                pb,
                tok.min_char_confidence,
                min_conf_threshold,
            ) != TwoPerturbationResult::VerifiedConsensus
            {
                return Err(format!(
                    "two-perturbation consensus mismatch on unwitnessed token '{}'",
                    tok.text
                ));
            }
        }
    }

    if slice.is_empty() {
        return Err("empty OCR slice".into());
    }
    Ok(())
}

/// Strictly validates that `span = [t0, t1]` resolves to a valid byte-bounded slice in `full_ocr_text`
/// and returns `(char_offsets, slice, min_char_confidence)`.
pub fn validate_token_span_slice<'a>(
    full_ocr_text: &'a str,
    tokens: &[OcrToken],
    span: [usize; 2],
) -> Result<([usize; 2], &'a str, f32), TokenSpanError> {
    let [t0, t1] = span;
    if t0 > t1 || t1 >= tokens.len() {
        return Err(TokenSpanError::OutOfBounds(t0, t1, tokens.len()));
    }
    let c0 = tokens[t0].char_offsets[0];
    let c1 = tokens[t1].char_offsets[1];
    if c0 > c1
        || c1 > full_ocr_text.len()
        || !full_ocr_text.is_char_boundary(c0)
        || !full_ocr_text.is_char_boundary(c1)
    {
        return Err(TokenSpanError::InvalidCharOffsets(
            c0,
            c1,
            full_ocr_text.len(),
        ));
    }
    let mut min_conf = 1.0f32;
    for tok in &tokens[t0..=t1] {
        min_conf = min_conf.min(tok.min_char_confidence);
    }
    Ok(([c0, c1], &full_ocr_text[c0..c1], min_conf))
}

pub(super) fn span_summary(
    tokens: &[OcrToken],
    span: [usize; 2],
) -> (Option<[usize; 2]>, [f32; 4], String, f32, bool) {
    let [t0, t1] = span;
    if t0 > t1 || t1 >= tokens.len() {
        return (None, [0.0; 4], String::new(), 0.0, false);
    }
    let slice = &tokens[t0..=t1];
    let char_offsets = Some([
        slice[0].char_offsets[0],
        slice[slice.len() - 1].char_offsets[1],
    ]);
    let mut bbox = slice[0].bbox_norm;
    let mut min_conf = f32::INFINITY;
    let mut hazard = false;
    let mut joined = String::new();
    for (idx, tok) in slice.iter().enumerate() {
        if idx > 0 {
            joined.push(' ');
        }
        joined.push_str(&tok.text);
        bbox[0] = bbox[0].min(tok.bbox_norm[0]);
        bbox[1] = bbox[1].min(tok.bbox_norm[1]);
        bbox[2] = bbox[2].max(tok.bbox_norm[2]);
        bbox[3] = bbox[3].max(tok.bbox_norm[3]);
        min_conf = min_conf.min(tok.min_char_confidence);
        hazard |= tok.glare_occluded || tok.finger_hazard;
    }
    if !min_conf.is_finite() {
        min_conf = 0.0;
    }
    (char_offsets, bbox, joined, min_conf, hazard)
}

pub(super) fn make_needs_review(
    field: &str,
    span: [usize; 2],
    char_offsets: Option<[usize; 2]>,
    page_index: usize,
    bbox_norm: [f32; 4],
    verbatim: String,
    proof: String,
) -> GroundedExtraction {
    GroundedExtraction {
        field: field.into(),
        status: ExtractionStatus::NeedsReview,
        token_span: Some(span),
        char_offsets,
        page_index,
        bbox_norm,
        verbatim_ocr_text: verbatim,
        min_char_ocr_confidence: 0.0,
        glare_or_crease_hazard: false,
        normalized_value: None,
        validator_proof: proof,
    }
}

/// Runs deterministic anti-hallucination validators across an entire scanned batch:
/// verifies multi-page arithmetic witnesses (`sum(lines)==total`, `base+VAT==total`,
/// `total==payment`, `tendered-change==total`), check digits (`IBAN`, `Luhn`, `GS1`, `rxing`),
/// Gregorian dates, and emits `CandidatePrefill` on keyword-anchored unverified fields without
/// glare/finger hazards or witness contradictions.
pub fn extract_batch_grounded_fields(
    pages: &[PageOcrInput<'_>],
    default_currency: [u8; 3],
    scale: u8,
    locale_hint_dmy: Option<bool>,
) -> Vec<GroundedExtraction> {
    let mut out = Vec::new();
    let batch_currency = infer_batch_currency(pages, default_currency);
    let mut money_candidates: Vec<BatchMoneyCandidate> = Vec::new();

    for page in pages {
        if let Some(bc) = page.decoded_barcode
            && !bc.raw_payload.trim().is_empty()
        {
            out.push(extract_barcode_field(bc, page.page_index));
        }

        let tokens = page.tokens;
        let full_text = page.full_ocr_text;
        let mut skip_until_idx: usize = 0;
        for (idx, tok) in tokens.iter().enumerate() {
            if idx < skip_until_idx {
                continue;
            }
            let s = tok.text.trim();
            if s.is_empty() {
                continue;
            }
            let hazard = tok.glare_occluded || tok.finger_hazard;
            let label_words = preceding_label_words_upper(tokens, idx, batch_currency, scale);

            if let Some(date_ex) = try_extract_date_field(page, idx, &label_words, locale_hint_dmy)
            {
                out.push(date_ex);
                continue;
            }
            if let Some((iban_ex, end_idx)) = try_extract_iban_field(page, idx) {
                out.push(iban_ex);
                skip_until_idx = end_idx + 1;
                continue;
            }

            if (12..=19).contains(&s.len())
                && s.bytes().all(|b| b.is_ascii_digit())
                && validate_pointer_and_confidence(
                    full_text,
                    tokens,
                    [idx, idx],
                    true,
                    CTC_CONFIDENCE_THRESHOLD,
                )
                .is_ok()
                && validate_check_digit_luhn(s)
            {
                out.push(GroundedExtraction {
                    field: "luhn_number".to_owned(),
                    status: ExtractionStatus::Verified,
                    token_span: Some([idx, idx]),
                    char_offsets: Some(tok.char_offsets),
                    page_index: page.page_index,
                    bbox_norm: tok.bbox_norm,
                    verbatim_ocr_text: s.to_owned(),
                    min_char_ocr_confidence: tok.min_char_confidence,
                    glare_or_crease_hazard: hazard,
                    normalized_value: Some(NormalizedFieldValue::Identifier(s.to_owned())),
                    validator_proof: "LUHN_MOD10".to_owned(),
                });
                continue;
            }

            let cleaned_money = s.trim_end_matches([',', ';']);
            let tok_currency = token_currency_code(cleaned_money)
                .or_else(|| {
                    tokens
                        .get(idx + 1)
                        .and_then(|t| token_currency_code(&t.text))
                })
                .or_else(|| {
                    idx.checked_sub(1)
                        .and_then(|pi| token_currency_code(&tokens[pi].text))
                })
                .unwrap_or(batch_currency);
            let (role, field_name) =
                classify_money_role_and_field(tokens, idx, tok_currency, scale);
            let has_decimal = cleaned_money.contains('.') || cleaned_money.contains(',');
            if (has_decimal || role != MoneyRole::LineItem)
                && let Some(money) = parse_strict_minor_units(cleaned_money, tok_currency, scale)
                && let Ok((offsets, _, min_conf)) =
                    validate_token_span_slice(full_text, tokens, [idx, idx])
            {
                money_candidates.push(BatchMoneyCandidate {
                    page_index: page.page_index,
                    token_idx: idx,
                    money,
                    role,
                    field_name,
                    char_offsets: offsets,
                    bbox_norm: tok.bbox_norm,
                    verbatim: cleaned_money.to_owned(),
                    min_conf,
                    hazard,
                    two_perturb_ok: two_perturbation_agrees(tok),
                });
            }
        }
    }

    for cand in money_candidates
        .iter()
        .filter(|c| c.role == MoneyRole::Total)
    {
        out.push(evaluate_batch_total_candidate(cand, &money_candidates));
    }

    out
}
