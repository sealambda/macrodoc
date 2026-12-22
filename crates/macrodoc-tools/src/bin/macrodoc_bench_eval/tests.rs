// SPDX-License-Identifier: MPL-2.0

use std::fs;
use std::path::Path;

use macrodoc_ml::{DecodedBarcode, OcrToken};

use super::evaluate_page;
use super::scoring::{
    GroundTruthBarcode, GroundTruthCriticalField, GroundTruthDocument, score_against_ground_truth,
    validate_ocr_tokens_for_eval, validate_td3_mrz_line1, validate_td3_mrz_line2,
};

fn crc32_ieee(data: &[u8]) -> u32 {
    let mut crc = 0xFFFF_FFFFu32;
    for &b in data {
        crc ^= b as u32;
        for _ in 0..8 {
            let mask = (crc & 1).wrapping_neg();
            crc = (crc >> 1) ^ (0xEDB8_8320 & mask);
        }
    }
    !crc
}

fn adler32(data: &[u8]) -> u32 {
    let mut s1 = 1u32;
    let mut s2 = 0u32;
    for &b in data {
        s1 = (s1 + b as u32) % 65521;
        s2 = (s2 + s1) % 65521;
    }
    (s2 << 16) | s1
}

fn push_png_chunk(out: &mut Vec<u8>, ctype: &[u8; 4], data: &[u8]) {
    out.extend_from_slice(&(data.len() as u32).to_be_bytes());
    out.extend_from_slice(ctype);
    out.extend_from_slice(data);
    let mut crc_in = Vec::with_capacity(4 + data.len());
    crc_in.extend_from_slice(ctype);
    crc_in.extend_from_slice(data);
    out.extend_from_slice(&crc32_ieee(&crc_in).to_be_bytes());
}

fn encode_stored_rgb_png(w: u32, h: u32, rgb8: &[u8]) -> Vec<u8> {
    let mut raw = Vec::with_capacity((h as usize) * (1 + (w as usize) * 3));
    for y in 0..h as usize {
        // Alternate filter 0 (None) and filter 1 (Sub) to exercise PNG scanline unfiltering.
        let row = &rgb8[y * (w as usize) * 3..(y + 1) * (w as usize) * 3];
        if y % 2 == 0 {
            raw.push(0);
            raw.extend_from_slice(row);
        } else {
            raw.push(1);
            for (x, &byte) in row.iter().enumerate() {
                let left = x.checked_sub(3).map_or(0, |prev| row[prev]);
                raw.push(byte.wrapping_sub(left));
            }
        }
    }

    let mut zlib = Vec::new();
    zlib.push(0x78);
    zlib.push(0x01);
    for (i, chunk) in raw.chunks(65535).enumerate() {
        let is_last = (i + 1) * 65535 >= raw.len();
        zlib.push(if is_last { 1 } else { 0 });
        let len = chunk.len() as u16;
        zlib.extend_from_slice(&len.to_le_bytes());
        zlib.extend_from_slice(&(!len).to_le_bytes());
        zlib.extend_from_slice(chunk);
    }
    zlib.extend_from_slice(&adler32(&raw).to_be_bytes());

    let mut png = Vec::new();
    png.extend_from_slice(b"\x89PNG\r\n\x1a\n");
    let mut ihdr = Vec::with_capacity(13);
    ihdr.extend_from_slice(&w.to_be_bytes());
    ihdr.extend_from_slice(&h.to_be_bytes());
    ihdr.extend_from_slice(&[8, 2, 0, 0, 0]);
    push_png_chunk(&mut png, b"IHDR", &ihdr);
    push_png_chunk(&mut png, b"IDAT", &zlib);
    push_png_chunk(&mut png, b"IEND", &[]);
    png
}

fn remove_dir_if_exists(dir: &Path) {
    if let Err(err) = fs::remove_dir_all(dir) {
        assert_eq!(
            err.kind(),
            std::io::ErrorKind::NotFound,
            "remove {}: {err}",
            dir.display()
        );
    }
}

