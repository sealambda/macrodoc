// SPDX-License-Identifier: MPL-2.0

//! Benchmark grounded field extraction (TD3 MRZ, corpus identifiers, barcode GTINs) and
//! ground-truth precision / hallucination / abstention scoring.

use std::collections::BTreeSet;

use macrodoc_ml::{
    CTC_CONFIDENCE_THRESHOLD, DecodedBarcode, ExtractionStatus, GroundedExtraction,
    NormalizedFieldValue, OcrToken, PageOcrInput, extract_batch_grounded_fields,
    parse_strict_minor_units, validate_gs1_mod10, validate_mrz_icao9303,
    validate_pointer_and_confidence,
};
use serde::{Deserialize, Serialize};

pub(crate) fn validate_td3_mrz_line1(s: &str) -> bool {
    s.len() == 44
        && s.starts_with("P<")
        && s.contains("<<")
        && s.chars().all(|c| matches!(c, '0'..='9' | 'A'..='Z' | '<'))
}

pub(crate) fn validate_td3_mrz_line2(s: &str) -> bool {
    if s.len() != 44
        || !s.is_ascii()
        || !s.chars().all(|c| matches!(c, '0'..='9' | 'A'..='Z' | '<'))
    {
        return false;
    }
    let b = s.as_bytes();
    if !validate_mrz_icao9303(&s[0..9], b[9] as char) {
        return false;
    }
    if !s[13..19].bytes().all(|c| c.is_ascii_digit())
        || !validate_mrz_icao9303(&s[13..19], b[19] as char)
    {
        return false;
    }
    if !s[21..27].bytes().all(|c| c.is_ascii_digit())
        || !validate_mrz_icao9303(&s[21..27], b[27] as char)
    {
        return false;
    }
    let personal_ok = validate_mrz_icao9303(&s[28..42], b[42] as char)
        || (s[28..42].bytes().all(|c| c == b'<') && b[42] == b'<');
    if !personal_ok {
        return false;
    }
    let composite = format!("{}{}{}", &s[0..10], &s[13..20], &s[21..43]);
    validate_mrz_icao9303(&composite, b[43] as char)
}

fn preceding_context_upper(tokens: &[OcrToken], idx: usize, lookback: usize) -> String {
    let start = idx.saturating_sub(lookback);
    tokens[start..idx]
        .iter()
        .map(|t| t.text.trim().to_ascii_uppercase())
        .collect::<Vec<_>>()
        .join(" ")
}

fn classify_structured_identifier(
    s: &str,
    tokens: &[OcrToken],
    idx: usize,
) -> Option<(&'static str, bool)> {
    if s.len() == 13 && validate_gs1_mod10(s) {
        return Some(("ean13", true));
    }
    if s.len() == 14 && validate_gs1_mod10(s) {
        return Some(("itf14", true));
    }
    let parts: Vec<&str> = s.split('-').collect();
    if parts.len() >= 2 {
        let prefix = parts[0];
        let tail_has_digits = parts[1..].iter().all(|p| {
            !p.is_empty()
                && p.bytes()
                    .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit())
        }) && parts[1..]
            .iter()
            .flat_map(|p| p.bytes())
            .filter(|b| b.is_ascii_digit())
            .count()
            >= 4;
        if (2..=6).contains(&prefix.len())
            && prefix.bytes().all(|b| b.is_ascii_uppercase())
            && tail_has_digits
        {
            let ctx = preceding_context_upper(tokens, idx, 5);
            let field = match prefix {
                "TAX" | "INV" => "invoice_id",
                "MAN" => "manifest_id",
                "POS" | "RCP" => "receipt_id",
                "VOL" => "edition_id",
                "WOW" => "reference_id",
                "BC" => "sheet_id",
                "MTF" => "chart_id",
                "CARD" => "card_id",
                _ if ctx.contains("INVOICE") => "invoice_id",
                _ if ctx.contains("MANIFEST") => "manifest_id",
                _ if ctx.contains("RECEIPT") => "receipt_id",
                _ if ctx.contains("CARD") => "card_id",
                _ if ctx.contains("DOCUMENT") => "document_number",
                _ => "identifier",
            };
            return Some((field, false));
        }
    }
    if (6..=16).contains(&s.len())
        && s.as_bytes()[0].is_ascii_uppercase()
        && s.bytes()
            .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit())
        && s.bytes().filter(|b| b.is_ascii_digit()).count() >= 4
    {
        let ctx = preceding_context_upper(tokens, idx, 4);
        if ctx.contains("CARD") {
            return Some(("card_id", false));
        }
        if ctx.contains("DOCUMENT")
            || ctx.contains("PASSPORT")
            || (s.starts_with('X') && s[1..].bytes().all(|b| b.is_ascii_digit()))
        {
            return Some(("document_number", false));
        }
    }
    None
}

