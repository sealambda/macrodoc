// SPDX-License-Identifier: MPL-2.0

//! Check-digit (`ISO 13616` IBAN, `Luhn`, `GS1 Mod-10`, `ICAO 9303` MRZ), Gregorian calendar date,
//! and consensus barcode grounded field validators.

use crate::barcode_gate::DecodedBarcode;
use crate::ocr_pipeline::{CTC_CONFIDENCE_THRESHOLD, OcrToken};

use super::{
    ExtractionStatus, GroundedExtraction, NormalizedFieldValue, PageOcrInput, make_needs_review,
    span_summary, validate_pointer_and_confidence, validate_token_span_slice,
};

fn is_valid_gregorian(y: i32, m: u32, d: u32) -> bool {
    if !(1900..=2100).contains(&y) || !(1..=12).contains(&m) || d == 0 {
        return false;
    }
    let leap = (y % 4 == 0 && y % 100 != 0) || (y % 400 == 0);
    let mdays = match m {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 => {
            if leap {
                29
            } else {
                28
            }
        }
        _ => return false,
    };
    d <= mdays
}

fn split_day_month_year_4(s: &str) -> Option<(u32, u32, i32, bool)> {
    for (sep, is_dot) in [('/', false), ('.', true)] {
        let mut parts = s.split(sep);
        let (Some(p0), Some(p1), Some(p2), None) =
            (parts.next(), parts.next(), parts.next(), parts.next())
        else {
            continue;
        };
        if p2.len() == 4
            && (1..=2).contains(&p0.len())
            && (1..=2).contains(&p1.len())
            && let (Ok(a), Ok(b), Ok(y)) = (p0.parse::<u32>(), p1.parse::<u32>(), p2.parse::<i32>())
        {
            return Some((a, b, y, is_dot));
        }
    }
    None
}

fn parse_unambiguous_or_hinted_iso_date(s: &str, locale_hint_dmy: Option<bool>) -> Option<String> {
    let mut dash = s.split('-');
    if let (Some(y_s), Some(m_s), Some(d_s), None) =
        (dash.next(), dash.next(), dash.next(), dash.next())
        && y_s.len() == 4
        && let (Ok(y), Ok(m), Ok(d)) = (y_s.parse::<i32>(), m_s.parse::<u32>(), d_s.parse::<u32>())
        && is_valid_gregorian(y, m, d)
    {
        return Some(format!("{y:04}-{m:02}-{d:02}"));
    }
    if let Some((a, b, y, _)) = split_day_month_year_4(s) {
        let dmy_ok = is_valid_gregorian(y, b, a);
        let mdy_ok = is_valid_gregorian(y, a, b);
        if dmy_ok && mdy_ok && a != b {
            return match locale_hint_dmy {
                Some(true) => Some(format!("{y:04}-{b:02}-{a:02}")),
                Some(false) => Some(format!("{y:04}-{a:02}-{b:02}")),
                None => None,
            };
        } else if dmy_ok {
            return Some(format!("{y:04}-{b:02}-{a:02}"));
        } else if mdy_ok {
            return Some(format!("{y:04}-{a:02}-{b:02}"));
        }
    }
    None
}

