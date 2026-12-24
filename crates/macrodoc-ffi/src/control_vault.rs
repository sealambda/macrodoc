// SPDX-License-Identifier: MPL-2.0

//! Vault session keyring lifecycle, hybrid search, crash-safe batch commit, HPKE ingress drain,
//! orphan sweep, PDF export, and recovery backup export/restore control-plane implementations.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};

use macrodoc_engine::vault_ops::SaveSyncTarget;
use macrodoc_engine::{
    CommitSummary, OCR_PENDING_TAG, OCR_REVIEW_NEEDED_TAG, RestoredBackupMeta, SweepSummary,
    TargetKind, vault_ops,
};
use macrodoc_vault::rusqlite::{OptionalExtension, params};
use macrodoc_vault::{
    CasStore, DocumentOrigin, VaultSessionKeyring, hybrid_search_rrf, open_vault_db,
    random_bytes_32, volatile_zeroize_and_verify,
};

use crate::control_curation::map_origin_to_domain;
use crate::control_outbox::outbox_keys;
use crate::{
    FfiCommitSummary, FfiControlError, FfiRestoredBackupMeta, FfiSaveBatchSpec, FfiSearchHit,
    FfiSweepSummary, FfiSyncTargetKind, FfiVaultStatus, frame_plane, lock_unpoisoned,
    normalize_root_path,
};

static VAULT_SESSIONS: OnceLock<Mutex<HashMap<PathBuf, VaultSessionKeyring>>> = OnceLock::new();

fn vault_sessions() -> &'static Mutex<HashMap<PathBuf, VaultSessionKeyring>> {
    VAULT_SESSIONS.get_or_init(|| Mutex::new(HashMap::new()))
}

pub(crate) fn is_vault_unlocked(root: &Path) -> bool {
    lock_unpoisoned(vault_sessions())
        .get(root)
        .is_some_and(VaultSessionKeyring::is_unlocked)
}

pub(crate) fn copy_unlocked_db_key(root: &Path) -> Option<[u8; 32]> {
    let sessions = lock_unpoisoned(vault_sessions());
    let keyring = sessions.get(root)?;
    if !keyring.is_unlocked() {
        return None;
    }
    keyring.k_db().ok().copied()
}

pub(crate) fn copy_unlocked_db_cas_keys(root: &Path) -> Option<([u8; 32], [u8; 32])> {
    let sessions = lock_unpoisoned(vault_sessions());
    let keyring = sessions.get(root)?;
    if !keyring.is_unlocked() {
        return None;
    }
    let k_db = *keyring.k_db().ok()?;
    let k_cas = *keyring.k_cas().ok()?;
    Some((k_db, k_cas))
}

fn map_ffi_target_kind(kind: FfiSyncTargetKind) -> TargetKind {
    match kind {
        FfiSyncTargetKind::PaperlessNgx => TargetKind::PaperlessNgx,
        FfiSyncTargetKind::GitInbox => TargetKind::GitInbox,
    }
}

fn parse_locale_currency(raw: Option<&str>) -> Option<[u8; 3]> {
    let s = raw?.trim();
    if s.len() != 3 || !s.bytes().all(|b| b.is_ascii_alphabetic()) {
        return None;
    }
    let up = s.to_ascii_uppercase();
    let b = up.as_bytes();
    Some([b[0], b[1], b[2]])
}

impl From<CommitSummary> for FfiCommitSummary {
    fn from(s: CommitSummary) -> Self {
        Self {
            doc_id: s.doc_id,
            pdf_sha256: s.pdf_sha256,
            job_id: s.job_id,
            deterministic_filename: s.deterministic_filename,
            plaintext_bytes: s.plaintext_bytes,
            staging_wiped: s.staging_wiped,
        }
    }
}

impl From<SweepSummary> for FfiSweepSummary {
    fn from(s: SweepSummary) -> Self {
        Self {
            staging_files_removed: s.staging_files_removed,
            staged_rows_deleted: s.staged_rows_deleted,
            orphan_blobs_removed: s.orphan_blobs_removed,
            outbox_part_files_removed: s.outbox_part_files_removed,
            reclaimed_bytes: s.reclaimed_bytes,
        }
    }
}

impl From<RestoredBackupMeta> for FfiRestoredBackupMeta {
    fn from(m: RestoredBackupMeta) -> Self {
        Self {
            vault_uuid_hex: m.vault_uuid_hex,
            created_at_ms: m.created_at_ms,
            cas_blob_count: m.cas_blob_count,
            has_vault_db: m.has_vault_db,
            k_vault_bytes: m.k_vault_bytes,
        }
    }
}