fn stamp_bw(buf: &mut [u8], w: u32, mat: &rxing::common::BitMatrix, ox: u32, oy: u32) {
    for y in 0..mat.height() {
        for x in 0..mat.width() {
            let v = if mat.get(x, y) { 12u8 } else { 248u8 };
            let off = (((oy + y) * w + (ox + x)) * 3) as usize;
            buf[off..off + 3].copy_from_slice(&[v, v, v]);
        }
    }
}

#[test]
fn bench_eval_decodes_png_multi_barcodes_and_scores_ground_truth() {
    use rxing::Writer;

    let w = 900u32;
    let h = 600u32;
    let mut rgb = vec![248u8; (w * h * 3) as usize];

    let ean_payload = "4006381333931";
    let qr_payload = "https://macrodoc.local/doc/42";
    let ean_mat = rxing::MultiFormatWriter
        .encode(ean_payload, &rxing::BarcodeFormat::EAN_13, 420, 140)
        .unwrap();
    let qr_mat = rxing::MultiFormatWriter
        .encode(qr_payload, &rxing::BarcodeFormat::QR_CODE, 180, 180)
        .unwrap();
    stamp_bw(&mut rgb, w, &ean_mat, 40, 40);
    stamp_bw(&mut rgb, w, &qr_mat, 600, 320);

    let png_bytes = encode_stored_rgb_png(w, h, &rgb);
    let tmp = std::env::temp_dir().join(format!("macrodoc_bench_eval_{}", std::process::id()));
    remove_dir_if_exists(&tmp);
    fs::create_dir_all(&tmp).unwrap();
    let png_path = tmp.join("page.png");
    let gt_path = tmp.join("gt.json");
    fs::write(&png_path, &png_bytes).unwrap();
    fs::write(
        &gt_path,
        serde_json::to_vec(&serde_json::json!({
            "doc_id": "test_doc",
            "barcodes": [
                {"symbology": "EAN_13", "payload": ean_payload},
                {"symbology": "QR_CODE", "payload": qr_payload}
            ],
            "critical_fields": [
                {"field": "barcode_gtin", "kind": "identifier", "value": ean_payload}
            ]
        }))
        .unwrap(),
    )
    .unwrap();

    let report = evaluate_page(&png_path, Some(&tmp.join("no_models")), Some(&gt_path)).unwrap();
    assert_eq!(report.width_px, w);
    assert_eq!(report.height_px, h);
    assert_eq!(report.ocr_backend, "unavailable");
    let bm = report.barcode_match.unwrap();
    assert_eq!(bm.expected_count, 2);
    assert_eq!(bm.matched_count, 2);
    assert!(bm.missing_payloads.is_empty());
    let cf = report.critical_fields.unwrap();
    assert_eq!(cf.matched_count, 1);
    assert_eq!(cf.hallucinated_count, 0);
    assert_eq!(cf.precision_pct, 100.0);

    remove_dir_if_exists(&tmp);
}

fn build_tokens_from_words(words: &[&str]) -> (String, Vec<OcrToken>) {
    let mut full = String::new();
    let mut toks = Vec::with_capacity(words.len());
    for (i, &w) in words.iter().enumerate() {
        if !full.is_empty() {
            full.push(' ');
        }
        let c0 = full.len();
        full.push_str(w);
        let c1 = full.len();
        toks.push(OcrToken {
            text: w.to_owned(),
            char_offsets: [c0, c1],
            bbox_norm: [0.0, 0.0, 0.5, 0.1],
            reading_order_id: i as u32,
            min_char_confidence: 0.99,
            glare_occluded: false,
            finger_hazard: false,
            perturbation_text_a: Some(w.to_owned()),
            perturbation_text_b: Some(w.to_owned()),
        });
    }
    (full, toks)
}