/// Gate 4: Gregorian calendar + slash-ambiguous `DMY`/`MDY` detector (`04/05/2026` emits `NeedsReview` + `null`
/// unless `locale_hint_dmy` resolves ambiguity explicitly).
pub fn validate_date_token(
    full_ocr_text: &str,
    tokens: &[OcrToken],
    span: [usize; 2],
    locale_hint_dmy: Option<bool>,
    page_index: usize,
) -> GroundedExtraction {
    let (char_offsets, bbox_norm, raw_fallback, min_conf, hazard) = span_summary(tokens, span);
    if let Err(reason) = validate_pointer_and_confidence(full_ocr_text, tokens, span, false, 0.94) {
        let mut ex = make_needs_review(
            "invoice_date",
            span,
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
            "invoice_date",
            span,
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
    let verbatim = full_ocr_text[c0..c1].trim();
    let make_verified = |iso: String, proof: &'static str| GroundedExtraction {
        field: "invoice_date".into(),
        status: ExtractionStatus::Verified,
        token_span: Some(span),
        char_offsets: Some([c0, c1]),
        page_index,
        bbox_norm,
        verbatim_ocr_text: verbatim.to_owned(),
        min_char_ocr_confidence: min_conf,
        glare_or_crease_hazard: false,
        normalized_value: Some(NormalizedFieldValue::IsoDate { value: iso }),
        validator_proof: proof.into(),
    };

    // 1. ISO-8601 `YYYY-MM-DD`
    let dash_parts: Vec<&str> = verbatim.split('-').collect();
    if dash_parts.len() == 3
        && dash_parts[0].len() == 4
        && let (Ok(y), Ok(m), Ok(d)) = (
            dash_parts[0].parse::<i32>(),
            dash_parts[1].parse::<u32>(),
            dash_parts[2].parse::<u32>(),
        )
        && is_valid_gregorian(y, m, d)
    {
        return make_verified(format!("{y:04}-{m:02}-{d:02}"), "ISO8601_CAL");
    }

    // 2. Slash dates `AA/BB/YYYY` and European dot dates `AA.BB.YYYY`
    if let Some((a, b, y, is_dot)) = split_day_month_year_4(verbatim) {
        let dmy_ok = is_valid_gregorian(y, b, a);
        let mdy_ok = is_valid_gregorian(y, a, b);
        if dmy_ok && mdy_ok && a != b {
            match locale_hint_dmy {
                None => {
                    let mut ex = make_needs_review(
                        "invoice_date",
                        span,
                        Some([c0, c1]),
                        page_index,
                        bbox_norm,
                        verbatim.to_owned(),
                        "AMBIGUOUS_DMY_MDY_NEEDS_USER_DISAMBIGUATION".into(),
                    );
                    ex.min_char_ocr_confidence = min_conf;
                    return ex;
                }
                Some(true) => {
                    return make_verified(format!("{y:04}-{b:02}-{a:02}"), "GREGORIAN_LOCALE_DMY");
                }
                Some(false) => {
                    return make_verified(format!("{y:04}-{a:02}-{b:02}"), "GREGORIAN_LOCALE_MDY");
                }
            }
        } else if dmy_ok && mdy_ok {
            return make_verified(
                format!("{y:04}-{a:02}-{b:02}"),
                if is_dot {
                    "GREGORIAN_DOT_UNAMBIGUOUS"
                } else {
                    "GREGORIAN_SLASH_UNAMBIGUOUS"
                },
            );
        } else if dmy_ok {
            return make_verified(
                format!("{y:04}-{b:02}-{a:02}"),
                if is_dot {
                    "GREGORIAN_DOT_DMY_UNAMBIGUOUS"
                } else {
                    "GREGORIAN_SLASH_DMY_UNAMBIGUOUS"
                },
            );
        } else if mdy_ok {
            return make_verified(
                format!("{y:04}-{a:02}-{b:02}"),
                if is_dot {
                    "GREGORIAN_DOT_MDY_UNAMBIGUOUS"
                } else {
                    "GREGORIAN_SLASH_MDY_UNAMBIGUOUS"
                },
            );
        }
    }

    let mut ex = make_needs_review(
        "invoice_date",
        span,
        Some([c0, c1]),
        page_index,
        bbox_norm,
        verbatim.to_owned(),
        "INVALID_CALENDAR_DATE".into(),
    );
    ex.min_char_ocr_confidence = min_conf;
    ex
}

/// Gate 5a: ISO 13616 Mod-97-10 IBAN validator.
pub fn validate_check_digit_iban(raw: &str) -> bool {
    let cleaned: String = raw.chars().filter(|c| !c.is_whitespace()).collect();
    if cleaned.len() < 15
        || cleaned.len() > 34
        || !cleaned.chars().all(|c| c.is_ascii_alphanumeric())
    {
        return false;
    }
    let rearranged = format!("{}{}", &cleaned[4..], &cleaned[..4]);
    let mut rem = 0u32;
    for b in rearranged.bytes() {
        match b {
            b'0'..=b'9' => {
                rem = (rem * 10 + u32::from(b - b'0')) % 97;
            }
            b'A'..=b'Z' | b'a'..=b'z' => {
                let val = u32::from(b.to_ascii_uppercase() - b'A') + 10;
                rem = (rem * 100 + val) % 97;
            }
            _ => return false,
        }
    }
    rem == 1
}

/// Gate 5b: Luhn check-digit validator (`len >= 2`).
pub fn validate_check_digit_luhn(digits: &str) -> bool {
    let d: Vec<u32> = digits
        .bytes()
        .filter_map(|b| match b {
            b'0'..=b'9' => Some(u32::from(b - b'0')),
            _ => None,
        })
        .collect();
    if d.len() < 2 || d.len() != digits.len() {
        return false;
    }
    let mut sum = 0u32;
    for (idx, &val) in d.iter().rev().enumerate() {
        if idx % 2 == 1 {
            let dbl = val * 2;
            sum += if dbl > 9 { dbl - 9 } else { dbl };
        } else {
            sum += val;
        }
    }
    sum.is_multiple_of(10)
}

/// Gate 5c: GS1 Mod-10 check-digit validator (EAN-8, EAN-13, UPC-A, GTIN-14).
pub fn validate_gs1_mod10(digits: &str) -> bool {
    if !matches!(digits.len(), 8 | 12 | 13 | 14) || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return false;
    }
    let mut sum = 0u32;
    for (rev_idx, b) in digits.bytes().rev().skip(1).enumerate() {
        let w = if rev_idx % 2 == 0 { 3 } else { 1 };
        sum += u32::from(b - b'0') * w;
    }
    let expected = (10 - (sum % 10)) % 10;
    let actual = u32::from(digits.as_bytes()[digits.len() - 1] - b'0');
    expected == actual
}

