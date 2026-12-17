// SPDX-License-Identifier: MPL-2.0

//! Outbox SQLCipher key registry, outbox job queries, network policy, sync capabilities,
//! Git inbox path preview, and outbox flush / Paperless tag control-plane implementations.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Mutex, OnceLock};

use macrodoc_engine::sync_git::{
    DEFAULT_PACK_CIRCUIT_BREAKER_BYTES, GIT_STREAM_WINDOW_BYTES, InboxLayoutConfig,
};
use macrodoc_engine::sync_paperless::{PAPERLESS_NEGOTIATED_MAX_VERSION, PaperlessVersion};
use macrodoc_engine::{
    CELLULAR_IMMEDIATE_MAX_BYTES, FlushSummary, NetworkCondition, OutboxJobState, OutboxManager,
    TargetKind, vault_ops,
};
use macrodoc_imaging::Sha256Digest;
use macrodoc_vault::{MlockedKey32, open_sqlcipher_connection, volatile_zeroize_and_verify};

use crate::{
    FfiControlError, FfiFlushSummary, FfiNetworkPolicy, FfiSyncEngineCapabilities, FfiSyncJobState,
    FfiSyncJobSummary, FfiSyncTargetKind, lock_unpoisoned, normalize_root_path,
};

static OUTBOX_KEYS: OnceLock<Mutex<HashMap<PathBuf, MlockedKey32>>> = OnceLock::new();

pub(crate) fn outbox_keys() -> &'static Mutex<HashMap<PathBuf, MlockedKey32>> {
    OUTBOX_KEYS.get_or_init(|| Mutex::new(HashMap::new()))
}

fn map_outbox_state(state: OutboxJobState) -> FfiSyncJobState {
    match state {
        OutboxJobState::Queued => FfiSyncJobState::Queued,
        OutboxJobState::ReadyForSync => FfiSyncJobState::ReadyForSync,
        OutboxJobState::Uploading => FfiSyncJobState::Uploading,
        OutboxJobState::UploadUncertain => FfiSyncJobState::UploadUncertain,
        OutboxJobState::AwaitingRemoteAck => FfiSyncJobState::AwaitingRemoteAck,
        OutboxJobState::PatchingPostConsume => FfiSyncJobState::PatchingPostConsume,
        OutboxJobState::RetryableWait => FfiSyncJobState::RetryableWait,
        OutboxJobState::TerminalActionRequired => FfiSyncJobState::TerminalActionRequired,
        OutboxJobState::Succeeded => FfiSyncJobState::Succeeded,
        OutboxJobState::Cancelled => FfiSyncJobState::Cancelled,
    }
}

impl From<FlushSummary> for FfiFlushSummary {
    fn from(s: FlushSummary) -> Self {
        Self {
            attempted_count: s.attempted_count,
            succeeded_count: s.succeeded_count,
            deferred_count: s.deferred_count,
            failed_count: s.failed_count,
        }
    }
}

pub(crate) fn open_outbox(
    outbox_root: String,
    mut kek_outbox_db_key_bytes: Vec<u8>,
) -> Result<(), FfiControlError> {
    let root = normalize_root_path(&outbox_root)?;
    if kek_outbox_db_key_bytes.len() != 32 {
        let _ = volatile_zeroize_and_verify(&mut kek_outbox_db_key_bytes);
        return Err(FfiControlError::InvalidConfig(
            "kek_outbox_db_key_bytes must be 32 bytes".to_owned(),
        ));
    }
    let mut raw_key = [0u8; 32];
    raw_key.copy_from_slice(&kek_outbox_db_key_bytes);
    let _ = volatile_zeroize_and_verify(&mut kek_outbox_db_key_bytes);
    let mlocked = MlockedKey32::from_bytes(raw_key);
    let _ = volatile_zeroize_and_verify(&mut raw_key);

    let staged_ingress = root.join("staged_ingress");
    let _ = OutboxManager::open(
        &root,
        &staged_ingress,
        "com.sealambda.macrodoc.outbox.kek.v1",
        mlocked.as_bytes(),
    )
    .map_err(|e| FfiControlError::Unavailable(format!("failed to open outbox: {e}")))?;

    lock_unpoisoned(outbox_keys()).insert(root, mlocked);
    Ok(())
}