fn barcode_field_name(symbology: &str, payload: &str) -> &'static str {
    match symbology {
        "EAN_13" => "ean13",
        "ITF" if payload.len() == 14 && payload.bytes().all(|b| b.is_ascii_digit()) => "itf14",
        "CODE_128" => "code128",
        "QR_CODE" => "qr",
        "DATA_MATRIX" => "datamatrix",
        "PDF_417" => "pdf417",
        "EAN_8" | "UPC_A" | "UPC_E" => "barcode_gtin",
        _ => "barcode_payload",
    }
}

fn extract_grounded_barcodes(barcodes: &[DecodedBarcode]) -> Vec<GroundedExtraction> {
    let mut out = Vec::new();
    for b in barcodes {
        let payload = b.raw_payload.trim();
        if payload.is_empty() {
            continue;
        }
        let is_gs1 = matches!(b.symbology.as_str(), "EAN_13" | "EAN_8" | "UPC_A" | "UPC_E")
            || (b.symbology == "ITF"
                && payload.len() == 14
                && payload.bytes().all(|c| c.is_ascii_digit()));
        let verified = b.parity_verified && (!is_gs1 || validate_gs1_mod10(payload));
        out.push(GroundedExtraction {
            field: barcode_field_name(b.symbology.as_str(), payload).to_owned(),
            status: if verified {
                ExtractionStatus::Verified
            } else {
                ExtractionStatus::NeedsReview
            },
            token_span: None,
            char_offsets: None,
            page_index: 0,
            bbox_norm: [0.0, 0.0, 1.0, 1.0],
            verbatim_ocr_text: payload.to_owned(),
            min_char_ocr_confidence: if b.parity_verified { 1.0 } else { 0.0 },
            glare_or_crease_hazard: false,
            normalized_value: verified.then(|| NormalizedFieldValue::Identifier {
                value: payload.to_owned(),
            }),
            validator_proof: format!(
                "RXING_{}_CONSENSUS_{}",
                b.symbology, b.scanline_agreement_count
            ),
        });
    }
    out
}

fn make_verified_identifier_extraction(
    field: &str,
    text: &str,
    idx: usize,
    tok: &OcrToken,
    proof: &str,
) -> GroundedExtraction {
    GroundedExtraction {
        field: field.to_owned(),
        status: ExtractionStatus::Verified,
        token_span: Some([idx, idx]),
        char_offsets: Some(tok.char_offsets),
        page_index: 0,
        bbox_norm: tok.bbox_norm,
        verbatim_ocr_text: text.to_owned(),
        min_char_ocr_confidence: tok.min_char_confidence,
        glare_or_crease_hazard: tok.glare_occluded || tok.finger_hazard,
        normalized_value: Some(NormalizedFieldValue::Identifier {
            value: text.to_owned(),
        }),
        validator_proof: proof.to_owned(),
    }
}