/// Gate 5d: ICAO 9303 Machine-Readable Zone `[7, 3, 1]` Mod-10 check digit validator.
pub fn validate_mrz_icao9303(field: &str, check_char: char) -> bool {
    const WEIGHTS: [u32; 3] = [7, 3, 1];
    let mut sum = 0u32;
    for (i, ch) in field.chars().enumerate() {
        let val = match ch {
            '0'..='9' => ch as u32 - '0' as u32,
            'A'..='Z' => ch as u32 - 'A' as u32 + 10,
            '<' => 0,
            _ => return false,
        };
        sum += val * WEIGHTS[i % 3];
    }
    let expected = (sum % 10) as u8;
    check_char
        .to_digit(10)
        .map(|d| d as u8 == expected)
        .unwrap_or(false)
}

/// Converts a consensus-verified `DecodedBarcode` into a `GroundedExtraction`.
pub fn extract_barcode_field(barcode: &DecodedBarcode, page_index: usize) -> GroundedExtraction {
    let payload = barcode.raw_payload.trim();
    let is_gs1_gtin = matches!(
        barcode.symbology.as_str(),
        "EAN_13" | "EAN_8" | "UPC_A" | "UPC_E"
    ) || (barcode.symbology == "ITF"
        && payload.len() == 14
        && payload.bytes().all(|b| b.is_ascii_digit()));

    if is_gs1_gtin {
        let valid = barcode.parity_verified && validate_gs1_mod10(payload);
        GroundedExtraction {
            field: "barcode_gtin".to_owned(),
            status: if valid {
                ExtractionStatus::Verified
            } else {
                ExtractionStatus::NeedsReview
            },
            token_span: None,
            char_offsets: None,
            page_index,
            bbox_norm: [0.0, 0.0, 1.0, 1.0],
            verbatim_ocr_text: payload.to_owned(),
            min_char_ocr_confidence: if barcode.parity_verified { 1.0 } else { 0.0 },
            glare_or_crease_hazard: false,
            normalized_value: valid.then(|| NormalizedFieldValue::Identifier {
                value: payload.to_owned(),
            }),
            validator_proof: if valid {
                format!("GS1_MOD10_{}", barcode.symbology)
            } else {
                "GS1_MOD10_FAILED".to_owned()
            },
        }
    } else {
        GroundedExtraction {
            field: "barcode_payload".to_owned(),
            status: if barcode.parity_verified {
                ExtractionStatus::Verified
            } else {
                ExtractionStatus::NeedsReview
            },
            token_span: None,
            char_offsets: None,
            page_index,
            bbox_norm: [0.0, 0.0, 1.0, 1.0],
            verbatim_ocr_text: payload.to_owned(),
            min_char_ocr_confidence: if barcode.parity_verified { 1.0 } else { 0.0 },
            glare_or_crease_hazard: false,
            normalized_value: barcode
                .parity_verified
                .then(|| NormalizedFieldValue::Identifier {
                    value: payload.to_owned(),
                }),
            validator_proof: format!(
                "RXING_{}_CONSENSUS_{}",
                barcode.symbology, barcode.scanline_agreement_count
            ),
        }
    }
}

