// SPDX-License-Identifier: MPL-2.0

//! Two-plane mobile FFI boundary:
//! - Data plane ([`frame_plane`] and [`android_jni`]): zero-copy hardware buffer, vault RAM/FD
//!   streaming, Hold-to-Compare, and POSIX FD `extern "C"` ABI (`include/macrodoc_frame_ffi.h`)
//!   plus direct Rust Android `JNI` exports.
//! - Control plane (`uniffi`): `< 10 Hz`, paginated `<= 64 KiB` metadata, gallery queries,
//!   document inspector/curation, model-pack status, and sync outbox commands. Zero pixels,
//!   tensors, displacement grids, or PDF bytes ever cross `RustBuffer`.

pub mod android_jni;
pub mod android_vault_jni;
pub mod frame_plane;

mod control_curation;
mod control_outbox;
mod control_packs;
mod control_vault;
#[cfg(test)]
mod tests;

use std::path::PathBuf;
use std::sync::{Mutex, MutexGuard, PoisonError};

use macrodoc_engine::VaultOpError;
use macrodoc_imaging::{DocUlid, sanitize_git_relpath};

#[cfg(test)]
pub(crate) use control_packs::{MODELS_ROOT_TEST_MUTEX, bump_models_epoch, models_root_lock};
pub(crate) use control_packs::{current_models_epoch, current_models_root};
#[cfg(test)]
pub(crate) use control_vault::parse_uuid_16;

// All `#[derive(uniffi::*)]` wire types and `#[uniffi::export]` wrappers stay at the crate root
// so `module_path!()` remains `macrodoc_ffi` and generated Swift/Kotlin checksums stay stable.
uniffi::setup_scaffolding!();

pub(crate) fn lock_unpoisoned<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

pub(crate) fn normalize_root_path(raw: &str) -> Result<PathBuf, FfiControlError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(FfiControlError::InvalidConfig(
            "root path must be non-empty".to_owned(),
        ));
    }
    let path = PathBuf::from(trimmed);
    if let Ok(canon) = std::fs::canonicalize(&path) {
        return Ok(canon);
    }
    // Canonicalize the longest existing ancestor so symlinked prefixes (/tmp -> /private/tmp,
    // /var -> /private/var on macOS) match consistently before & after directory creation.
    let mut cur = path.as_path();
    let mut tail = Vec::new();
    while let Some(parent) = cur.parent() {
        if let Some(name) = cur.file_name() {
            tail.push(name.to_os_string());
        }
        if parent.as_os_str().is_empty() {
            break;
        }
        if let Ok(mut canon) = std::fs::canonicalize(parent) {
            for comp in tail.into_iter().rev() {
                canon.push(comp);
            }
            return Ok(canon);
        }
        cur = parent;
    }
    Ok(path)
}

#[derive(Debug, thiserror::Error, uniffi::Error)]
pub enum FfiControlError {
    #[error("invalid identifier: {0}")]
    InvalidIdentifier(String),
    #[error("configuration rejected: {0}")]
    InvalidConfig(String),
    #[error("vault is locked; unlock with SEP or StrongBox first")]
    VaultLocked,
    #[error("operation unavailable: {0}")]
    Unavailable(String),
}

impl From<VaultOpError> for FfiControlError {
    fn from(err: VaultOpError) -> Self {
        match err {
            VaultOpError::InvalidIdentifier(m) => Self::InvalidIdentifier(m),
            VaultOpError::InvalidConfig(m) => Self::InvalidConfig(m),
            VaultOpError::VaultLocked => Self::VaultLocked,
            VaultOpError::Unavailable(m) => Self::Unavailable(m),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, uniffi::Enum)]
pub enum FfiCaptureProfile {
    ProfileAMrc,
    ProfileBForensic,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, uniffi::Enum)]
pub enum FfiDocumentOrigin {
    Scan,
    ImportPdf,
    ImportImage,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, uniffi::Enum)]
pub enum FfiExtractionStatus {
    Verified,
    CandidatePrefill,
    NeedsReview,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, uniffi::Enum)]
pub enum FfiFieldReviewState {
    Machine,
    UserConfirmed,
    UserEdited,
    UserDismissed,
}