pub(crate) fn validate_ocr_tokens_for_eval(
    full_ocr_text: &str,
    tokens: &[OcrToken],
    barcodes: &[DecodedBarcode],
) -> Vec<GroundedExtraction> {
    let mut out = extract_grounded_barcodes(barcodes);

    // Reuse shared batch extractor for dates, IBANs, Luhn numbers, and arithmetic-witnessed money.
    out.extend(extract_batch_grounded_fields(
        &[PageOcrInput {
            page_index: 0,
            full_ocr_text,
            tokens,
            decoded_barcode: None,
        }],
        *b"USD",
        2,
        None,
    ));

    // Benchmark-specific ICAO 9303 MRZ and corpus document identifier rules.
    for (idx, tok) in tokens.iter().enumerate() {
        let s = tok.text.trim();
        if validate_td3_mrz_line1(s)
            && validate_pointer_and_confidence(
                full_ocr_text,
                tokens,
                [idx, idx],
                false,
                CTC_CONFIDENCE_THRESHOLD,
            )
            .is_ok()
        {
            out.push(make_verified_identifier_extraction(
                "mrz_line1",
                s,
                idx,
                tok,
                "ICAO_9303_TD3_LINE1",
            ));
            continue;
        }
        if validate_td3_mrz_line2(s)
            && validate_pointer_and_confidence(
                full_ocr_text,
                tokens,
                [idx, idx],
                true,
                CTC_CONFIDENCE_THRESHOLD,
            )
            .is_ok()
        {
            out.push(make_verified_identifier_extraction(
                "mrz_line2",
                s,
                idx,
                tok,
                "ICAO_9303_TD3_LINE2",
            ));
            continue;
        }
        let clean_id = s.trim_matches(|c: char| matches!(c, ',' | ';' | '(' | ')'));
        if let Some((id_field, has_checksum)) =
            classify_structured_identifier(clean_id, tokens, idx)
            && validate_pointer_and_confidence(
                full_ocr_text,
                tokens,
                [idx, idx],
                has_checksum,
                CTC_CONFIDENCE_THRESHOLD,
            )
            .is_ok()
        {
            let proof = if has_checksum {
                "GS1_MOD10"
            } else {
                "STRUCTURED_IDENTIFIER_CTC_CONSENSUS"
            };
            out.push(make_verified_identifier_extraction(
                id_field, clean_id, idx, tok, proof,
            ));
        }
    }
    out
}

#[derive(Debug, Clone, Deserialize)]
pub(crate) struct GroundTruthBarcode {
    pub(crate) payload: String,
}

#[derive(Debug, Clone, Deserialize)]
pub(crate) struct GroundTruthCriticalField {
    pub(crate) field: String,
    #[serde(default)]
    pub(crate) kind: String,
    pub(crate) value: String,
}

