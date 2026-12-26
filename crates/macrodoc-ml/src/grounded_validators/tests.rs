// SPDX-License-Identifier: MPL-2.0

use rxing::{BarcodeFormat, MultiFormatWriter, Writer};

use crate::barcode_gate::decode_barcodes_with_consensus;
use crate::ocr_pipeline::{OcrToken, decode_ctc_greedy_calibrated};

use super::{
    AmountWitness, ExtractionStatus, NormalizedFieldValue, PageOcrInput, TokenSpanError,
    extract_batch_grounded_fields, parse_strict_minor_units, validate_amount_equation,
    validate_check_digit_iban, validate_check_digit_luhn, validate_date_token, validate_gs1_mod10,
    validate_mrz_icao9303, validate_token_span_slice,
};

#[test]
fn adversarial_confusable_digits_and_corrupted_checksums_100pct_precision() {
    // 1. Two-perturbation CTC disagreement on single-total confusable glyphs ('6' vs '8', '1' vs '7') -> NeedsReview & null!
    let text = "Total $14.50 on 04/05/2026";
    let toks_disagree = vec![OcrToken {
        text: "$14.50".into(),
        char_offsets: [6, 12],
        bbox_norm: [0.2, 0.8, 0.5, 0.84],
        reading_order_id: 1,
        min_char_confidence: 0.96,
        glare_occluded: false,
        finger_hazard: false,
        perturbation_text_a: Some("$14.50".into()),
        perturbation_text_b: Some("$14.58".into()), // Perturbation B sees '8' instead of '0' -> DISAGREEMENT!
    }];
    let res_single = validate_amount_equation(
        text,
        &toks_disagree,
        [0, 0],
        *b"USD",
        2,
        AmountWitness::default(),
        0,
    );
    assert_eq!(res_single.status, ExtractionStatus::NeedsReview);
    assert!(res_single.normalized_value.is_none());

    // 2. Consensus + valid confidence emits Verified
    let mut toks_agree = toks_disagree;
    toks_agree[0].perturbation_text_b = Some("$14.50".into());
    let res_ok = validate_amount_equation(
        text,
        &toks_agree,
        [0, 0],
        *b"USD",
        2,
        AmountWitness::default(),
        0,
    );
    assert_eq!(res_ok.status, ExtractionStatus::Verified);

    // 3. No O->0 / S->5 coercion allowed: "$14.5O" fails strict parse cleanly
    let bad_text = "$14.5O";
    let toks_bad_char = vec![OcrToken {
        text: "$14.5O".into(),
        char_offsets: [0, 6],
        bbox_norm: [0.0, 0.0, 0.2, 0.1],
        reading_order_id: 0,
        min_char_confidence: 0.99,
        glare_occluded: false,
        finger_hazard: false,
        perturbation_text_a: Some("$14.5O".into()),
        perturbation_text_b: Some("$14.5O".into()),
    }];
    let res_coercion = validate_amount_equation(
        bad_text,
        &toks_bad_char,
        [0, 0],
        *b"USD",
        2,
        AmountWitness::default(),
        0,
    );
    assert_eq!(res_coercion.status, ExtractionStatus::NeedsReview);
    assert!(res_coercion.normalized_value.is_none());

    // 4. Ambiguous slash date 04/05/2026 without locale hint -> NeedsReview & null!
    let toks_date = vec![OcrToken {
        text: "04/05/2026".into(),
        char_offsets: [16, 26],
        bbox_norm: [0.1, 0.2, 0.4, 0.24],
        reading_order_id: 2,
        min_char_confidence: 0.98,
        glare_occluded: false,
        finger_hazard: false,
        perturbation_text_a: None,
        perturbation_text_b: None,
    }];
    let d_amb = validate_date_token(text, &toks_date, [0, 0], None, 0);
    assert_eq!(d_amb.status, ExtractionStatus::NeedsReview);
    assert!(d_amb.normalized_value.is_none());

    // 5. IBAN, Luhn, GS1, ICAO 9303 MRZ check-digit verification
    assert!(validate_check_digit_iban("DE89370400440532013000"));
    assert!(!validate_check_digit_iban("DE89370400440532013001"));

    // 6. Unambiguous slash dates (DMY, MDY, and D==M) must verify cleanly, and OOB spans must not panic.
    for (raw_date, expected_iso) in [
        ("25/12/2026", "2026-12-25"),
        ("12/25/2026", "2026-12-25"),
        ("05/05/2026", "2026-05-05"),
    ] {
        let tok = vec![OcrToken {
            text: raw_date.into(),
            char_offsets: [0, raw_date.len()],
            bbox_norm: [0.1, 0.2, 0.4, 0.24],
            reading_order_id: 0,
            min_char_confidence: 0.98,
            glare_occluded: false,
            finger_hazard: false,
            perturbation_text_a: Some(raw_date.into()),
            perturbation_text_b: Some(raw_date.into()),
        }];
        let res = validate_date_token(raw_date, &tok, [0, 0], None, 0);
        assert_eq!(
            res.status,
            ExtractionStatus::Verified,
            "failed on {raw_date}"
        );
        assert_eq!(
            res.normalized_value,
            Some(NormalizedFieldValue::IsoDate {
                value: expected_iso.into(),
            })
        );
    }

    let oob_amt =
        validate_amount_equation("", &[], [2, 1], *b"USD", 2, AmountWitness::default(), 0);
    assert_eq!(oob_amt.status, ExtractionStatus::NeedsReview);
    let oob_date = validate_date_token("", &[], [1, 0], None, 0);
    assert_eq!(oob_date.status, ExtractionStatus::NeedsReview);
    assert!(validate_check_digit_luhn("79927398713"));
    assert!(!validate_check_digit_luhn("79927398714"));
    assert!(validate_gs1_mod10("4006381333931"));
    assert!(!validate_gs1_mod10("4006381333932"));
    assert!(validate_mrz_icao9303("L898902C3", '6'));
    assert!(!validate_mrz_icao9303("L898902C3", '7'));
}