#[derive(Debug, Clone, PartialEq, Eq, uniffi::Enum)]
pub enum FfiFieldReviewAction {
    Confirm,
    Edit { value: String },
    Dismiss,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, uniffi::Enum)]
pub enum FfiSyncTargetKind {
    PaperlessNgx,
    GitInbox,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, uniffi::Enum)]
pub enum FfiSyncJobState {
    Queued,
    ReadyForSync,
    Uploading,
    UploadUncertain,
    AwaitingRemoteAck,
    PatchingPostConsume,
    RetryableWait,
    TerminalActionRequired,
    Succeeded,
    Cancelled,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, uniffi::Enum)]
pub enum FfiModelPackKind {
    CoreCv,
    OcrBase,
}

#[derive(Debug, Clone, uniffi::Record)]
pub struct FfiEngineMetadata {
    pub abi_version: String,
    pub dirty_rss_ceiling_mib: u32,
}

#[derive(Debug, Clone, uniffi::Record)]
pub struct FfiBatchManifest {
    pub session_ulid: String,
    pub page_count: u32,
    pub profile: FfiCaptureProfile,
}

#[derive(Debug, Clone, uniffi::Record)]
pub struct FfiVaultStatus {
    pub unlocked: bool,
    pub document_count: u64,
    pub evicted_count: u64,
    pub resident_blob_bytes: u64,
    pub recovery_configured: bool,
}

#[derive(Debug, Clone, Default, uniffi::Record)]
pub struct FfiDocumentQueryFilter {
    pub query: String,
    pub needs_review_only: bool,
    pub has_barcode_only: bool,
    pub tag: Option<String>,
    pub origin: Option<FfiDocumentOrigin>,
    pub date_from: Option<String>,
    pub date_to: Option<String>,
    pub min_amount_minor: Option<i64>,
    pub max_amount_minor: Option<i64>,
    pub currency: Option<String>,
    pub reference_date_iso: Option<String>,
    pub cursor_doc_date: Option<String>,
    pub cursor_doc_rowid: Option<i64>,
    pub limit: u32,
}

#[derive(Debug, Clone, uniffi::Record)]
pub struct FfiDocumentListItem {
    pub doc_rowid: i64,
    pub doc_id: String,
    pub title: String,
    pub doc_date: String,
    pub page_count: u32,
    pub origin: FfiDocumentOrigin,
    pub has_embedded_af: bool,
    pub has_digital_sig: bool,
    pub local_pdf_resident: bool,
    pub has_page1_preview: bool,
    pub needs_review: bool,
    pub ocr_pending: bool,
    pub tags: Vec<String>,
    pub primary_total_display: Option<String>,
    pub snippet: String,
    pub rrf_score: f64,
}

#[derive(Debug, Clone, uniffi::Record)]
pub struct FfiDocumentQueryPage {
    pub items: Vec<FfiDocumentListItem>,
    pub next_cursor_doc_date: Option<String>,
    pub next_cursor_doc_rowid: Option<i64>,
    pub has_more: bool,
}

#[derive(Debug, Clone, uniffi::Record)]
pub struct FfiExtractedFieldView {
    pub field_id: i64,
    pub field_kind: String,
    pub status: FfiExtractionStatus,
    pub review_state: FfiFieldReviewState,
    pub verbatim_ocr_span: String,
    pub user_override_value: Option<String>,
    pub currency_code: Option<String>,
    pub amount_minor_units: Option<i64>,
    pub decimal_scale: Option<i64>,
    pub norm_date: Option<String>,
    pub norm_code: Option<String>,
    pub page_num: u32,
    pub validator_passed: String,
    pub reviewed_at_ms: Option<i64>,
}

#[derive(Debug, Clone, uniffi::Record)]
pub struct FfiBarcodeView {
    pub barcode_id: i64,
    pub page_num: u32,
    pub symbology: String,
    pub raw_payload: String,
    pub has_raw_bytes: bool,
    pub has_mandatory_checksum: bool,
    pub parity_verified: bool,
}