pub(super) fn try_extract_date_field(
    page: &PageOcrInput<'_>,
    idx: usize,
    label_words: &[String],
    locale_hint_dmy: Option<bool>,
) -> Option<GroundedExtraction> {
    let tokens = page.tokens;
    let full_text = page.full_ocr_text;
    let tok = &tokens[idx];
    let s = tok.text.trim();
    let hazard = tok.glare_occluded || tok.finger_hazard;
    let is_issue_kw = label_words
        .iter()
        .any(|w| matches!(w.as_str(), "ISSUED" | "ISSUE"));
    let is_due_kw = label_words.iter().any(|w| w == "DUE");
    let is_date_kw = is_issue_kw
        || is_due_kw
        || label_words
            .iter()
            .any(|w| matches!(w.as_str(), "DATE" | "DATED" | "FECHA"));
    let field_name = if is_issue_kw {
        "issue_date"
    } else if is_due_kw {
        "due_date"
    } else {
        "invoice_date"
    };

    let is_std_date = (8..=10).contains(&s.len())
        && (s.contains('-') || s.contains('/') || s.contains('.'))
        && s.bytes()
            .all(|b| b.is_ascii_digit() || matches!(b, b'-' | b'/' | b'.'));
    if is_std_date {
        let mut ex = validate_date_token(
            full_text,
            tokens,
            [idx, idx],
            locale_hint_dmy,
            page.page_index,
        );
        if ex.status == ExtractionStatus::Verified {
            ex.field = field_name.to_owned();
            return Some(ex);
        }
        if ex.validator_proof == "AMBIGUOUS_DMY_MDY_NEEDS_USER_DISAMBIGUATION"
            || (hazard && is_date_kw)
        {
            return Some(ex);
        }
        if !hazard
            && is_date_kw
            && let Some(iso) = parse_unambiguous_or_hinted_iso_date(s, locale_hint_dmy)
            && let Ok((offsets, slice, min_conf)) =
                validate_token_span_slice(full_text, tokens, [idx, idx])
        {
            return Some(GroundedExtraction {
                field: field_name.to_owned(),
                status: ExtractionStatus::CandidatePrefill,
                token_span: Some([idx, idx]),
                char_offsets: Some(offsets),
                page_index: page.page_index,
                bbox_norm: tok.bbox_norm,
                verbatim_ocr_text: slice.to_owned(),
                min_char_ocr_confidence: min_conf,
                glare_or_crease_hazard: false,
                normalized_value: Some(NormalizedFieldValue::IsoDate { value: iso }),
                validator_proof: "UNVERIFIED_KEYWORD_PREFILL".to_owned(),
            });
        }
        return None;
    }

    if s.len() == 12
        && s.starts_with('(')
        && s.ends_with(')')
        && let Some(iso) = parse_unambiguous_or_hinted_iso_date(&s[1..11], locale_hint_dmy)
        && validate_pointer_and_confidence(
            full_text,
            tokens,
            [idx, idx],
            false,
            CTC_CONFIDENCE_THRESHOLD,
        )
        .is_ok()
    {
        return Some(GroundedExtraction {
            field: "invoice_date".to_owned(),
            status: ExtractionStatus::Verified,
            token_span: Some([idx, idx]),
            char_offsets: Some(tok.char_offsets),
            page_index: page.page_index,
            bbox_norm: tok.bbox_norm,
            verbatim_ocr_text: tok.text.clone(),
            min_char_ocr_confidence: tok.min_char_confidence,
            glare_or_crease_hazard: hazard,
            normalized_value: Some(NormalizedFieldValue::IsoDate { value: iso }),
            validator_proof: "ISO8601_CAL".to_owned(),
        });
    }
    None
}

