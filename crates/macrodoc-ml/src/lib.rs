// SPDX-License-Identifier: MPL-2.0

//! Offline `PP-OCRv5` (`ort` `default-features = false` + `memory.enable_memory_arena_shrinkage = "cpu:0"`),
//! two-perturbation calibrated `CTC` consensus, `rxing` multi-scanline barcode gate,
//! deterministic `GroundedExtraction` anti-hallucination validators, and local SHA-256
//! verification for installed model packs (`core-cv`, `ppocrv5-base`; pack signing and LAN
//! installation live in `macrodoc-engine::model_packs`).

#![forbid(unsafe_code)]

pub mod barcode_gate;
pub mod grounded_validators;
pub mod model_registry;
pub mod ocr_pipeline;
pub mod ort_runtime;

pub use barcode_gate::{
    DecodedBarcode, decode_barcodes_with_consensus, format_has_mandatory_checksum,
};
pub use grounded_validators::{
    AmountWitness, ExtractionStatus, GroundedExtraction, NormalizedFieldValue, PageOcrInput,
    TokenSpanError, extract_barcode_field, extract_batch_grounded_fields, parse_strict_minor_units,
    validate_amount_equation, validate_check_digit_iban, validate_check_digit_luhn,
    validate_date_token, validate_gs1_mod10, validate_mrz_icao9303,
    validate_pointer_and_confidence, validate_token_span_slice,
};
pub use model_registry::{
    ExpectedPackFile, InstalledPackRecord, ModelPackError, ModelPackKind, OnnxModelKind,
    VerifiedInstalledPack, list_installed_packs, remove_installed_pack,
    resolve_verified_model_file, validate_pack_id_clean, verify_file_sha256, verify_installed_pack,
};
pub use ocr_pipeline::{
    CTC_CONFIDENCE_THRESHOLD, OcrCharBox, OcrDetSession, OcrPipelineError, OcrRecSession,
    OcrSessionConfig, OcrToken, TwoPerturbationResult, decode_ctc_greedy_calibrated,
    evaluate_two_perturbation_consensus, line_has_candidate_extraction_token, softmax_temperature,
};
pub use ort_runtime::{
    DOC_LAYOUT_STATIC_HW, DOCSEG_INPUT_SHAPE, DOCSEG_OUT_HW, DocLayoutSession, DocSegOutcome,
    DocSegOutput, DocSegSession, LayoutDetection, OrtRuntimeConfig, OrtRuntimeError, UVDOC_GRID_HW,
    UVDOC_INPUT_SHAPE, UvDocOutput, UvDocSession, build_docseg_ycrcb_hp,
    configure_ort_session_builder, filter_figure_exclusions_against_ocr, init_ort_environment,
    load_verified_onnx_session_from_root, resize_rgb8_to_chw_f32, resolve_ort_dylib_path,
    run_docseg_or_geometric_fallback,
};