#[derive(Debug, Clone, uniffi::Record)]
pub struct FfiDocumentDetail {
    pub doc_id: String,
    pub title: String,
    pub slug: String,
    pub doc_date: String,
    pub correspondent_name: Option<String>,
    pub doc_type_name: Option<String>,
    pub page_count: u32,
    pub origin: FfiDocumentOrigin,
    pub has_embedded_af: bool,
    pub has_digital_sig: bool,
    pub local_pdf_resident: bool,
    pub pdf_bytes_len: u64,
    pub sync_filename_stem: Option<String>,
    pub created_at_ms: i64,
    pub updated_at_ms: i64,
    pub tags: Vec<String>,
    pub needs_review: bool,
    pub ocr_pending: bool,
    pub fields: Vec<FfiExtractedFieldView>,
    pub barcodes: Vec<FfiBarcodeView>,
    pub page_preview_available: Vec<bool>,
}

#[derive(Debug, Clone, Default, uniffi::Record)]
pub struct FfiMetadataUpdateRequest {
    pub title: Option<String>,
    pub doc_date: Option<String>,
    pub correspondent_name: Option<String>,
    pub doc_type_name: Option<String>,
    pub tags: Option<Vec<String>>,
}

#[derive(Debug, Clone, uniffi::Record)]
pub struct FfiDeleteDocumentOutcome {
    pub deleted: bool,
    pub tombstoned_blobs: u32,
    pub reclaimed_bytes: u64,
}

#[derive(Debug, Clone, uniffi::Record)]
pub struct FfiSyncTargetRef {
    pub target_id: String,
    pub target_kind: FfiSyncTargetKind,
}

#[derive(Debug, Clone, uniffi::Record)]
pub struct FfiSearchHit {
    pub doc_id: String,
    pub title: String,
    pub doc_date: String,
    pub snippet: String,
    pub rrf_score: f64,
    pub local_pdf_resident: bool,
    pub needs_review: bool,
}

#[derive(Debug, Clone, uniffi::Record)]
pub struct FfiSyncJobSummary {
    pub job_id: String,
    pub doc_id: String,
    pub target_id: String,
    pub target_kind: FfiSyncTargetKind,
    pub state: FfiSyncJobState,
    pub deterministic_filename: String,
    pub attempt_count: u32,
    pub last_error: Option<String>,
}

#[derive(Debug, Clone, uniffi::Record)]
pub struct FfiModelPackStatus {
    pub kind: FfiModelPackKind,
    pub pack_id: String,
    pub installed: bool,
    pub total_bytes: u64,
}

#[derive(Debug, Clone, uniffi::Record)]
pub struct FfiPackPairingInfo {
    pub catalog_url: String,
    pub pubkey_minisign: String,
    pub host: String,
    pub port: u16,
}

#[derive(Debug, Clone, uniffi::Record)]
pub struct FfiLanPackCatalogEntry {
    pub pack_id: String,
    pub kind: FfiModelPackKind,
    pub spdx_license: String,
    pub archive_url: String,
    pub manifest_url: String,
    pub archive_sha256: String,
    pub archive_bytes: u64,
    pub installed: bool,
}

#[derive(Debug, Clone, uniffi::Record)]
pub struct FfiPackInstallResult {
    pub pack_id: String,
    pub kind: FfiModelPackKind,
    pub file_count: u32,
    pub total_bytes: u64,
    pub archive_sha256: String,
}

#[derive(Debug, Clone, uniffi::Record)]
pub struct FfiNetworkPolicy {
    pub payload_bytes: u64,
    pub is_tun0_vpn: bool,
    pub requires_unmetered_wifi: bool,
    pub metered_cellular_allowed: bool,
}

#[derive(Debug, Clone, uniffi::Record)]
pub struct FfiSyncEngineCapabilities {
    pub paperless_max_api_version: u8,
    pub paperless_inline_custom_fields_supported: bool,
    pub git_stream_window_bytes: u64,
    pub git_pack_circuit_breaker_bytes: u64,
    pub cellular_immediate_max_bytes: u64,
}

#[derive(Debug, Clone, uniffi::Record)]
pub struct FfiSaveBatchSpec {
    pub batch_uuid: String,
    pub title: String,
    pub doc_date_iso: String,
    pub sync_target: Option<FfiSyncTargetRef>,
    pub locale_currency: Option<String>,
    pub locale_hint_dmy: Option<bool>,
    pub origin: Option<FfiDocumentOrigin>,
}