pub(crate) fn parse_uuid_16(raw_hex: &str) -> Result<[u8; 16], FfiControlError> {
    vault_ops::parse_uuid_16(raw_hex).map_err(Into::into)
}

fn has_recovery_backup(vault_root: &Path) -> bool {
    let candidates = [
        vault_root.join("vault.mdocbackup"),
        vault_root.join("recovery.mdocbackup"),
    ];
    if candidates.iter().any(|p| p.is_file()) {
        return true;
    }
    for dir in [vault_root.to_path_buf(), vault_root.join("recovery")] {
        if let Ok(entries) = std::fs::read_dir(dir) {
            for entry in entries.flatten() {
                let path = entry.path();
                if path.extension().and_then(|e| e.to_str()) == Some("mdocbackup") && path.is_file()
                {
                    return true;
                }
            }
        }
    }
    false
}

fn query_vault_status(
    vault_root: &Path,
    k_db: &[u8; 32],
    recovery_configured: bool,
) -> Result<FfiVaultStatus, FfiControlError> {
    let db_path = vault_root.join("db/macrodoc.sqlite");
    let conn = open_vault_db(&db_path, k_db)
        .map_err(|e| FfiControlError::Unavailable(format!("failed to open vault db: {e}")))?;
    let (document_count, evicted_count): (i64, i64) = conn
        .query_row(
            "SELECT count(*), COALESCE(SUM(CASE WHEN local_pdf_resident = 0 THEN 1 ELSE 0 END), 0)
             FROM documents",
            [],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .map_err(|e| FfiControlError::Unavailable(format!("vault status query failed: {e}")))?;
    let resident_blob_bytes: i64 = conn
        .query_row(
            "SELECT COALESCE(SUM(cipher_bytes), 0) FROM cas_blobs WHERE state = 'COMMITTED'",
            [],
            |r| r.get(0),
        )
        .map_err(|e| FfiControlError::Unavailable(format!("CAS status query failed: {e}")))?;
    Ok(FfiVaultStatus {
        unlocked: true,
        document_count: document_count.max(0) as u64,
        evicted_count: evicted_count.max(0) as u64,
        resident_blob_bytes: resident_blob_bytes.max(0) as u64,
        recovery_configured,
    })
}

pub(crate) fn unlock_vault(
    vault_root: String,
    vault_uuid_hex: String,
    mut k_vault_bytes: Vec<u8>,
) -> Result<FfiVaultStatus, FfiControlError> {
    let root = normalize_root_path(&vault_root)?;
    let vault_uuid = parse_uuid_16(&vault_uuid_hex)?;
    if k_vault_bytes.len() != 32 {
        let _ = volatile_zeroize_and_verify(&mut k_vault_bytes);
        return Err(FfiControlError::InvalidConfig(
            "k_vault_bytes must be 32 bytes".to_owned(),
        ));
    }
    let mut k_vault = random_bytes_32().map_err(|e| FfiControlError::Unavailable(e.to_string()))?;
    k_vault.copy_from_slice(&k_vault_bytes);
    let _ = volatile_zeroize_and_verify(&mut k_vault_bytes);

    let keyring = VaultSessionKeyring::unlock(vault_uuid, k_vault);
    let k_db = keyring.k_db().map_err(|_| FfiControlError::VaultLocked)?;
    let recovery_configured = has_recovery_backup(&root);
    let status = query_vault_status(&root, k_db, recovery_configured)?;
    // Crash recovery: sweep stale CAS staging files non-fatally (never block vault unlock on sweep error).
    if let Ok(cas) = CasStore::new(&root) {
        cas.startup_sweep_older_than(std::time::Duration::from_secs(60))
            .ok();
    }
    lock_unpoisoned(vault_sessions()).insert(root, keyring);
    Ok(status)
}

pub(crate) fn vault_status(vault_root: String) -> Result<FfiVaultStatus, FfiControlError> {
    let root = normalize_root_path(&vault_root)?;
    let recovery_configured = has_recovery_backup(&root);
    let mut sessions = lock_unpoisoned(vault_sessions());
    if let Some(keyring) = sessions.get(&root)
        && keyring.is_unlocked()
        && let Ok(k_db) = keyring.k_db()
    {
        return query_vault_status(&root, k_db, recovery_configured);
    }
    sessions.remove(&root);
    Ok(FfiVaultStatus {
        unlocked: false,
        document_count: 0,
        evicted_count: 0,
        resident_blob_bytes: 0,
        recovery_configured,
    })
}

pub(crate) fn lock_vault(vault_root: String) -> Result<(), FfiControlError> {
    let root = normalize_root_path(&vault_root)?;
    // The session goes first: a data-plane read in progress checks it before it hands out bytes.
    let removed = lock_unpoisoned(vault_sessions()).remove(&root);
    if let Some(mut keyring) = removed {
        if let Ok(k_db) = keyring.k_db() {
            let db_path = root.join("db/macrodoc.sqlite");
            if db_path.is_file()
                && let Ok(conn) = open_vault_db(&db_path, k_db)
            {
                conn.execute_batch("PRAGMA wal_checkpoint(TRUNCATE);").ok();
            }
        }
        let _ = keyring.on_screen_lock();
    }
    Ok(())
}

pub(crate) fn search_vault(
    vault_root: String,
    query: String,
    limit: u32,
) -> Result<Vec<FfiSearchHit>, FfiControlError> {
    let root = normalize_root_path(&vault_root)?;
    let k_db = {
        let sessions = lock_unpoisoned(vault_sessions());
        let Some(keyring) = sessions.get(&root) else {
            return Err(FfiControlError::VaultLocked);
        };
        if !keyring.is_unlocked() {
            return Err(FfiControlError::VaultLocked);
        }
        *keyring.k_db().map_err(|_| FfiControlError::VaultLocked)?
    };

    let db_path = root.join("db/macrodoc.sqlite");
    let conn = open_vault_db(&db_path, &k_db)
        .map_err(|e| FfiControlError::Unavailable(format!("failed to open vault db: {e}")))?;
    let raw_hits = hybrid_search_rrf(&conn, &query, limit.max(1) as usize)
        .map_err(|e| FfiControlError::Unavailable(format!("vault search failed: {e}")))?;

    let mut out = Vec::with_capacity(raw_hits.len());
    for hit in raw_hits {
        let snippet: String = conn
            .query_row(
                "SELECT substr(ocr_plain_text, 1, 160)
                 FROM document_pages
                 WHERE doc_id = ?1
                 ORDER BY page_num ASC
                 LIMIT 1",
                params![hit.doc_id],
                |r| r.get(0),
            )
            .optional()
            .map_err(|e| FfiControlError::Unavailable(format!("snippet query failed: {e}")))?
            .unwrap_or_default();
        let has_review_tag: i64 = conn
            .query_row(
                "SELECT EXISTS(
                    SELECT 1 FROM document_tags
                    WHERE doc_id = ?1 AND tag IN (?2, ?3)
                )",
                params![hit.doc_id, OCR_REVIEW_NEEDED_TAG, OCR_PENDING_TAG],
                |r| r.get(0),
            )
            .map_err(|e| FfiControlError::Unavailable(format!("tag query failed: {e}")))?;
        let has_review_field: i64 = conn
            .query_row(
                "SELECT EXISTS(
                    SELECT 1 FROM extracted_fields
                    WHERE doc_id = ?1 AND status = 'NEEDS_REVIEW' AND review_state = 'machine'
                )",
                params![hit.doc_id],
                |r| r.get(0),
            )
            .map_err(|e| FfiControlError::Unavailable(format!("field review query failed: {e}")))?;
        let needs_review = has_review_field != 0 || has_review_tag != 0;

        out.push(FfiSearchHit {
            doc_id: hit.doc_id,
            title: hit.title,
            doc_date: hit.doc_date,
            snippet,
            rrf_score: hit.rrf_score,
            local_pdf_resident: hit.local_pdf_resident,
            needs_review,
        });
    }
    Ok(out)
}