pub(crate) fn list_outbox_jobs(
    outbox_root: String,
) -> Result<Vec<FfiSyncJobSummary>, FfiControlError> {
    let root = normalize_root_path(&outbox_root)?;
    let db_path = root.join("outbox.sqlite");
    if !db_path.exists() {
        return Ok(Vec::new());
    }
    let mut key_copy = {
        let keys = lock_unpoisoned(outbox_keys());
        let Some(mlocked) = keys.get(&root) else {
            return Err(FfiControlError::Unavailable(
                "outbox key not registered; call macrodoc_control_open_outbox first".to_owned(),
            ));
        };
        *mlocked.as_bytes()
    };

    let staged_ingress = root.join("staged_ingress");
    let mgr_res = OutboxManager::open_readonly(
        &root,
        &staged_ingress,
        "com.sealambda.macrodoc.outbox.kek.v1",
        &key_copy,
    );
    if let Err(e) = mgr_res {
        let _ = volatile_zeroize_and_verify(&mut key_copy);
        return Err(FfiControlError::Unavailable(format!(
            "failed to open outbox: {e}"
        )));
    }
    let conn_res = open_sqlcipher_connection(&db_path, &key_copy);
    let _ = volatile_zeroize_and_verify(&mut key_copy);
    let conn = conn_res
        .map_err(|e| FfiControlError::Unavailable(format!("failed to open outbox db: {e}")))?;

    let mut stmt = conn
        .prepare(
            "SELECT job_id, doc_id, target_id, target_kind, state, deterministic_filename,
                    attempt_count, last_error_code, last_error_detail
             FROM sync_jobs
             ORDER BY created_at_ms DESC, job_id DESC",
        )
        .map_err(|e| FfiControlError::Unavailable(format!("outbox query failed: {e}")))?;
    let rows = stmt
        .query_map([], |r| {
            let target_kind_str: String = r.get(3)?;
            let state_str: String = r.get(4)?;
            let err_code: Option<String> = r.get(7)?;
            let err_detail: Option<String> = r.get(8)?;
            let target_kind = match TargetKind::parse(&target_kind_str) {
                Some(TargetKind::GitInbox) => FfiSyncTargetKind::GitInbox,
                _ => FfiSyncTargetKind::PaperlessNgx,
            };
            let state = OutboxJobState::parse(&state_str)
                .map(map_outbox_state)
                .unwrap_or(FfiSyncJobState::Queued);
            Ok(FfiSyncJobSummary {
                job_id: r.get(0)?,
                doc_id: r.get(1)?,
                target_id: r.get(2)?,
                target_kind,
                state,
                deterministic_filename: r.get(5)?,
                attempt_count: r.get::<_, i64>(6)?.max(0) as u32,
                last_error: err_detail.or(err_code),
            })
        })
        .map_err(|e| FfiControlError::Unavailable(format!("outbox query failed: {e}")))?;

    let mut jobs = Vec::new();
    for row in rows {
        jobs.push(
            row.map_err(|e| {
                FfiControlError::Unavailable(format!("outbox row decode failed: {e}"))
            })?,
        );
    }
    Ok(jobs)
}

pub(crate) fn evaluate_sync_network_policy(
    payload_bytes: u64,
    is_tun0_vpn: bool,
) -> FfiNetworkPolicy {
    // Network policy: <= 5 MiB permits Wi-Fi or Cellular; > 5 MiB requires un-metered Wi-Fi (even under tun0).
    let cellular_cond = NetworkCondition {
        connected: true,
        unmetered: false,
        under_vpn_tun0: is_tun0_vpn,
    };
    let metered_cellular_allowed = cellular_cond.allows_payload(payload_bytes);
    FfiNetworkPolicy {
        payload_bytes,
        is_tun0_vpn,
        requires_unmetered_wifi: !metered_cellular_allowed,
        metered_cellular_allowed,
    }
}

pub(crate) fn sync_capabilities(
    paperless_server_version: Option<String>,
) -> FfiSyncEngineCapabilities {
    let inline_custom_fields = paperless_server_version
        .as_deref()
        .and_then(PaperlessVersion::parse)
        .is_some_and(PaperlessVersion::supports_inline_post_document_custom_fields);
    FfiSyncEngineCapabilities {
        paperless_max_api_version: PAPERLESS_NEGOTIATED_MAX_VERSION,
        paperless_inline_custom_fields_supported: inline_custom_fields,
        git_stream_window_bytes: GIT_STREAM_WINDOW_BYTES as u64,
        git_pack_circuit_breaker_bytes: DEFAULT_PACK_CIRCUIT_BREAKER_BYTES as u64,
        cellular_immediate_max_bytes: CELLULAR_IMMEDIATE_MAX_BYTES,
    }
}

pub(crate) fn preview_git_inbox_relpath(
    doc_date_iso: String,
    slug: String,
    pdf_sha256_hex: String,
    flat_inbox: bool,
) -> Result<String, FfiControlError> {
    let digest = Sha256Digest::from_hex(&pdf_sha256_hex)
        .map_err(|e| FfiControlError::InvalidIdentifier(e.to_string()))?;
    let layout = InboxLayoutConfig {
        flat_inbox,
        emit_json_sidecar: false,
        emit_markdown_sidecar: false,
    };
    layout
        .deterministic_pdf_relpath(&doc_date_iso, &slug, &digest)
        .map_err(|e| FfiControlError::InvalidIdentifier(e.to_string()))
}

pub(crate) fn flush_outbox(
    vault_root: String,
    outbox_root: String,
    target_configs_json: String,
    connected: bool,
    unmetered_wifi: bool,
    is_tun0_vpn: bool,
) -> Result<FfiFlushSummary, FfiControlError> {
    let v_root = normalize_root_path(&vault_root)?;
    let o_root = normalize_root_path(&outbox_root)?;

    let mut kek_outbox = {
        let keys = lock_unpoisoned(outbox_keys());
        let Some(mlocked) = keys.get(&o_root) else {
            return Err(FfiControlError::Unavailable(
                "outbox key not registered; call macrodoc_control_open_outbox first".to_owned(),
            ));
        };
        *mlocked.as_bytes()
    };

    let res = vault_ops::flush_outbox(
        &v_root,
        &o_root,
        &kek_outbox,
        &target_configs_json,
        connected,
        unmetered_wifi,
        is_tun0_vpn,
    )
    .map(Into::into)
    .map_err(Into::into);
    let _ = volatile_zeroize_and_verify(&mut kek_outbox);
    res
}

pub(crate) fn create_paperless_tag_approved(
    target_config_json: String,
    tag_name: String,
) -> Result<i64, FfiControlError> {
    vault_ops::create_paperless_tag_approved(&target_config_json, &tag_name).map_err(Into::into)
}