#[test]
fn ctc_temperature_and_locale_decimal_regressions() {
    // 6. CTC temperature-scaled probability stays calibrated < 1.0 and collapses blanks cleanly
    let alphabet = ['1', '4', '.', '5', '0'];
    let t0 = [0.1f32, 6.0, 0.2, 0.1, 0.1, 0.1]; // '1'
    let t1 = [6.0f32, 0.1, 0.1, 0.1, 0.1, 0.1]; // blank
    let t2 = [0.1f32, 0.1, 5.5, 0.1, 0.1, 0.1]; // '4'
    let (decoded, _boxes, min_p) =
        decode_ctc_greedy_calibrated(&[&t0, &t1, &t2], &alphabet, 1.35).unwrap();
    assert_eq!(decoded, "14");
    assert!(min_p > 0.85 && min_p < 0.99);

    // 7. Regression tests: dates require two-perturbation consensus, malformed commas fail, witness exact==0.
    let unverified_date_tok = vec![OcrToken {
        text: "2026-12-25".into(),
        char_offsets: [0, 10],
        bbox_norm: [0.1, 0.2, 0.4, 0.24],
        reading_order_id: 0,
        min_char_confidence: 0.99,
        glare_occluded: false,
        finger_hazard: false,
        perturbation_text_a: Some("2026-12-25".into()),
        perturbation_text_b: Some("2026-12-26".into()),
    }];
    let d_disagree = validate_date_token("2026-12-25", &unverified_date_tok, [0, 0], None, 0);
    assert_eq!(d_disagree.status, ExtractionStatus::NeedsReview);
    assert!(d_disagree.normalized_value.is_none());

    assert!(parse_strict_minor_units("$1,430.50", *b"USD", 2).is_some());
    assert_eq!(
        parse_strict_minor_units("€1.430,50", *b"EUR", 2)
            .unwrap()
            .amount_minor_units,
        143_050
    );
    assert_eq!(
        parse_strict_minor_units("178,50 EUR", *b"EUR", 2)
            .unwrap()
            .amount_minor_units,
        17_850
    );
    assert!(parse_strict_minor_units("$1,4,3.00", *b"USD", 2).is_none());
    assert!(parse_strict_minor_units("$,100.00", *b"USD", 2).is_none());
}

fn make_batch_tokens(words: &[&str], conf: f32, perturb_agree: bool) -> (String, Vec<OcrToken>) {
    let mut full = String::new();
    let mut toks = Vec::with_capacity(words.len());
    for (i, &w) in words.iter().enumerate() {
        if i > 0 {
            full.push(' ');
        }
        let c0 = full.len();
        full.push_str(w);
        let c1 = full.len();
        toks.push(OcrToken {
            text: w.to_owned(),
            char_offsets: [c0, c1],
            bbox_norm: [0.1, 0.1, 0.4, 0.15],
            reading_order_id: i as u32,
            min_char_confidence: conf,
            glare_occluded: false,
            finger_hazard: false,
            perturbation_text_a: Some(w.to_owned()),
            perturbation_text_b: Some(if perturb_agree {
                w.to_owned()
            } else {
                "MISMATCH".to_owned()
            }),
        });
    }
    (full, toks)
}