pub(crate) fn save_batch(
    engine_handle: u64,
    vault_root: String,
    outbox_root: Option<String>,
    spec: FfiSaveBatchSpec,
) -> Result<FfiCommitSummary, FfiControlError> {
    let v_root = normalize_root_path(&vault_root)?;
    let o_root = match outbox_root.as_deref() {
        Some(raw) if !raw.trim().is_empty() => Some(normalize_root_path(raw)?),
        _ => None,
    };

    let (mut k_db, mut k_cas) =
        copy_unlocked_db_cas_keys(&v_root).ok_or(FfiControlError::VaultLocked)?;

    let sync_target = spec.sync_target.map(|t| SaveSyncTarget {
        target_id: t.target_id,
        target_kind: map_ffi_target_kind(t.target_kind),
    });
    let mut kek_outbox_opt: Option<[u8; 32]> = if sync_target.is_some() {
        let Some(ref o_path) = o_root else {
            let _ = volatile_zeroize_and_verify(&mut k_db);
            let _ = volatile_zeroize_and_verify(&mut k_cas);
            return Err(FfiControlError::InvalidConfig(
                "outbox_root is required when sync_target is set".to_owned(),
            ));
        };
        let keys = lock_unpoisoned(outbox_keys());
        let Some(mlocked) = keys.get(o_path) else {
            let _ = volatile_zeroize_and_verify(&mut k_db);
            let _ = volatile_zeroize_and_verify(&mut k_cas);
            return Err(FfiControlError::Unavailable(
                "outbox key not registered; call macrodoc_control_open_outbox first".to_owned(),
            ));
        };
        Some(*mlocked.as_bytes())
    } else {
        None
    };

    let locale_currency = parse_locale_currency(spec.locale_currency.as_deref());
    let locale_hint_dmy = spec.locale_hint_dmy;
    let origin = spec
        .origin
        .map(map_origin_to_domain)
        .unwrap_or(DocumentOrigin::Scan);

    let res = vault_ops::save_batch(
        vault_ops::SaveBatchArgs {
            vault_root: &v_root,
            outbox_root: o_root.as_deref(),
            k_db: &k_db,
            k_cas: &k_cas,
            kek_outbox: kek_outbox_opt.as_ref(),
            batch_uuid: &spec.batch_uuid,
            title: &spec.title,
            doc_date_iso: &spec.doc_date_iso,
            sync_target,
            origin,
        },
        |title| {
            frame_plane::export_active_batch_pipeline_output(
                engine_handle,
                title,
                locale_currency,
                locale_hint_dmy,
            )
        },
        || frame_plane::clear_engine_active_batch(engine_handle),
    )
    .map(Into::into)
    .map_err(Into::into);
    let _ = volatile_zeroize_and_verify(&mut k_db);
    let _ = volatile_zeroize_and_verify(&mut k_cas);
    if let Some(ref mut k) = kek_outbox_opt {
        let _ = volatile_zeroize_and_verify(k);
    }
    res
}