pub(super) fn try_extract_iban_field(
    page: &PageOcrInput<'_>,
    idx: usize,
) -> Option<(GroundedExtraction, usize)> {
    let tokens = page.tokens;
    let full_text = page.full_ocr_text;
    let tok = &tokens[idx];
    let s_bytes = tok.text.trim().as_bytes();
    if !(s_bytes.len() >= 4
        && s_bytes[0].is_ascii_alphabetic()
        && s_bytes[1].is_ascii_alphabetic()
        && s_bytes[2].is_ascii_digit()
        && s_bytes[3].is_ascii_digit())
    {
        return None;
    }

    let mut compact = String::with_capacity(34);
    let base_y_mid = 0.5 * (tok.bbox_norm[1] + tok.bbox_norm[3]);
    let base_h = (tok.bbox_norm[3] - tok.bbox_norm[1]).abs().max(0.015);
    let mut merged_bbox = tok.bbox_norm;
    let mut span_hazard = tok.glare_occluded || tok.finger_hazard;

    for (end_idx, t_end) in tokens.iter().enumerate().skip(idx).take(9) {
        if end_idx > idx {
            let y_mid = 0.5 * (t_end.bbox_norm[1] + t_end.bbox_norm[3]);
            if (y_mid - base_y_mid).abs() > base_h * 1.25 {
                break;
            }
        }
        let piece = t_end.text.trim();
        if piece.is_empty()
            || !piece
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-')
        {
            break;
        }
        compact.extend(
            piece
                .chars()
                .filter(char::is_ascii_alphanumeric)
                .map(|c| c.to_ascii_uppercase()),
        );
        merged_bbox[0] = merged_bbox[0].min(t_end.bbox_norm[0]);
        merged_bbox[1] = merged_bbox[1].min(t_end.bbox_norm[1]);
        merged_bbox[2] = merged_bbox[2].max(t_end.bbox_norm[2]);
        merged_bbox[3] = merged_bbox[3].max(t_end.bbox_norm[3]);
        span_hazard |= t_end.glare_occluded || t_end.finger_hazard;

        if compact.len() > 34 {
            break;
        }
        if (15..=34).contains(&compact.len())
            && validate_check_digit_iban(&compact)
            && validate_pointer_and_confidence(
                full_text,
                tokens,
                [idx, end_idx],
                true,
                CTC_CONFIDENCE_THRESHOLD,
            )
            .is_ok()
            && let Ok((offsets, verbatim, min_conf)) =
                validate_token_span_slice(full_text, tokens, [idx, end_idx])
        {
            return Some((
                GroundedExtraction {
                    field: "iban".to_owned(),
                    status: ExtractionStatus::Verified,
                    token_span: Some([idx, end_idx]),
                    char_offsets: Some(offsets),
                    page_index: page.page_index,
                    bbox_norm: merged_bbox,
                    verbatim_ocr_text: verbatim.to_owned(),
                    min_char_ocr_confidence: min_conf,
                    glare_or_crease_hazard: span_hazard,
                    normalized_value: Some(NormalizedFieldValue::Identifier { value: compact }),
                    validator_proof: "ISO13616_MOD97_10".to_owned(),
                },
                end_idx,
            ));
        }
    }
    None
}