#[derive(Debug, Clone, uniffi::Record)]
pub struct FfiCommitSummary {
    pub doc_id: String,
    pub pdf_sha256: String,
    pub job_id: Option<String>,
    pub deterministic_filename: Option<String>,
    pub plaintext_bytes: u64,
    pub staging_wiped: bool,
}

#[derive(Debug, Clone, uniffi::Record)]
pub struct FfiFlushSummary {
    pub attempted_count: u32,
    pub succeeded_count: u32,
    pub deferred_count: u32,
    pub failed_count: u32,
}

#[derive(Debug, Clone, uniffi::Record)]
pub struct FfiSweepSummary {
    pub staging_files_removed: u64,
    pub staged_rows_deleted: u64,
    pub orphan_blobs_removed: u64,
    pub outbox_part_files_removed: u64,
    pub reclaimed_bytes: u64,
}

#[derive(Debug, Clone, uniffi::Record)]
pub struct FfiRestoredBackupMeta {
    pub vault_uuid_hex: String,
    pub created_at_ms: i64,
    pub cas_blob_count: u64,
    pub has_vault_db: bool,
    pub k_vault_bytes: Vec<u8>,
}

#[uniffi::export]
pub fn macrodoc_control_metadata() -> FfiEngineMetadata {
    let _ = macrodoc_vault::ensure_custom_provider_linked();
    FfiEngineMetadata {
        abi_version: env!("CARGO_PKG_VERSION").to_owned(),
        dirty_rss_ceiling_mib: (macrodoc_engine::PHASE3_DIRTY_RSS_CEILING_BYTES / (1024 * 1024))
            as u32,
    }
}

#[uniffi::export]
pub fn macrodoc_control_new_batch_manifest(
    profile: FfiCaptureProfile,
    page_count: u32,
) -> Result<FfiBatchManifest, FfiControlError> {
    if page_count == 0 {
        return Err(FfiControlError::InvalidConfig(
            "page_count must be >= 1".to_owned(),
        ));
    }
    Ok(FfiBatchManifest {
        session_ulid: DocUlid::new().to_string(),
        page_count,
        profile,
    })
}

#[uniffi::export]
pub fn macrodoc_control_sanitize_git_relpath(raw: String) -> Result<String, FfiControlError> {
    sanitize_git_relpath(&raw).map_err(|e| FfiControlError::InvalidIdentifier(e.to_string()))
}

#[uniffi::export]
pub fn macrodoc_control_unlock_vault(
    vault_root: String,
    vault_uuid_hex: String,
    k_vault_bytes: Vec<u8>,
) -> Result<FfiVaultStatus, FfiControlError> {
    control_vault::unlock_vault(vault_root, vault_uuid_hex, k_vault_bytes)
}

#[uniffi::export]
pub fn macrodoc_control_vault_status(
    vault_root: String,
) -> Result<FfiVaultStatus, FfiControlError> {
    control_vault::vault_status(vault_root)
}

#[uniffi::export]
pub fn macrodoc_control_lock_vault(vault_root: String) -> Result<(), FfiControlError> {
    control_vault::lock_vault(vault_root)
}

#[uniffi::export]
pub fn macrodoc_control_query_documents(
    vault_root: String,
    filter: FfiDocumentQueryFilter,
) -> Result<FfiDocumentQueryPage, FfiControlError> {
    control_curation::query_documents(vault_root, filter)
}

#[uniffi::export]
pub fn macrodoc_control_list_vault_tags(
    vault_root: String,
) -> Result<Vec<String>, FfiControlError> {
    control_curation::list_vault_tags(vault_root)
}

#[uniffi::export]
pub fn macrodoc_control_get_document_detail(
    vault_root: String,
    doc_id: String,
) -> Result<Option<FfiDocumentDetail>, FfiControlError> {
    control_curation::get_document_detail(vault_root, doc_id)
}

#[uniffi::export]
pub fn macrodoc_control_update_document_metadata(
    vault_root: String,
    doc_id: String,
    update: FfiMetadataUpdateRequest,
) -> Result<FfiDocumentDetail, FfiControlError> {
    control_curation::update_document_metadata(vault_root, doc_id, update)
}