pub(crate) fn sweep_orphans(
    vault_root: String,
    outbox_root: String,
    min_age_secs: u64,
) -> Result<FfiSweepSummary, FfiControlError> {
    let v_root = normalize_root_path(&vault_root)?;
    let o_root = normalize_root_path(&outbox_root)?;
    let mut k_db_opt = copy_unlocked_db_key(&v_root);
    let res = vault_ops::sweep_orphans(&v_root, &o_root, k_db_opt.as_ref(), min_age_secs)
        .map(Into::into)
        .map_err(Into::into);
    if let Some(ref mut k) = k_db_opt {
        let _ = volatile_zeroize_and_verify(k);
    }
    res
}

pub(crate) fn ingress_public_key(vault_root: String) -> Result<Vec<u8>, FfiControlError> {
    let v_root = normalize_root_path(&vault_root)?;
    let sessions = lock_unpoisoned(vault_sessions());
    let Some(keyring) = sessions.get(&v_root) else {
        return Err(FfiControlError::VaultLocked);
    };
    let pk = keyring
        .pk_ingress()
        .map_err(|_| FfiControlError::VaultLocked)?;
    Ok(pk.to_vec())
}

pub(crate) fn drain_hpke_ingress(
    vault_root: String,
    outbox_root: String,
) -> Result<u32, FfiControlError> {
    let v_root = normalize_root_path(&vault_root)?;
    let o_root = normalize_root_path(&outbox_root)?;
    let (mut k_db, mut k_cas, mut sk_ingress) = {
        let sessions = lock_unpoisoned(vault_sessions());
        let Some(keyring) = sessions.get(&v_root) else {
            return Err(FfiControlError::VaultLocked);
        };
        if !keyring.is_unlocked() {
            return Err(FfiControlError::VaultLocked);
        }
        let db = *keyring.k_db().map_err(|_| FfiControlError::VaultLocked)?;
        let cas = *keyring.k_cas().map_err(|_| FfiControlError::VaultLocked)?;
        let sk = *keyring
            .sk_ingress()
            .map_err(|_| FfiControlError::VaultLocked)?;
        (db, cas, sk)
    };
    let res = vault_ops::drain_hpke_ingress(&v_root, &o_root, &k_db, &k_cas, &sk_ingress)
        .map_err(Into::into);
    let _ = volatile_zeroize_and_verify(&mut k_db);
    let _ = volatile_zeroize_and_verify(&mut k_cas);
    let _ = volatile_zeroize_and_verify(&mut sk_ingress);
    res
}

