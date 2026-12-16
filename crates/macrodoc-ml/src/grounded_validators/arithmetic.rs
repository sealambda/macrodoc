// SPDX-License-Identifier: MPL-2.0

//! Strict minor-unit decimal money parsing (`parse_strict_minor_units`), single-equation
//! amount validation (`validate_amount_equation`), and whole-batch arithmetic witness solving.

use macrodoc_imaging::MinorUnitMoney;

use crate::ocr_pipeline::{
    CTC_CONFIDENCE_THRESHOLD, OcrToken, TwoPerturbationResult, evaluate_two_perturbation_consensus,
};

use super::{
    ExtractionStatus, GroundedExtraction, NormalizedFieldValue, PageOcrInput, make_needs_review,
    span_summary, validate_pointer_and_confidence,
};

fn strip_currency_affixes(raw: &str) -> &str {
    let mut s = raw.trim();
    for code in ["USD", "EUR", "GBP", "CHF"] {
        if let Some(rest) = s.strip_prefix(code)
            && (rest.is_empty() || !rest.as_bytes()[0].is_ascii_alphabetic())
        {
            s = rest.trim();
            break;
        }
    }
    for code in ["USD", "EUR", "GBP", "CHF"] {
        if let Some(rest) = s.strip_suffix(code)
            && (rest.is_empty() || !rest.as_bytes()[rest.len() - 1].is_ascii_alphabetic())
        {
            s = rest.trim();
            break;
        }
    }
    s
}

fn validate_grouped_digits(whole_raw: &str, sep: char) -> Option<String> {
    let mut groups = whole_raw.split(sep);
    let first = groups.next()?;
    if first.is_empty() || first.len() > 3 || !first.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let mut digits = String::with_capacity(whole_raw.len());
    digits.push_str(first);
    for g in groups {
        if g.len() != 3 || !g.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        digits.push_str(g);
    }
    Some(digits)
}

/// Strictly parses integer decimal money strings (`"$1,430.50"`, `"€1.430,50"`, `"178,50 EUR"`, `"-0.05"`)
/// with ZERO `O->0`/`S->5` coercion and strict thousands-separator validation (rejects malformed `"1,4,3.00"`).
pub fn parse_strict_minor_units(raw: &str, currency: [u8; 3], scale: u8) -> Option<MinorUnitMoney> {
    let mut s = strip_currency_affixes(raw);
    let mut neg = false;
    if let Some(rest) = s.strip_prefix('-') {
        neg = true;
        s = rest.trim();
    }
    s = s
        .trim_start_matches(['$', '€', '£'])
        .trim_end_matches(['$', '€', '£'])
        .trim();
    if !neg && let Some(rest) = s.strip_prefix('-') {
        neg = true;
        s = rest.trim();
    }
    if s.is_empty() {
        return None;
    }

    let last_dot = s.rfind('.');
    let last_comma = s.rfind(',');
    let (whole_str, frac_str): (String, Option<&str>) = match (last_dot, last_comma) {
        (Some(di), Some(ci)) => {
            if di > ci {
                let (w_raw, f_raw) = (&s[..di], &s[di + 1..]);
                if w_raw.contains('.') || f_raw.contains(',') || f_raw.contains('.') {
                    return None;
                }
                (validate_grouped_digits(w_raw, ',')?, Some(f_raw))
            } else {
                let (w_raw, f_raw) = (&s[..ci], &s[ci + 1..]);
                if w_raw.contains(',') || f_raw.contains('.') || f_raw.contains(',') {
                    return None;
                }
                (validate_grouped_digits(w_raw, '.')?, Some(f_raw))
            }
        }
        (Some(di), None) => {
            if s.matches('.').count() == 1 {
                let (w_raw, f_raw) = (&s[..di], &s[di + 1..]);
                if w_raw.is_empty() || !w_raw.bytes().all(|b| b.is_ascii_digit()) {
                    return None;
                }
                (w_raw.to_owned(), Some(f_raw))
            } else {
                (validate_grouped_digits(s, '.')?, None)
            }
        }
        (None, Some(ci)) => {
            if s.matches(',').count() == 1 {
                let (w_raw, f_raw) = (&s[..ci], &s[ci + 1..]);
                if w_raw.is_empty() || !w_raw.bytes().all(|b| b.is_ascii_digit()) {
                    return None;
                }
                if scale > 0
                    && f_raw.len() == scale as usize
                    && f_raw.bytes().all(|b| b.is_ascii_digit())
                {
                    (w_raw.to_owned(), Some(f_raw))
                } else {
                    (validate_grouped_digits(s, ',')?, None)
                }
            } else {
                (validate_grouped_digits(s, ',')?, None)
            }
        }
        (None, None) => {
            if !s.bytes().all(|b| b.is_ascii_digit()) {
                return None;
            }
            (s.to_owned(), None)
        }
    };

    let whole: i64 = whole_str.parse().ok()?;
    let factor = 10i64.checked_pow(u32::from(scale))?;
    let frac: i64 = match frac_str {
        None => 0,
        Some(f) => {
            if f.len() != scale as usize || !f.bytes().all(|b| b.is_ascii_digit()) {
                return None;
            }
            f.parse().ok()?
        }
    };
    let mag = whole.checked_mul(factor)?.checked_add(frac)?;
    let signed = if neg { mag.checked_neg()? } else { mag };
    MinorUnitMoney::new(signed, scale, currency).ok()
}