#[uniffi::export]
pub fn macrodoc_control_review_extracted_field(
    vault_root: String,
    doc_id: String,
    field_id: i64,
    action: FfiFieldReviewAction,
) -> Result<FfiDocumentDetail, FfiControlError> {
    control_curation::review_extracted_field(vault_root, doc_id, field_id, action)
}

#[uniffi::export]
pub fn macrodoc_control_delete_document(
    vault_root: String,
    doc_id: String,
) -> Result<FfiDeleteDocumentOutcome, FfiControlError> {
    control_curation::delete_document(vault_root, doc_id)
}

#[uniffi::export]
pub fn macrodoc_control_enqueue_document_sync(
    vault_root: String,
    outbox_root: String,
    doc_id: String,
    target: FfiSyncTargetRef,
) -> Result<FfiSyncJobSummary, FfiControlError> {
    control_curation::enqueue_document_sync(vault_root, outbox_root, doc_id, target)
}

#[uniffi::export]
pub fn macrodoc_control_suggest_share_filename(title: String, doc_date: String) -> String {
    control_curation::suggest_share_filename(title, doc_date)
}

#[uniffi::export]
pub fn macrodoc_control_cancel_legacy_placeholder_outbox_jobs(
    outbox_root: String,
) -> Result<u32, FfiControlError> {
    control_curation::cancel_legacy_placeholder_outbox_jobs(outbox_root)
}

#[uniffi::export]
pub fn macrodoc_control_search_vault(
    vault_root: String,
    query: String,
    limit: u32,
) -> Result<Vec<FfiSearchHit>, FfiControlError> {
    control_vault::search_vault(vault_root, query, limit)
}

#[uniffi::export]
pub fn macrodoc_control_open_outbox(
    outbox_root: String,
    kek_outbox_db_key_bytes: Vec<u8>,
) -> Result<(), FfiControlError> {
    control_outbox::open_outbox(outbox_root, kek_outbox_db_key_bytes)
}

#[uniffi::export]
pub fn macrodoc_control_list_outbox_jobs(
    outbox_root: String,
) -> Result<Vec<FfiSyncJobSummary>, FfiControlError> {
    control_outbox::list_outbox_jobs(outbox_root)
}

#[uniffi::export]
pub fn macrodoc_control_evaluate_sync_network_policy(
    payload_bytes: u64,
    is_tun0_vpn: bool,
) -> FfiNetworkPolicy {
    control_outbox::evaluate_sync_network_policy(payload_bytes, is_tun0_vpn)
}

#[uniffi::export]
pub fn macrodoc_control_sync_capabilities(
    paperless_server_version: Option<String>,
) -> FfiSyncEngineCapabilities {
    control_outbox::sync_capabilities(paperless_server_version)
}

#[uniffi::export]
pub fn macrodoc_control_preview_git_inbox_relpath(
    doc_date_iso: String,
    slug: String,
    pdf_sha256_hex: String,
    flat_inbox: bool,
) -> Result<String, FfiControlError> {
    control_outbox::preview_git_inbox_relpath(doc_date_iso, slug, pdf_sha256_hex, flat_inbox)
}

#[uniffi::export]
pub fn macrodoc_control_list_model_packs(
    models_root: String,
) -> Result<Vec<FfiModelPackStatus>, FfiControlError> {
    control_packs::list_model_packs(models_root)
}

#[uniffi::export]
pub fn macrodoc_control_set_models_root(models_root: String) -> Result<(), FfiControlError> {
    control_packs::set_models_root(models_root)
}

#[uniffi::export]
pub fn macrodoc_control_parse_pack_pairing_uri(
    uri: String,
) -> Result<FfiPackPairingInfo, FfiControlError> {
    control_packs::parse_pack_pairing_uri(uri)
}

#[uniffi::export]
pub fn macrodoc_control_fetch_lan_pack_catalog(
    catalog_url: String,
    pubkey_minisign: String,
) -> Result<Vec<FfiLanPackCatalogEntry>, FfiControlError> {
    control_packs::fetch_lan_pack_catalog(catalog_url, pubkey_minisign)
}

