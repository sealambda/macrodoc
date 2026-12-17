// SPDX-License-Identifier: MPL-2.0

//! Core application orchestration across thirteen modules:
//! - [`capture_contracts`]: single-owner orientation, sensor-aware FOV, and auto-shutter state machine.
//! - [`page_pipeline`]: single shipped capture-to-`PDF/A-3u` band-streaming pipeline & Hold-to-Compare.
//! - [`document_record`]: canonical `macrodoc.record.v1` JSON payload embedded as `/AF` `macrodoc.json`.
//! - [`pdf_scrub`]: lossless `PDF/A-3u -> PDF/A-2u` clean-share metadata scrubber for Macrodoc scans.
//! - [`image_import`]: EXIF-stripped image import (`fileImporter` / `OpenDocument` / ShareExt `MDOCIMG1`).
//! - [`memory_governor`]: OS-pressure memory and thermal backpressure state machine.
//! - [`model_packs`]: signed out-of-Git model-pack verification, LAN mirror fetch, and atomic install.
//! - [`outbox`]: persistent after-first-unlock (`AFU`) upload queue with forward-secure payload shredding.
//! - [`transport_tls`]: hardened in-process `reqwest` + `rustls` (`aws-lc-rs`) transport and DNS SSRF guard.
//! - [`pdf_import`]: sandboxed `hayro-syntax` structural PDF audit and preview decoding.
//! - [`vault_ops`]: `batch_uuid`-idempotent vault persistence, HPKE ingress draining, and backup workflows.
//! - [`sync_paperless`] & [`sync_git`]: `Paperless-ngx` API v10/v9 and stateless `Git Smart HTTP(S) + LFS` clients.

#![forbid(unsafe_code)]

pub mod capture_contracts;
pub mod document_record;
pub mod image_import;
pub mod memory_governor;
pub mod model_packs;
pub mod outbox;
pub mod page_pipeline;
pub mod pdf_import;
pub mod pdf_scrub;
pub mod sync_git;
pub mod sync_paperless;
pub mod transport_tls;
pub mod vault_ops;

pub use capture_contracts::{
    AutoShutterDecision, AutoShutterFrameInput, AutoShutterMachine, HIGH_RES_SHORT_EDGE_MIN_PX,
    ImuRateSample, RotationDeg, ShutterGuidance, display_dims_for_sensor,
    display_quad_to_sensor_px, display_quad_to_sensor_uv, display_uv_to_sensor_uv,
    fov_uses_15x_roi, is_valid_display_quad, quad_area_norm, recommended_roi_scale,
    resolve_center_roi, rotate_rgb8_to_display_rgba8, sensor_quad_to_display_uv,
    sensor_uv_to_display_uv, upright_full_frame_quad_sensor_uv,
};
pub use document_record::{
    BarcodeRecordV1, CaptureProvenanceV1, DOCUMENT_RECORD_SCHEMA_V1, DocumentRecordBuildInput,
    DocumentRecordV1, MACRODOC_RECORD_DESCRIPTION, MACRODOC_RECORD_FILENAME, MACRODOC_RECORD_MIME,
    PageRecordV1, ReviewHazardV1, VerifiedExtractionV1, round4,
};
pub use image_import::{
    IMPORT_IMAGE_MAGIC, MAX_IMPORT_IMAGE_EDGE_PX, MAX_IMPORT_IMAGE_PIXELS,
    ingest_rgb8_image_to_vault, parse_import_image_blob,
};
pub use memory_governor::{
    GovernorError, MemoryGovernor, PHASE3_DIRTY_RSS_CEILING_BYTES, PipelinePhase,
};
pub use model_packs::{
    DEFAULT_MAX_PACK_UNCOMPRESSED_BYTES, ExpectedPackFile, InstalledPackRecord,
    LanMirrorDescriptor, MAX_ARCHIVE_FILE_BYTES, ModelPackError, ModelPackKind, OnnxModelKind,
    PackCatalogDocument, PackCatalogEntry, PackInstallDescriptor, PackPairingInfo, PackSignature,
    PackSigningKey, PackVerifyingKey, VerifiedInstalledPack, build_deterministic_tar_zst,
    built_in_pack_catalog, fetch_and_install_pack_from_lan_mirror, fetch_lan_pack_catalog,
    fetch_lan_pack_catalog_blocking, install_pack_from_lan_blocking,
    install_pack_from_tar_zst_bytes, install_pack_from_tar_zst_file, list_installed_packs,
    parse_pairing_uri, remove_installed_pack, resolve_verified_model_file, validate_pack_id_clean,
    verify_file_sha256, verify_installed_pack, verify_pack_signature_for_digest,
    verify_pack_signature_for_pack,
};
pub use outbox::{
    CELLULAR_IMMEDIATE_MAX_BYTES, EnqueueOutboxRequest, NetworkCondition, OUTBOX_PAYLOAD_TTL_MS,
    OutboxError, OutboxJobState, OutboxManager, OutboxSyncMeta, SyncJobRecord, TargetKind,
    compute_full_jitter_backoff_secs, parse_retry_after_secs,
};
pub use page_pipeline::{
    BatchPipelineConfig, ILLUM_H, ILLUM_W, MlPipelineOptions, OCR_PENDING_TAG,
    OCR_REVIEW_NEEDED_TAG, PageCaptureInput, PageSource, PipelineError, PipelineOutput,
    PipelineRuntime, PreparedPageJob, RESIDENT_BATCH_SOURCE_CAP_BYTES, SPOOL_STRIP_ROWS,
    SpooledSourceStrip, build_page_illumination, downsample_rgb8_box, execute_prepared_pipeline,
    fit_page_dims, grid_in_proxy_space, prepare_page_from_rgb8, render_aligned_compare_pair_rgba8,
    run_rgb8_pages_pipeline, run_rgb8_pages_pipeline_with_options, spool_rgb8_strips,
};
#[cfg(not(any(target_os = "ios", target_os = "android")))]
pub use pdf_import::inspect_and_import_pdf;
pub use pdf_import::{
    DangerousActionMode, ImportedPageRaster, MAX_COMPRESSION_BOMB_RATIO, MAX_IMPORT_PAGES,
    MAX_IMPORT_PDF_BYTES, MAX_IMPORT_STREAM_BYTES, PdfImportAudit, PdfImportError,
    extract_associated_file_bytes, inspect_and_audit_pdf, inspect_and_render_first_page_preview,
};
pub use pdf_scrub::{PdfScrubError, PdfScrubMode, scrub_macrodoc_pdf_to_2u};
pub use transport_tls::{
    HomeServerTlsProfile, SsrfPolicy, SsrfSafeDnsResolver, TransportTlsError,
    build_hardened_reqwest_client, compute_cert_spki_pin_sha256, extract_x509_spki_der,
    validate_outbound_https_url, validate_outbound_https_url_with_policy, validate_resolved_ip,
};
pub use vault_ops::{
    CommitSummary, FlushSummary, RestoredBackupMeta, SaveBatchArgs, SaveSyncTarget, SweepSummary,
    VaultOpError, cancel_document_sync_jobs, cancel_legacy_placeholder_outbox_jobs,
    create_paperless_tag_approved, drain_hpke_ingress, drain_hpke_ingress_dir,
    enqueue_document_sync, export_recovery_backup, flush_outbox, parse_uuid_16,
    read_vault_page_preview_webp, read_vault_pdf_bytes, restore_recovery_backup, save_batch,
    sweep_orphans,
};
