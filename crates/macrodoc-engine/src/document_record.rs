// SPDX-License-Identifier: MPL-2.0

//! Canonical embedded `macrodoc.record.v1` JSON payload (`PDF/A-3u` `/AF` `macrodoc.json`).
//!
//! Carries strictly immutable capture facts:
//! - Capture geometry, DPI, OCR status, and `created_at` sourced from the exact PDF timestamp.
//! - Lossless decoded barcodes (preserving raw `rxing` `BYTE_SEGMENTS` hex for binary symbologies).
//! - Verified grounded extractions (`ExtractionStatus::Verified` ONLY).
//! - Value-free review hazards (`ExtractionStatus::NeedsReview` ONLY).
//!
//! `ExtractionStatus::CandidatePrefill` is structurally excluded so unverified OCR prefills can
//! never leak into archival PDF attachments.

use macrodoc_imaging::{CaptureProfile, ExtractionStatus, format_utc_iso8601};
use macrodoc_ml::{DecodedBarcode, GroundedExtraction, NormalizedFieldValue};
use serde::{Deserialize, Serialize};

pub const DOCUMENT_RECORD_SCHEMA_V1: &str = "macrodoc.record.v1";
pub const MACRODOC_RECORD_FILENAME: &str = "macrodoc.json";
pub const MACRODOC_RECORD_MIME: &str = "application/json";
pub const MACRODOC_RECORD_DESCRIPTION: &str = "Macrodoc grounded capture metadata v1";

/// Rounds a finite `f32` deterministically to 4 decimal places (`1e-4`), clamping `-0.0` to `0.0`.
#[must_use]
pub fn round4(val: f32) -> f32 {
    if !val.is_finite() {
        return 0.0;
    }
    let rounded = (f64::from(val) * 10_000.0).round() / 10_000.0;
    if rounded == 0.0 { 0.0 } else { rounded as f32 }
}

fn round4_bbox(bbox: [f32; 4]) -> [f32; 4] {
    [
        round4(bbox[0]),
        round4(bbox[1]),
        round4(bbox[2]),
        round4(bbox[3]),
    ]
}

fn encode_hex_lower(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for &b in bytes {
        out.push(char::from(HEX[usize::from(b >> 4)]));
        out.push(char::from(HEX[usize::from(b & 0x0f)]));
    }
    out
}