#[uniffi::export]
pub fn macrodoc_control_install_pack_from_lan(
    models_root: String,
    catalog_url: String,
    pack_id: String,
    pubkey_minisign: String,
) -> Result<FfiPackInstallResult, FfiControlError> {
    control_packs::install_pack_from_lan(models_root, catalog_url, pack_id, pubkey_minisign)
}

#[uniffi::export]
pub fn macrodoc_control_install_pack_from_file(
    models_root: String,
    archive_path: String,
    manifest_path: String,
    pubkey_minisign: String,
) -> Result<FfiPackInstallResult, FfiControlError> {
    control_packs::install_pack_from_file(models_root, archive_path, manifest_path, pubkey_minisign)
}

#[uniffi::export]
pub fn macrodoc_control_verify_model_pack(
    models_root: String,
    pack_id: String,
) -> Result<FfiModelPackStatus, FfiControlError> {
    control_packs::verify_model_pack(models_root, pack_id)
}

#[uniffi::export]
pub fn macrodoc_control_remove_model_pack(
    models_root: String,
    pack_id: String,
) -> Result<bool, FfiControlError> {
    control_packs::remove_model_pack(models_root, pack_id)
}

#[uniffi::export]
pub fn macrodoc_control_save_batch(
    engine_handle: u64,
    vault_root: String,
    outbox_root: Option<String>,
    spec: FfiSaveBatchSpec,
) -> Result<FfiCommitSummary, FfiControlError> {
    control_vault::save_batch(engine_handle, vault_root, outbox_root, spec)
}

#[uniffi::export]
pub fn macrodoc_control_sweep_orphans(
    vault_root: String,
    outbox_root: String,
    min_age_secs: u64,
) -> Result<FfiSweepSummary, FfiControlError> {
    control_vault::sweep_orphans(vault_root, outbox_root, min_age_secs)
}

#[uniffi::export]
pub fn macrodoc_control_ingress_public_key(vault_root: String) -> Result<Vec<u8>, FfiControlError> {
    control_vault::ingress_public_key(vault_root)
}

#[uniffi::export]
pub fn macrodoc_control_flush_outbox(
    vault_root: String,
    outbox_root: String,
    target_configs_json: String,
    connected: bool,
    unmetered_wifi: bool,
    is_tun0_vpn: bool,
) -> Result<FfiFlushSummary, FfiControlError> {
    control_outbox::flush_outbox(
        vault_root,
        outbox_root,
        target_configs_json,
        connected,
        unmetered_wifi,
        is_tun0_vpn,
    )
}

#[uniffi::export]
pub fn macrodoc_control_drain_hpke_ingress(
    vault_root: String,
    outbox_root: String,
) -> Result<u32, FfiControlError> {
    control_vault::drain_hpke_ingress(vault_root, outbox_root)
}

#[uniffi::export]
pub fn macrodoc_control_drain_hpke_ingress_dir(
    vault_root: String,
    outbox_root: String,
    ingress_dir: String,
) -> Result<u32, FfiControlError> {
    control_vault::drain_hpke_ingress_dir(vault_root, outbox_root, ingress_dir)
}

#[uniffi::export]
pub fn macrodoc_control_export_vault_pdf(
    vault_root: String,
    doc_id: String,
    out_path: String,
) -> Result<u64, FfiControlError> {
    control_vault::export_vault_pdf(vault_root, doc_id, out_path)
}

#[uniffi::export]
pub fn macrodoc_control_export_recovery_backup(
    vault_root: String,
    kek_recovery_hex: String,
    out_path: String,
) -> Result<(), FfiControlError> {
    control_vault::export_recovery_backup(vault_root, kek_recovery_hex, out_path)
}

#[uniffi::export]
pub fn macrodoc_control_restore_recovery_backup(
    vault_root: String,
    kek_recovery_hex: String,
    backup_path: String,
) -> Result<FfiRestoredBackupMeta, FfiControlError> {
    control_vault::restore_recovery_backup(vault_root, kek_recovery_hex, backup_path)
}

#[uniffi::export]
pub fn macrodoc_control_create_paperless_tag_approved(
    target_config_json: String,
    tag_name: String,
) -> Result<i64, FfiControlError> {
    control_outbox::create_paperless_tag_approved(target_config_json, tag_name)
}