pub(crate) fn drain_hpke_ingress_dir(
    vault_root: String,
    outbox_root: String,
    ingress_dir: String,
) -> Result<u32, FfiControlError> {
    let v_root = normalize_root_path(&vault_root)?;
    let o_root = normalize_root_path(&outbox_root)?;
    let i_dir = normalize_root_path(&ingress_dir)?;
    let (mut k_db, mut k_cas, mut sk_ingress) = {
        let sessions = lock_unpoisoned(vault_sessions());
        let Some(keyring) = sessions.get(&v_root) else {
            return Err(FfiControlError::VaultLocked);
        };
        if !keyring.is_unlocked() {
            return Err(FfiControlError::VaultLocked);
        }
        let db = *keyring.k_db().map_err(|_| FfiControlError::VaultLocked)?;
        let cas = *keyring.k_cas().map_err(|_| FfiControlError::VaultLocked)?;
        let sk = *keyring
            .sk_ingress()
            .map_err(|_| FfiControlError::VaultLocked)?;
        (db, cas, sk)
    };
    let res =
        vault_ops::drain_hpke_ingress_dir(&v_root, &o_root, &i_dir, &k_db, &k_cas, &sk_ingress)
            .map_err(Into::into);
    let _ = volatile_zeroize_and_verify(&mut k_db);
    let _ = volatile_zeroize_and_verify(&mut k_cas);
    let _ = volatile_zeroize_and_verify(&mut sk_ingress);
    res
}

pub(crate) fn export_vault_pdf(
    vault_root: String,
    doc_id: String,
    out_path: String,
) -> Result<u64, FfiControlError> {
    let v_root = normalize_root_path(&vault_root)?;
    let trimmed_out = out_path.trim();
    if trimmed_out.is_empty() {
        return Err(FfiControlError::InvalidConfig(
            "out_path must be non-empty".to_owned(),
        ));
    }
    let out_p = PathBuf::from(trimmed_out);
    let (mut k_db, mut k_cas) = {
        let sessions = lock_unpoisoned(vault_sessions());
        let Some(keyring) = sessions.get(&v_root) else {
            return Err(FfiControlError::VaultLocked);
        };
        if !keyring.is_unlocked() {
            return Err(FfiControlError::VaultLocked);
        }
        let db = *keyring.k_db().map_err(|_| FfiControlError::VaultLocked)?;
        let cas = *keyring.k_cas().map_err(|_| FfiControlError::VaultLocked)?;
        (db, cas)
    };
    let res =
        vault_ops::export_vault_pdf(&v_root, &k_db, &k_cas, &doc_id, &out_p).map_err(Into::into);
    let _ = volatile_zeroize_and_verify(&mut k_db);
    let _ = volatile_zeroize_and_verify(&mut k_cas);
    res
}

pub(crate) fn export_recovery_backup(
    vault_root: String,
    kek_recovery_hex: String,
    out_path: String,
) -> Result<(), FfiControlError> {
    let v_root = normalize_root_path(&vault_root)?;
    let out_p = PathBuf::from(out_path.trim());
    if out_path.trim().is_empty() {
        return Err(FfiControlError::InvalidConfig(
            "out_path must be non-empty".to_owned(),
        ));
    }
    let sessions = lock_unpoisoned(vault_sessions());
    let Some(keyring) = sessions.get(&v_root) else {
        return Err(FfiControlError::VaultLocked);
    };
    if !keyring.is_unlocked() {
        return Err(FfiControlError::VaultLocked);
    }
    vault_ops::export_recovery_backup(&v_root, keyring, &kek_recovery_hex, &out_p)
        .map_err(Into::into)
}

pub(crate) fn restore_recovery_backup(
    vault_root: String,
    kek_recovery_hex: String,
    backup_path: String,
) -> Result<FfiRestoredBackupMeta, FfiControlError> {
    let v_root = normalize_root_path(&vault_root)?;
    let b_path = PathBuf::from(backup_path.trim());
    if backup_path.trim().is_empty() {
        return Err(FfiControlError::InvalidConfig(
            "backup_path must be non-empty".to_owned(),
        ));
    }
    let (meta, keyring) = vault_ops::restore_recovery_backup(&v_root, &kek_recovery_hex, &b_path)?;
    lock_unpoisoned(vault_sessions()).insert(v_root, keyring);
    Ok(meta.into())
}