#[test]
fn batch_multi_witness_arithmetic_european_formats_and_candidate_prefill() {
    // 1. Multi-page invoice: line items on page 0 sum to Total on page 1 -> Verified even without
    // two-perturbation consensus on Total, and preserves page_index = 1.
    let (p0_txt, p0_toks) = make_batch_tokens(&["Coffee", "4.50", "Notebook", "10.00"], 0.98, true);
    let (p1_txt, p1_toks) =
        make_batch_tokens(&["Date:", "25.12.2026", "Total", "$14.50"], 0.97, false);
    let res1 = extract_batch_grounded_fields(
        &[
            PageOcrInput {
                page_index: 0,
                full_ocr_text: &p0_txt,
                tokens: &p0_toks,
                decoded_barcode: None,
            },
            PageOcrInput {
                page_index: 1,
                full_ocr_text: &p1_txt,
                tokens: &p1_toks,
                decoded_barcode: None,
            },
        ],
        *b"USD",
        2,
        None,
    );
    let tot1 = res1.iter().find(|e| e.field == "total_amount").unwrap();
    assert_eq!(tot1.status, ExtractionStatus::Verified);
    assert_eq!(tot1.page_index, 1);
    assert!(tot1.validator_proof.starts_with("SUM_LINES_EQUALS_TOTAL"));
    let date1 = res1.iter().find(|e| e.field == "invoice_date").unwrap();
    assert_eq!(date1.status, ExtractionStatus::CandidatePrefill);
    assert_eq!(
        date1.normalized_value,
        Some(NormalizedFieldValue::IsoDate {
            value: "2026-12-25".to_owned(),
        })
    );

    // 2. European base + VAT == total
    let (vat_txt, vat_toks) = make_batch_tokens(
        &[
            "Subtotal", "100,00", "EUR", "VAT", "21,00", "EUR", "Total", "121,00", "EUR",
        ],
        0.97,
        false,
    );
    let res2 = extract_batch_grounded_fields(
        &[PageOcrInput {
            page_index: 0,
            full_ocr_text: &vat_txt,
            tokens: &vat_toks,
            decoded_barcode: None,
        }],
        *b"EUR",
        2,
        None,
    );
    let tot2 = res2.iter().find(|e| e.field == "total_amount").unwrap();
    assert_eq!(tot2.status, ExtractionStatus::Verified);
    assert!(
        tot2.validator_proof
            .starts_with("BASE_PLUS_VAT_EQUALS_TOTAL")
    );

    // 3. total == payment
    let (pay_txt, pay_toks) =
        make_batch_tokens(&["Total", "84.20", "Card", "Payment", "84.20"], 0.97, false);
    let res3 = extract_batch_grounded_fields(
        &[PageOcrInput {
            page_index: 0,
            full_ocr_text: &pay_txt,
            tokens: &pay_toks,
            decoded_barcode: None,
        }],
        *b"USD",
        2,
        None,
    );
    assert!(res3.iter().any(|e| e.field == "total_amount"
        && e.status == ExtractionStatus::Verified
        && e.validator_proof.starts_with("TOTAL_EQUALS_PAYMENT")));

    // 4. tendered - change == total + low-confidence keyword CandidatePrefill
    let (chg_txt, chg_toks) = make_batch_tokens(
        &["Total", "14.50", "Tendered", "20.00", "Change", "5.50"],
        0.96,
        false,
    );
    let res4 = extract_batch_grounded_fields(
        &[PageOcrInput {
            page_index: 0,
            full_ocr_text: &chg_txt,
            tokens: &chg_toks,
            decoded_barcode: None,
        }],
        *b"USD",
        2,
        None,
    );
    assert!(res4.iter().any(|e| {
        e.field == "total_amount"
            && e.status == ExtractionStatus::Verified
            && e.validator_proof
                .starts_with("TENDERED_MINUS_CHANGE_EQUALS_TOTAL")
    }));

    // 5. Low confidence keyword-anchored Total (no witness, no hazard) -> CandidatePrefill
    let (prefill_txt, prefill_toks) = make_batch_tokens(&["Total", "$19.99"], 0.89, true);
    let res5 = extract_batch_grounded_fields(
        &[PageOcrInput {
            page_index: 0,
            full_ocr_text: &prefill_txt,
            tokens: &prefill_toks,
            decoded_barcode: None,
        }],
        *b"USD",
        2,
        None,
    );
    let p5 = res5.iter().find(|e| e.field == "total_amount").unwrap();
    assert_eq!(p5.status, ExtractionStatus::CandidatePrefill);
    assert_eq!(
        p5.normalized_value,
        Some(NormalizedFieldValue::Money {
            amount_minor_units: 1999,
            decimal_scale: 2,
            currency: "USD".to_owned(),
        })
    );
}