fn td3_check_char(field: &str) -> char {
    const W: [u32; 3] = [7, 3, 1];
    let mut sum = 0u32;
    for (i, ch) in field.chars().enumerate() {
        let v = match ch {
            '0'..='9' => ch as u32 - '0' as u32,
            'A'..='Z' => ch as u32 - 'A' as u32 + 10,
            '<' => 0,
            _ => panic!("invalid MRZ char {ch}"),
        };
        sum += v * W[i % 3];
    }
    char::from_digit(sum % 10, 10).unwrap()
}

fn build_td3_line2(doc9: &str, dob6: &str, sex: char, exp6: &str) -> String {
    let d_cd = td3_check_char(doc9);
    let b_cd = td3_check_char(dob6);
    let e_cd = td3_check_char(exp6);
    let personal = "<<<<<<<<<<<<<<";
    let p_cd = td3_check_char(personal);
    let comp_in = format!("{doc9}{d_cd}{dob6}{b_cd}{exp6}{e_cd}{personal}{p_cd}");
    let c_cd = td3_check_char(&comp_in);
    format!("{doc9}{d_cd}UTO{dob6}{b_cd}{sex}{exp6}{e_cd}{personal}{p_cd}{c_cd}")
}

#[test]
fn td3_mrz_validation_rejects_corrupted_check_digits_and_line1_checksum_assumption() {
    let mrz1 = "P<UTOSPECIMEN<<TESTER01<<<<<<<<<<<<<<<<<<<<<";
    let mrz2 = build_td3_line2("X50010000", "850412", 'M', "311231");
    assert_eq!(mrz1.len(), 44);
    assert_eq!(mrz2.len(), 44);
    assert!(validate_td3_mrz_line1(mrz1));
    assert!(validate_td3_mrz_line2(&mrz2));

    // Corrupt a single digit in mrz2 without updating check digits -> must fail validation.
    let mut bad_bytes = mrz2.into_bytes();
    bad_bytes[4] = if bad_bytes[4] == b'1' { b'2' } else { b'1' };
    let bad_mrz2 = String::from_utf8(bad_bytes).unwrap();
    assert!(!validate_td3_mrz_line2(&bad_mrz2));
}

fn sample_ground_truth(mrz1: &str, mrz2: &str, expected_ean: &str) -> GroundTruthDocument {
    GroundTruthDocument {
        barcodes: vec![GroundTruthBarcode {
            payload: expected_ean.to_owned(),
        }],
        critical_fields: vec![
            GroundTruthCriticalField {
                field: "invoice_id".to_owned(),
                kind: "identifier".to_owned(),
                value: "TAX-2026-1001".to_owned(),
            },
            GroundTruthCriticalField {
                field: "total_amount".to_owned(),
                kind: "money".to_owned(),
                value: "178.50".to_owned(),
            },
            GroundTruthCriticalField {
                field: "date_iso".to_owned(),
                kind: "iso_date".to_owned(),
                value: "2026-05-12".to_owned(),
            },
            GroundTruthCriticalField {
                field: "mrz_line1".to_owned(),
                kind: "mrz".to_owned(),
                value: mrz1.to_owned(),
            },
            GroundTruthCriticalField {
                field: "mrz_line2".to_owned(),
                kind: "mrz".to_owned(),
                value: mrz2.to_owned(),
            },
            GroundTruthCriticalField {
                field: "ean13".to_owned(),
                kind: "identifier".to_owned(),
                value: expected_ean.to_owned(),
            },
        ],
    }
}

fn sample_ean13_barcode(payload: &str, parity_verified: bool) -> DecodedBarcode {
    DecodedBarcode {
        symbology: "EAN_13".to_owned(),
        raw_payload: payload.to_owned(),
        raw_bytes: None,
        scanline_agreement_count: 5,
        has_mandatory_checksum: true,
        parity_verified,
    }
}