fn profile_str(profile: CaptureProfile) -> &'static str {
    match profile {
        CaptureProfile::ProfileAMrc => "profile_a_mrc",
        CaptureProfile::ProfileBForensic => "profile_b_forensic",
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PageRecordV1 {
    pub page_num: usize,
    pub width_px: u32,
    pub height_px: u32,
    pub glare_occluded: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CaptureProvenanceV1 {
    pub created_at: String,
    pub profile: String,
    pub dpi: u32,
    pub page_count: usize,
    pub ocr_status: String,
    pub min_det_j: f32,
    pub boundary_simple: bool,
    pub jbig2_roundtrip_xor_zero: bool,
    pub glare_occluded: bool,
    pub pages: Vec<PageRecordV1>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BarcodeRecordV1 {
    pub page_num: usize,
    pub symbology: String,
    pub raw_payload: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub raw_bytes_hex: Option<String>,
    pub has_mandatory_checksum: bool,
    pub parity_verified: bool,
    pub scanline_agreement_count: u32,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct VerifiedExtractionV1 {
    pub field: String,
    pub page_num: usize,
    pub normalized_value: NormalizedFieldValue,
    pub verbatim_ocr_text: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub token_span: Option<[usize; 2]>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub char_offsets: Option<[usize; 2]>,
    pub bbox_norm: [f32; 4],
    pub min_confidence: f32,
    pub validator_proof: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ReviewHazardV1 {
    pub field: String,
    pub page_num: usize,
    pub bbox_norm: [f32; 4],
    pub glare_or_crease_hazard: bool,
    pub reason: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DocumentRecordV1 {
    pub schema: String,
    pub capture: CaptureProvenanceV1,
    pub barcodes: Vec<BarcodeRecordV1>,
    pub verified_extractions: Vec<VerifiedExtractionV1>,
    pub review_hazards: Vec<ReviewHazardV1>,
}

pub struct DocumentRecordBuildInput<'a> {
    pub timestamp_utc_secs: i64,
    pub profile: CaptureProfile,
    pub dpi: u32,
    pub ocr_pending: bool,
    pub min_det_j: f32,
    pub boundary_simple: bool,
    pub jbig2_roundtrip_xor_zero: bool,
    pub pages: Vec<PageRecordV1>,
    pub decoded_barcodes: &'a [Option<DecodedBarcode>],
    pub extractions: &'a [GroundedExtraction],
}

impl DocumentRecordV1 {
    #[must_use]
    pub fn from_pipeline(input: DocumentRecordBuildInput<'_>) -> Self {
        let glare_occluded = input.pages.iter().any(|p| p.glare_occluded);
        let capture = CaptureProvenanceV1 {
            created_at: format_utc_iso8601(input.timestamp_utc_secs),
            profile: profile_str(input.profile).to_owned(),
            dpi: input.dpi,
            page_count: input.pages.len(),
            ocr_status: if input.ocr_pending {
                "pending".to_owned()
            } else {
                "completed".to_owned()
            },
            min_det_j: round4(input.min_det_j),
            boundary_simple: input.boundary_simple,
            jbig2_roundtrip_xor_zero: input.jbig2_roundtrip_xor_zero,
            glare_occluded,
            pages: input.pages,
        };

        let mut barcodes = Vec::new();
        for (idx, maybe_bc) in input.decoded_barcodes.iter().enumerate() {
            if let Some(bc) = maybe_bc {
                barcodes.push(BarcodeRecordV1 {
                    page_num: idx + 1,
                    symbology: bc.symbology.clone(),
                    raw_payload: bc.raw_payload.clone(),
                    raw_bytes_hex: bc.raw_bytes.as_deref().map(encode_hex_lower),
                    has_mandatory_checksum: bc.has_mandatory_checksum,
                    parity_verified: bc.parity_verified,
                    scanline_agreement_count: bc.scanline_agreement_count,
                });
            }
        }

        let mut verified_extractions = Vec::new();
        let mut review_hazards = Vec::new();
        for ext in input.extractions {
            match ext.status {
                ExtractionStatus::Verified => {
                    if let Some(norm) = ext.normalized_value.clone() {
                        verified_extractions.push(VerifiedExtractionV1 {
                            field: ext.field.clone(),
                            page_num: ext.page_index + 1,
                            normalized_value: norm,
                            verbatim_ocr_text: ext.verbatim_ocr_text.clone(),
                            token_span: ext.token_span,
                            char_offsets: ext.char_offsets,
                            bbox_norm: round4_bbox(ext.bbox_norm),
                            min_confidence: round4(ext.min_char_ocr_confidence),
                            validator_proof: ext.validator_proof.clone(),
                        });
                    }
                }
                ExtractionStatus::NeedsReview => {
                    review_hazards.push(ReviewHazardV1 {
                        field: ext.field.clone(),
                        page_num: ext.page_index + 1,
                        bbox_norm: round4_bbox(ext.bbox_norm),
                        glare_or_crease_hazard: ext.glare_or_crease_hazard,
                        reason: ext.validator_proof.clone(),
                    });
                }
                // Unverified UI prefills are strictly excluded from archival PDF attachments.
                ExtractionStatus::CandidatePrefill => {}
            }
        }

        Self {
            schema: DOCUMENT_RECORD_SCHEMA_V1.to_owned(),
            capture,
            barcodes,
            verified_extractions,
            review_hazards,
        }
    }

    pub fn to_canonical_json_bytes(&self) -> Result<Vec<u8>, serde_json::Error> {
        serde_json::to_vec(self)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn document_record_excludes_candidate_prefill_and_roundtrips_tagged_values() {
        let extractions = vec![
            GroundedExtraction {
                field: "total_amount".to_owned(),
                status: ExtractionStatus::Verified,
                token_span: Some([1, 2]),
                char_offsets: Some([6, 12]),
                page_index: 0,
                bbox_norm: [0.123456, 0.234567, 0.54321, 0.29876],
                verbatim_ocr_text: "42.50".to_owned(),
                min_char_ocr_confidence: 0.987654,
                glare_or_crease_hazard: false,
                normalized_value: Some(NormalizedFieldValue::Money {
                    amount_minor_units: 4250,
                    decimal_scale: 2,
                    currency: "EUR".to_owned(),
                }),
                validator_proof: "SUM_LINES_EQUALS_TOTAL".to_owned(),
            },
            GroundedExtraction {
                field: "invoice_date".to_owned(),
                status: ExtractionStatus::Verified,
                token_span: Some([0, 0]),
                char_offsets: Some([0, 10]),
                page_index: 0,
                bbox_norm: [0.1, 0.1, 0.3, 0.14],
                verbatim_ocr_text: "2026-12-16".to_owned(),
                min_char_ocr_confidence: 0.99123,
                glare_or_crease_hazard: false,
                normalized_value: Some(NormalizedFieldValue::IsoDate {
                    value: "2026-12-16".to_owned(),
                }),
                validator_proof: "ISO8601_CAL".to_owned(),
            },
            GroundedExtraction {
                field: "total_amount".to_owned(),
                status: ExtractionStatus::CandidatePrefill,
                token_span: Some([3, 3]),
                char_offsets: Some([15, 22]),
                page_index: 0,
                bbox_norm: [0.2, 0.3, 0.4, 0.35],
                verbatim_ocr_text: "999.99".to_owned(),
                min_char_ocr_confidence: 0.95,
                glare_or_crease_hazard: false,
                normalized_value: Some(NormalizedFieldValue::Money {
                    amount_minor_units: 99_999,
                    decimal_scale: 2,
                    currency: "EUR".to_owned(),
                }),
                validator_proof: "UNVERIFIED_KEYWORD_PREFILL".to_owned(),
            },
            GroundedExtraction {
                field: "glare_hazard".to_owned(),
                status: ExtractionStatus::NeedsReview,
                token_span: None,
                char_offsets: None,
                page_index: 0,
                bbox_norm: [0.0, 0.0, 1.0, 1.0],
                verbatim_ocr_text: "SECRET_UNVERIFIED_GUESS".to_owned(),
                min_char_ocr_confidence: 0.0,
                glare_or_crease_hazard: true,
                normalized_value: None,
                validator_proof: "GLARE_OCCLUDED_OVERRIDE_NEEDS_REVIEW".to_owned(),
            },
        ];
        let barcodes = vec![Some(DecodedBarcode {
            symbology: "AZTEC".to_owned(),
            raw_payload: "#UT01".to_owned(),
            raw_bytes: Some(vec![0x23, 0x55, 0x54, 0x00, 0xff]),
            has_mandatory_checksum: true,
            parity_verified: true,
            scanline_agreement_count: 1,
        })];

        let rec = DocumentRecordV1::from_pipeline(DocumentRecordBuildInput {
            timestamp_utc_secs: 1_765_843_200,
            profile: CaptureProfile::ProfileAMrc,
            dpi: 400,
            ocr_pending: false,
            min_det_j: 0.876543,
            boundary_simple: true,
            jbig2_roundtrip_xor_zero: true,
            pages: vec![PageRecordV1 {
                page_num: 1,
                width_px: 2048,
                height_px: 2560,
                glare_occluded: true,
            }],
            decoded_barcodes: &barcodes,
            extractions: &extractions,
        });

        let json_bytes = rec.to_canonical_json_bytes().unwrap();
        let json_str = std::str::from_utf8(&json_bytes).unwrap();
        assert!(
            !json_str.contains("999.99") && !json_str.contains("UNVERIFIED_KEYWORD_PREFILL"),
            "CandidatePrefill must never appear in macrodoc.json: {json_str}"
        );
        assert!(
            !json_str.contains("SECRET_UNVERIFIED_GUESS"),
            "NeedsReview hazards must be value-free: {json_str}"
        );
        assert!(json_str.contains("\"raw_bytes_hex\":\"23555400ff\""));
        assert!(json_str.contains("\"kind\":\"iso_date\""));
        assert!(json_str.contains("\"kind\":\"money\""));

        let decoded: DocumentRecordV1 = serde_json::from_slice(&json_bytes).unwrap();
        assert_eq!(decoded, rec);
        assert_eq!(decoded.capture.min_det_j, 0.8765);
        assert_eq!(decoded.verified_extractions.len(), 2);
        assert_eq!(decoded.verified_extractions[0].min_confidence, 0.9877);
        assert_eq!(
            decoded.verified_extractions[0].bbox_norm,
            [0.1235, 0.2346, 0.5432, 0.2988]
        );
        assert_eq!(decoded.review_hazards.len(), 1);
    }
}
