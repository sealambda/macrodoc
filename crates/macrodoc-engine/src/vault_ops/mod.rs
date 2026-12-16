// SPDX-License-Identifier: MPL-2.0

//! In-process unified outbox sync runner (`Paperless-ngx` v10/v9 + stateless `Git` `Packfile v2` / `LFS` Smart HTTP),
//! atomic batch commit, `HPKE` ingress draining, and `MDOCBAK1` recovery backup orchestration.

mod backup;
mod batch;
mod git_delivery;
mod ingress;
mod sync;
mod target_config;

use std::time::{SystemTime, UNIX_EPOCH};

use macrodoc_vault::encode_webp_preview_lossless;
use thiserror::Error;

pub use backup::{export_recovery_backup, restore_recovery_backup};
pub use batch::{SaveBatchArgs, export_vault_pdf, save_batch, sweep_orphans};
pub use ingress::{drain_hpke_ingress, drain_hpke_ingress_dir};
pub use sync::{create_paperless_tag_approved, flush_outbox};

#[derive(Debug, Error)]
pub enum VaultOpError {
    #[error("invalid identifier: {0}")]
    InvalidIdentifier(String),
    #[error("configuration rejected: {0}")]
    InvalidConfig(String),
    #[error("vault is locked; unlock with SEP or StrongBox first")]
    VaultLocked,
    #[error("operation unavailable: {0}")]
    Unavailable(String),
}

#[derive(Debug, Clone)]
pub struct CommitSummary {
    pub doc_id: String,
    pub pdf_sha256: String,
    pub job_id: String,
    pub deterministic_filename: String,
    pub plaintext_bytes: u64,
    pub staging_wiped: bool,
}

#[derive(Debug, Clone)]
pub struct FlushSummary {
    pub attempted_count: u32,
    pub succeeded_count: u32,
    pub deferred_count: u32,
    pub failed_count: u32,
}

#[derive(Debug, Clone)]
pub struct SweepSummary {
    pub staging_files_removed: u64,
    pub staged_rows_deleted: u64,
    pub orphan_blobs_removed: u64,
    pub outbox_part_files_removed: u64,
    pub reclaimed_bytes: u64,
}

#[derive(Debug, Clone)]
pub struct RestoredBackupMeta {
    pub vault_uuid_hex: String,
    pub created_at_ms: i64,
    pub cas_blob_count: u64,
    pub has_vault_db: bool,
    pub k_vault_bytes: Vec<u8>,
}

pub fn parse_uuid_16(raw_hex: &str) -> Result<[u8; 16], VaultOpError> {
    let cleaned: String = raw_hex.chars().filter(|c| *c != '-').collect();
    if cleaned.len() != 32 {
        return Err(VaultOpError::InvalidIdentifier(
            "vault_uuid_hex must be 32 hex characters".to_owned(),
        ));
    }
    let mut out = [0u8; 16];
    for (idx, chunk) in cleaned.as_bytes().as_chunks::<2>().0.iter().enumerate() {
        let s = std::str::from_utf8(chunk)
            .map_err(|_| VaultOpError::InvalidIdentifier("non-UTF-8 UUID hex".to_owned()))?;
        out[idx] = u8::from_str_radix(s, 16)
            .map_err(|_| VaultOpError::InvalidIdentifier("invalid UUID hex".to_owned()))?;
    }
    Ok(out)
}

pub(super) fn now_unix_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(1_765_411_200_000)
}

pub(super) fn now_unix_secs() -> i64 {
    now_unix_ms() / 1000
}

/// UTC calendar date (`YYYY-MM-DD`) of a Unix timestamp, via Hinnant's civil-from-days.
pub(super) fn utc_date_iso(unix_secs: i64) -> String {
    let z = unix_secs.div_euclid(86_400) + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    format!("{year:04}-{month:02}-{day:02}")
}

pub(super) fn slugify_title(title: &str) -> String {
    let clean: String = title
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                c.to_ascii_lowercase()
            } else {
                '-'
            }
        })
        .collect();
    let trimmed = clean.trim_matches('-');
    if trimmed.is_empty() {
        "scan".to_owned()
    } else {
        trimmed.chars().take(48).collect()
    }
}

pub(super) fn encode_placeholder_preview_webp() -> Result<Vec<u8>, VaultOpError> {
    let neutral = [242u8; 4 * 4 * 3];
    encode_webp_preview_lossless(&neutral, 4, 4)
        .map_err(|e| VaultOpError::Unavailable(format!("placeholder preview webp encode: {e}")))
}

#[cfg(test)]
mod tests;