/// Optional corroborating minor-unit terms proving `subtotal + tax + tip - discount == total`.
#[derive(Debug, Clone, Copy, Default)]
pub struct AmountWitness {
    pub subtotal: Option<MinorUnitMoney>,
    pub tax: Option<MinorUnitMoney>,
    pub tip: Option<MinorUnitMoney>,
    pub discount: Option<MinorUnitMoney>,
}

/// Gate 3: Exact `int64` minor-unit equation witness (`|subtotal + tax + tip - discount - total| <= 1`).
pub fn validate_amount_equation(
    full_ocr_text: &str,
    tokens: &[OcrToken],
    total_span: [usize; 2],
    currency: [u8; 3],
    scale: u8,
    witness: AmountWitness,
    page_index: usize,
) -> GroundedExtraction {
    let (char_offsets, bbox_norm, raw_fallback, min_conf, hazard) =
        span_summary(tokens, total_span);
    let has_witness = witness.subtotal.is_some();

    if let Err(reason) =
        validate_pointer_and_confidence(full_ocr_text, tokens, total_span, has_witness, 0.94)
    {
        let mut ex = make_needs_review(
            "total_amount",
            total_span,
            char_offsets,
            page_index,
            bbox_norm,
            raw_fallback,
            reason,
        );
        ex.min_char_ocr_confidence = min_conf;
        ex.glare_or_crease_hazard = hazard;
        return ex;
    }

    let Some([c0, c1]) = char_offsets else {
        let mut ex = make_needs_review(
            "total_amount",
            total_span,
            None,
            page_index,
            bbox_norm,
            String::new(),
            "missing_char_offsets".into(),
        );
        ex.min_char_ocr_confidence = min_conf;
        ex.glare_or_crease_hazard = hazard;
        return ex;
    };
    let verbatim = full_ocr_text[c0..c1].to_owned();

    let Some(total) = parse_strict_minor_units(&verbatim, currency, scale) else {
        let mut ex = make_needs_review(
            "total_amount",
            total_span,
            Some([c0, c1]),
            page_index,
            bbox_norm,
            verbatim,
            "non_numeric_or_coercion_rejected".into(),
        );
        ex.min_char_ocr_confidence = min_conf;
        return ex;
    };

    if let Some(sub) = witness.subtotal {
        let Ok(zero) = MinorUnitMoney::new(0, scale, currency) else {
            let mut ex = make_needs_review(
                "total_amount",
                total_span,
                Some([c0, c1]),
                page_index,
                bbox_norm,
                verbatim,
                "invalid_currency_or_scale".into(),
            );
            ex.min_char_ocr_confidence = min_conf;
            return ex;
        };
        let expected = sub
            .checked_add(witness.tax.unwrap_or(zero))
            .and_then(|v| v.checked_add(witness.tip.unwrap_or(zero)))
            .and_then(|v| v.checked_sub(witness.discount.unwrap_or(zero)));

        if let Ok(exp) = expected
            && exp.matches_within_tolerance(total, 0).unwrap_or(false)
        {
            return GroundedExtraction {
                field: "total_amount".into(),
                status: ExtractionStatus::Verified,
                token_span: Some(total_span),
                char_offsets: Some([c0, c1]),
                page_index,
                bbox_norm,
                verbatim_ocr_text: verbatim,
                min_char_ocr_confidence: min_conf,
                glare_or_crease_hazard: false,
                normalized_value: Some(NormalizedFieldValue::Money {
                    amount_minor_units: total.amount_minor_units,
                    decimal_scale: total.decimal_scale,
                    currency: total.currency_str().to_owned(),
                }),
                validator_proof: format!(
                    "subtotal({})+tax-disc == total({}); exact_match=true",
                    sub.amount_minor_units, total.amount_minor_units
                ),
            };
        }
        return GroundedExtraction {
            field: "total_amount".into(),
            status: ExtractionStatus::NeedsReview,
            token_span: Some(total_span),
            char_offsets: Some([c0, c1]),
            page_index,
            bbox_norm,
            verbatim_ocr_text: verbatim,
            min_char_ocr_confidence: min_conf,
            glare_or_crease_hazard: false,
            normalized_value: None,
            validator_proof: "arithmetic_witness_mismatch".into(),
        };
    }

    // Un-witnessed single total (already passed Gate 2 two-perturbation consensus above)
    GroundedExtraction {
        field: "total_amount".into(),
        status: ExtractionStatus::Verified,
        token_span: Some(total_span),
        char_offsets: Some([c0, c1]),
        page_index,
        bbox_norm,
        verbatim_ocr_text: verbatim,
        min_char_ocr_confidence: min_conf,
        glare_or_crease_hazard: false,
        normalized_value: Some(NormalizedFieldValue::Money {
            amount_minor_units: total.amount_minor_units,
            decimal_scale: total.decimal_scale,
            currency: total.currency_str().to_owned(),
        }),
        validator_proof: "TWO_PERTURBATION_CTC_CONSENSUS".into(),
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum MoneyRole {
    Total,
    Subtotal,
    VatOrTax,
    Tip,
    Discount,
    Payment,
    Tendered,
    Change,
    LineItem,
}

#[derive(Debug, Clone)]
pub(super) struct BatchMoneyCandidate {
    pub(super) page_index: usize,
    pub(super) token_idx: usize,
    pub(super) money: MinorUnitMoney,
    pub(super) role: MoneyRole,
    pub(super) field_name: &'static str,
    pub(super) char_offsets: [usize; 2],
    pub(super) bbox_norm: [f32; 4],
    pub(super) verbatim: String,
    pub(super) min_conf: f32,
    pub(super) hazard: bool,
    pub(super) two_perturb_ok: bool,
}

pub(super) fn token_currency_code(raw: &str) -> Option<[u8; 3]> {
    let t = raw.trim();
    if t.contains('€') {
        return Some(*b"EUR");
    }
    if t.contains('£') {
        return Some(*b"GBP");
    }
    if t.contains('$') {
        return Some(*b"USD");
    }
    match t
        .trim_matches(|c: char| !c.is_ascii_alphabetic())
        .to_ascii_uppercase()
        .as_str()
    {
        "EUR" => Some(*b"EUR"),
        "GBP" => Some(*b"GBP"),
        "USD" => Some(*b"USD"),
        "CHF" => Some(*b"CHF"),
        _ => None,
    }
}

pub(super) fn infer_batch_currency(
    pages: &[PageOcrInput<'_>],
    default_currency: [u8; 3],
) -> [u8; 3] {
    let mut found: Option<[u8; 3]> = None;
    for page in pages {
        for tok in page.tokens {
            if let Some(c) = token_currency_code(&tok.text) {
                match found {
                    None => found = Some(c),
                    Some(prev) if prev != c => return default_currency,
                    _ => {}
                }
            }
        }
    }
    found.unwrap_or(default_currency)
}

pub(super) fn preceding_label_words_upper(
    tokens: &[OcrToken],
    idx: usize,
    currency: [u8; 3],
    scale: u8,
) -> Vec<String> {
    let mut words = Vec::new();
    let start = idx.saturating_sub(6);
    for t in tokens[start..idx].iter().rev() {
        let cleaned = t.text.trim().trim_end_matches([',', ';']);
        if parse_strict_minor_units(cleaned, currency, scale).is_some()
            && (cleaned.contains('.') || cleaned.contains(','))
        {
            break;
        }
        let w = t
            .text
            .trim()
            .trim_matches(|c: char| !c.is_ascii_alphanumeric() && c != '-')
            .to_ascii_uppercase();
        if !w.is_empty() {
            words.push(w);
        }
    }
    words
}

pub(super) fn classify_money_role_and_field(
    tokens: &[OcrToken],
    idx: usize,
    currency: [u8; 3],
    scale: u8,
) -> (MoneyRole, &'static str) {
    // Reverse order: nearest keyword before the money token wins.
    let rev_words = preceding_label_words_upper(tokens, idx, currency, scale);
    for pair in rev_words.windows(2) {
        match (pair[1].as_str(), pair[0].as_str()) {
            ("DECLARED", "VALUE") => return (MoneyRole::Total, "declared_value"),
            ("CASH", "GIVEN") => return (MoneyRole::Tendered, "tendered_amount"),
            ("BALANCE", "DUE") | ("AMOUNT", "DUE") => return (MoneyRole::Total, "total_amount"),
            _ => {}
        }
    }
    for w in &rev_words {
        match w.as_str() {
            "SETTLEMENT" => return (MoneyRole::Total, "settlement_sum"),
            "SUBTOTAL" | "SUB-TOTAL" | "TAXABLE" | "NET" => {
                return (MoneyRole::Subtotal, "subtotal_amount");
            }
            "CHANGE" => return (MoneyRole::Change, "change_amount"),
            "TENDERED" => return (MoneyRole::Tendered, "tendered_amount"),
            "VAT" | "TAX" | "IVA" | "MWST" | "GST" => return (MoneyRole::VatOrTax, "tax_amount"),
            "TIP" | "GRATUITY" => return (MoneyRole::Tip, "tip_amount"),
            "DISCOUNT" | "REBATE" => return (MoneyRole::Discount, "discount_amount"),
            "PAYMENT" | "PAID" | "SETTLED" => return (MoneyRole::Payment, "payment_amount"),
            "TOTAL" | "PAYABLE" => return (MoneyRole::Total, "total_amount"),
            _ => {}
        }
    }
    (MoneyRole::LineItem, "line_amount")
}

pub(super) fn two_perturbation_agrees(tok: &OcrToken) -> bool {
    let pa = tok.perturbation_text_a.as_deref().unwrap_or("");
    let pb = tok.perturbation_text_b.as_deref().unwrap_or("");
    evaluate_two_perturbation_consensus(&tok.text, pa, pb, tok.min_char_confidence, 0.94)
        == TwoPerturbationResult::VerifiedConsensus
}

fn find_total_arithmetic_witness(
    cand: &BatchMoneyCandidate,
    money_candidates: &[BatchMoneyCandidate],
) -> Option<String> {
    let cur = cand.money.currency_code;
    let cur_scale = cand.money.decimal_scale;
    let zero_money = MinorUnitMoney {
        amount_minor_units: 0,
        decimal_scale: cur_scale,
        currency_code: cur,
    };
    let same_cur = |other: &&BatchMoneyCandidate| {
        other.money.currency_code == cur && other.money.decimal_scale == cur_scale && !other.hazard
    };

    // Witness 1: `base + VAT (+ tip - discount) == total`
    let tip = money_candidates
        .iter()
        .find(|c| c.role == MoneyRole::Tip && same_cur(c))
        .map_or(zero_money, |c| c.money);
    let disc = money_candidates
        .iter()
        .find(|c| c.role == MoneyRole::Discount && same_cur(c))
        .map_or(zero_money, |c| c.money);
    for sub in money_candidates
        .iter()
        .filter(|c| c.role == MoneyRole::Subtotal && same_cur(c))
    {
        for vat in money_candidates
            .iter()
            .filter(|c| c.role == MoneyRole::VatOrTax && same_cur(c))
        {
            let matched = sub
                .money
                .checked_add(vat.money)
                .and_then(|v| v.checked_add(tip))
                .and_then(|v| v.checked_sub(disc))
                .is_ok_and(|s| s.matches_within_tolerance(cand.money, 1).unwrap_or(false));
            if matched {
                return Some(format!(
                    "BASE_PLUS_VAT_EQUALS_TOTAL:{}+{}=={}",
                    sub.money.amount_minor_units,
                    vat.money.amount_minor_units,
                    cand.money.amount_minor_units
                ));
            }
        }
    }

    // Witness 2: `sum(line_items) == total` (same currency across all batch pages)
    let line_items: Vec<&BatchMoneyCandidate> = money_candidates
        .iter()
        .filter(|c| c.role == MoneyRole::LineItem && same_cur(c))
        .collect();
    if !line_items.is_empty()
        && let Some(line_sum) = line_items
            .iter()
            .try_fold(zero_money, |acc, item| acc.checked_add(item.money).ok())
        && line_sum
            .matches_within_tolerance(cand.money, 1)
            .unwrap_or(false)
    {
        return Some(format!(
            "SUM_LINES_EQUALS_TOTAL:n={},sum={}=={}",
            line_items.len(),
            line_sum.amount_minor_units,
            cand.money.amount_minor_units
        ));
    }

    // Witness 3: `total == payment`
    if let Some(pay) = money_candidates.iter().find(|c| {
        c.role == MoneyRole::Payment
            && same_cur(c)
            && c.money
                .matches_within_tolerance(cand.money, 1)
                .unwrap_or(false)
    }) {
        return Some(format!(
            "TOTAL_EQUALS_PAYMENT:{}=={}",
            cand.money.amount_minor_units, pay.money.amount_minor_units
        ));
    }

    // Witness 4: `tendered - change == total`
    for tend in money_candidates
        .iter()
        .filter(|c| c.role == MoneyRole::Tendered && same_cur(c))
    {
        for chg in money_candidates
            .iter()
            .filter(|c| c.role == MoneyRole::Change && same_cur(c))
        {
            let matched = tend.money.checked_sub(chg.money).is_ok_and(|net| {
                net.amount_minor_units >= 0
                    && net.matches_within_tolerance(cand.money, 1).unwrap_or(false)
            });
            if matched {
                return Some(format!(
                    "TENDERED_MINUS_CHANGE_EQUALS_TOTAL:{}-{}=={}",
                    tend.money.amount_minor_units,
                    chg.money.amount_minor_units,
                    cand.money.amount_minor_units
                ));
            }
        }
    }
    None
}

pub(super) fn evaluate_batch_total_candidate(
    cand: &BatchMoneyCandidate,
    money_candidates: &[BatchMoneyCandidate],
) -> GroundedExtraction {
    let cur = cand.money.currency_code;
    let cur_scale = cand.money.decimal_scale;
    let same_cur = |other: &BatchMoneyCandidate| {
        other.money.currency_code == cur && other.money.decimal_scale == cur_scale && !other.hazard
    };
    let witness_proof = find_total_arithmetic_witness(cand, money_candidates);
    let explicit_contradiction = witness_proof.is_none()
        && money_candidates.iter().any(|sub| {
            sub.role == MoneyRole::Subtotal
                && same_cur(sub)
                && money_candidates
                    .iter()
                    .any(|vat| vat.role == MoneyRole::VatOrTax && same_cur(vat))
        });

    let make_money_val = || NormalizedFieldValue::Money {
        amount_minor_units: cand.money.amount_minor_units,
        decimal_scale: cand.money.decimal_scale,
        currency: cand.money.currency_str().to_owned(),
    };

    let (status, norm, proof) = if cand.hazard {
        (
            ExtractionStatus::NeedsReview,
            None,
            "glare_or_finger_hazard".to_owned(),
        )
    } else if let Some(wp) = witness_proof
        && cand.min_conf >= CTC_CONFIDENCE_THRESHOLD
    {
        (ExtractionStatus::Verified, Some(make_money_val()), wp)
    } else if explicit_contradiction {
        (
            ExtractionStatus::NeedsReview,
            None,
            "arithmetic_witness_mismatch".to_owned(),
        )
    } else if cand.min_conf >= CTC_CONFIDENCE_THRESHOLD && cand.two_perturb_ok {
        (
            ExtractionStatus::Verified,
            Some(make_money_val()),
            "TWO_PERTURBATION_CTC_CONSENSUS".to_owned(),
        )
    } else {
        (
            ExtractionStatus::CandidatePrefill,
            Some(make_money_val()),
            "UNVERIFIED_KEYWORD_PREFILL".to_owned(),
        )
    };

    GroundedExtraction {
        field: cand.field_name.to_owned(),
        status,
        token_span: Some([cand.token_idx, cand.token_idx]),
        char_offsets: Some(cand.char_offsets),
        page_index: cand.page_index,
        bbox_norm: cand.bbox_norm,
        verbatim_ocr_text: cand.verbatim.clone(),
        min_char_ocr_confidence: cand.min_conf,
        glare_or_crease_hazard: cand.hazard,
        normalized_value: norm,
        validator_proof: proof,
    }
}