#[derive(Debug, Clone, Deserialize)]
pub(crate) struct GroundTruthDocument {
    #[serde(default)]
    pub(crate) barcodes: Vec<GroundTruthBarcode>,
    #[serde(default)]
    pub(crate) critical_fields: Vec<GroundTruthCriticalField>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct BarcodeMatchReport {
    pub(crate) expected_count: usize,
    pub(crate) matched_count: usize,
    pub(crate) matched_payloads: Vec<String>,
    pub(crate) missing_payloads: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct CriticalFieldsReport {
    pub(crate) expected_count: usize,
    pub(crate) matched_count: usize,
    pub(crate) hallucinated_count: usize,
    pub(crate) abstained_count: usize,
    pub(crate) precision_pct: f64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct BenchEvalReport {
    pub(crate) image_path: String,
    pub(crate) width_px: u32,
    pub(crate) height_px: u32,
    pub(crate) ocr_backend: String,
    pub(crate) ocr_text: String,
    pub(crate) decoded_barcodes: Vec<DecodedBarcode>,
    pub(crate) barcode_match: Option<BarcodeMatchReport>,
    pub(crate) critical_fields: Option<CriticalFieldsReport>,
    pub(crate) extractions: Vec<GroundedExtraction>,
}

fn fields_compatible(ext_field: &str, exp_field: &str, exp_kind: &str) -> bool {
    ext_field == exp_field
        || (exp_field == "barcode_gtin" && matches!(ext_field, "ean13" | "itf14" | "barcode_gtin"))
        || (exp_kind == "iso_date"
            && matches!(ext_field, "date_iso" | "issue_date" | "invoice_date"))
        || (exp_kind == "money"
            && matches!(
                ext_field,
                "total_amount" | "declared_value" | "settlement_sum"
            )
            && matches!(
                exp_field,
                "total_amount" | "declared_value" | "settlement_sum"
            ))
        || (exp_kind == "identifier"
            && matches!(ext_field, "card_id" | "document_number")
            && matches!(exp_field, "card_id" | "document_number"))
}

fn extraction_matches_expected(e: &GroundedExtraction, exp_val: &str) -> bool {
    if e.verbatim_ocr_text.trim() == exp_val {
        return true;
    }
    match &e.normalized_value {
        Some(NormalizedFieldValue::Identifier { value: v })
        | Some(NormalizedFieldValue::IsoDate { value: v }) => v.trim() == exp_val,
        Some(NormalizedFieldValue::Money {
            amount_minor_units,
            decimal_scale,
            ..
        }) => parse_strict_minor_units(exp_val, *b"USD", *decimal_scale)
            .is_some_and(|exp_m| exp_m.amount_minor_units == *amount_minor_units),
        None => false,
    }
}

pub(crate) fn score_against_ground_truth(
    gt: &GroundTruthDocument,
    decoded_barcodes: &[DecodedBarcode],
    ocr_text: &str,
    extractions: &[GroundedExtraction],
) -> (BarcodeMatchReport, CriticalFieldsReport) {
    let verified_payloads: BTreeSet<String> = decoded_barcodes
        .iter()
        .filter(|b| b.parity_verified)
        .map(|b| b.raw_payload.trim().to_owned())
        .collect();

    let mut matched_payloads = Vec::new();
    let mut missing_payloads = Vec::new();
    for exp in &gt.barcodes {
        let p = exp.payload.trim().to_owned();
        if verified_payloads.contains(&p) {
            matched_payloads.push(p);
        } else {
            missing_payloads.push(p);
        }
    }
    let barcode_match = BarcodeMatchReport {
        expected_count: gt.barcodes.len(),
        matched_count: matched_payloads.len(),
        matched_payloads,
        missing_payloads,
    };

    let verified_extractions: Vec<&GroundedExtraction> = extractions
        .iter()
        .filter(|e| e.status == ExtractionStatus::Verified)
        .collect();

    let mut matched_count = 0usize;
    let mut hallucinated_count = 0usize;
    let mut abstained_count = 0usize;

    for exp in &gt.critical_fields {
        let exp_val = exp.value.trim();
        let matched =
            verified_extractions.iter().any(|e| {
                fields_compatible(&e.field, &exp.field, &exp.kind)
                    && extraction_matches_expected(e, exp_val)
            }) || (!ocr_text.is_empty() && ocr_text.contains(exp_val) && exp.kind == "text");

        if matched {
            matched_count += 1;
            continue;
        }
        let conflicting_verified = verified_extractions.iter().any(|e| {
            fields_compatible(&e.field, &exp.field, &exp.kind)
                && !extraction_matches_expected(e, exp_val)
        });
        if conflicting_verified {
            hallucinated_count += 1;
        } else {
            abstained_count += 1;
        }
    }

    let denom = matched_count + hallucinated_count;
    let precision_pct = if denom > 0 {
        (matched_count as f64 / denom as f64) * 100.0
    } else {
        100.0
    };

    let critical_fields = CriticalFieldsReport {
        expected_count: gt.critical_fields.len(),
        matched_count,
        hallucinated_count,
        abstained_count,
        precision_pct,
    };

    (barcode_match, critical_fields)
}