#[test]
fn real_rxing_multiformat_and_3scanline_consensus_gate() {
    for (fmt, content, expect_checksum, w, h) in [
        (
            BarcodeFormat::QR_CODE,
            "https://macrodoc.org/doc/01",
            true,
            160usize,
            160usize,
        ),
        (
            BarcodeFormat::CODE_128,
            "INV-2026-8841",
            true,
            320usize,
            96usize,
        ),
        (
            BarcodeFormat::EAN_13,
            "4006381333931",
            true,
            260usize,
            96usize,
        ),
        (
            BarcodeFormat::PDF_417,
            "MACRODOC-PDF417-LICENSE",
            true,
            320usize,
            120usize,
        ),
        (BarcodeFormat::CODE_39, "MACRO39", false, 320usize, 100usize),
        (BarcodeFormat::ITF, "1234567890", false, 320usize, 100usize),
    ] {
        let bit_matrix = MultiFormatWriter
            .encode(content, &fmt, w as i32, h as i32)
            .unwrap();
        let bw = bit_matrix.width() as usize;
        let bh = bit_matrix.height() as usize;
        let mut luma = vec![255u8; bw * bh];
        for y in 0..bh {
            for x in 0..bw {
                luma[y * bw + x] = u8::from(!bit_matrix.get(x as u32, y as u32)) * 255;
            }
        }
        let dec = decode_barcodes_with_consensus(&luma, bw, bh, Some((&luma, bw, bh)))
            .unwrap_or_else(|| panic!("rxing failed to decode {fmt:?}"));
        assert_eq!(dec.raw_payload, content);
        assert_eq!(dec.has_mandatory_checksum, expect_checksum);
        assert!(dec.parity_verified);
        if !expect_checksum {
            assert!(dec.scanline_agreement_count >= 3);
        }

        // Corrupt 3/5 scan bands of checksum-free CODE_39 -> must FAIL >= 3 scanline consensus!
        if fmt == BarcodeFormat::CODE_39 {
            let mut damaged = luma.clone();
            damaged[..bw * (bh * 3 / 5)].fill(255);
            assert!(decode_barcodes_with_consensus(&damaged, bw, bh, None).is_none());
        }
    }
}

#[test]
fn token_span_slice_validation_fails_closed_on_oob_or_inverted_bounds() {
    let ocr_text = "INV-2026 $14.50";
    let tokens = vec![
        OcrToken {
            text: "INV-2026".into(),
            char_offsets: [0, 8],
            bbox_norm: [0.0, 0.0, 0.4, 0.1],
            reading_order_id: 0,
            min_char_confidence: 0.98,
            glare_occluded: false,
            finger_hazard: false,
            perturbation_text_a: None,
            perturbation_text_b: None,
        },
        OcrToken {
            text: "$14.50".into(),
            char_offsets: [9, 15],
            bbox_norm: [0.45, 0.0, 0.8, 0.1],
            reading_order_id: 1,
            min_char_confidence: 0.95,
            glare_occluded: false,
            finger_hazard: false,
            perturbation_text_a: None,
            perturbation_text_b: None,
        },
    ];
    assert_eq!(
        validate_token_span_slice(ocr_text, &tokens, [1, 1]),
        Ok(([9, 15], "$14.50", 0.95))
    );
    assert_eq!(
        validate_token_span_slice(ocr_text, &tokens, [0, 2]),
        Err(TokenSpanError::OutOfBounds(0, 2, 2))
    );
    assert_eq!(
        validate_token_span_slice(ocr_text, &tokens, [1, 0]),
        Err(TokenSpanError::OutOfBounds(1, 0, 2))
    );
}

#[test]
fn space_grouped_european_iban_extracts_as_verified_span() {
    let (full, tokens) = make_batch_tokens(
        &["IBAN", "DE89", "3704", "0044", "0532", "0130", "00"],
        0.98,
        true,
    );
    let page = PageOcrInput {
        page_index: 0,
        full_ocr_text: &full,
        tokens: &tokens,
        decoded_barcode: None,
    };
    let extracted = extract_batch_grounded_fields(&[page], *b"EUR", 2, Some(true));
    let iban = extracted
        .iter()
        .find(|e| e.field == "iban")
        .expect("space-grouped IBAN must be extracted");
    assert_eq!(iban.status, ExtractionStatus::Verified);
    assert_eq!(iban.token_span, Some([1, 6]));
    assert_eq!(iban.verbatim_ocr_text, "DE89 3704 0044 0532 0130 00");
    assert_eq!(
        iban.normalized_value,
        Some(NormalizedFieldValue::Identifier {
            value: "DE89370400440532013000".to_owned(),
        })
    );
    assert_eq!(iban.validator_proof, "ISO13616_MOD97_10");
}