#[test]
fn corrupted_money_date_mrz_line2_and_ean13_are_counted_as_hallucinated() {
    let mrz1 = "P<UTOSPECIMEN<<TESTER01<<<<<<<<<<<<<<<<<<<<<";
    let expected_mrz2 = build_td3_line2("X50010000", "850412", 'M', "311231");
    let corrupted_valid_mrz2 = build_td3_line2("X50010009", "850412", 'M', "311231");
    let expected_ean = "4006381333931";
    let corrupted_valid_ean = "4006381333948"; // Valid GS1 Mod-10 check digit (8), wrong payload.
    let gt = sample_ground_truth(mrz1, &expected_mrz2, expected_ean);

    // 1. Exact tokens + matching barcode -> 100% precision, 0 hallucinated.
    let (ok_text, ok_toks) = build_tokens_from_words(&[
        "Invoice",
        "TAX-2026-1001",
        "Date:",
        "2026-05-12",
        "Total",
        "Payable",
        "178.50",
        "EUR",
        mrz1,
        &expected_mrz2,
    ]);
    let ok_barcodes = vec![sample_ean13_barcode(expected_ean, true)];
    let ok_ext = validate_ocr_tokens_for_eval(&ok_text, &ok_toks, &ok_barcodes);
    let (_, ok_cf) = score_against_ground_truth(&gt, &ok_barcodes, &ok_text, &ok_ext);
    assert_eq!(ok_cf.matched_count, 6);
    assert_eq!(ok_cf.hallucinated_count, 0);
    assert_eq!(ok_cf.precision_pct, 100.0);

    // 2. Corrupted money, date_iso, mrz_line2, and ean13 -> all 4 counted as hallucinated (< 100%).
    let (bad_text, bad_toks) = build_tokens_from_words(&[
        "Invoice",
        "TAX-2026-1001",
        "Date:",
        "2026-05-19",
        "Total",
        "Payable",
        "178.58",
        "EUR",
        mrz1,
        &corrupted_valid_mrz2,
    ]);
    let bad_barcodes = vec![sample_ean13_barcode(corrupted_valid_ean, true)];
    let bad_ext = validate_ocr_tokens_for_eval(&bad_text, &bad_toks, &bad_barcodes);
    let (_, bad_cf) = score_against_ground_truth(&gt, &bad_barcodes, &bad_text, &bad_ext);
    assert_eq!(bad_cf.matched_count, 2); // invoice_id + mrz_line1
    assert_eq!(bad_cf.hallucinated_count, 4); // total_amount, date_iso, mrz_line2, ean13
    assert_eq!(bad_cf.abstained_count, 0);
    assert!(bad_cf.precision_pct < 100.0);

    // 3. Invalid checksum on mrz_line2 and ean13 -> abstained (NeedsReview), 0 hallucinated.
    let mut broken_mrz2_bytes = expected_mrz2.into_bytes();
    broken_mrz2_bytes[43] = if broken_mrz2_bytes[43] == b'9' {
        b'8'
    } else {
        b'9'
    };
    let broken_mrz2 = String::from_utf8(broken_mrz2_bytes).unwrap();
    let (abs_text, abs_toks) = build_tokens_from_words(&[
        "Invoice",
        "TAX-2026-1001",
        "Date:",
        "2026-05-12",
        "Total",
        "Payable",
        "178.50",
        "EUR",
        mrz1,
        &broken_mrz2,
    ]);
    let abs_barcodes = vec![sample_ean13_barcode("4006381333939", false)]; // Invalid GS1 check digit.
    let abs_ext = validate_ocr_tokens_for_eval(&abs_text, &abs_toks, &abs_barcodes);
    let (_, abs_cf) = score_against_ground_truth(&gt, &abs_barcodes, &abs_text, &abs_ext);
    assert_eq!(abs_cf.matched_count, 4);
    assert_eq!(abs_cf.abstained_count, 2);
    assert_eq!(abs_cf.hallucinated_count, 0);
    assert_eq!(abs_cf.precision_pct, 100.0);
}
