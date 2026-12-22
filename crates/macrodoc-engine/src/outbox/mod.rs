// SPDX-License-Identifier: MPL-2.0

//! Two-tier split-protection `AFU` transactional outbox (`outbox_spool/outbox.sqlite` under
//! `KEK_outbox`), `MDOCSTR2` per-job `payload.sealed` (`72h` TTL), 10-state machine,
//! forward-secure `K_job` shred on `ACK`, full-jitter backoff + `Retry-After`, and
//! `<= 5 MiB` cellular vs `> 5 MiB` unmetered Wi-Fi policy.

use std::fs::{File, OpenOptions};
use std::path::{Path, PathBuf};

use futures_util::stream;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use thiserror::Error;

use macrodoc_imaging::{DocUlid, Sha256Digest};
use macrodoc_vault::mdocstr2::{
    MDOCSTR2_HEADER_LEN, MdocStreamCipher, MdocStreamHeader, MdocStreamWriter, StreamAlgorithm,
};
use macrodoc_vault::open_sqlcipher_connection;
use macrodoc_vault::rusqlite::{Connection, OptionalExtension, params};
use macrodoc_vault::{
    KeystoreError, open_outbox_job_meta, random_bytes_32, random_u64, seal_outbox_job_meta,
    unwrap_outbox_job_key, wrap_outbox_job_key,
};

/// Outbound job pre-seal retention TTL (`72h`).
pub const OUTBOX_PAYLOAD_TTL_MS: i64 = 72 * 3600 * 1000;

/// Cellular immediate flush size cap (`<= 5 MiB`).
pub const CELLULAR_IMMEDIATE_MAX_BYTES: u64 = 5 * 1024 * 1024;

#[derive(Debug, Error)]
pub enum OutboxError {
    #[error("SQLite/SQLCipher error: {0}")]
    Sqlite(#[from] macrodoc_vault::rusqlite::Error),
    #[error("storage error: {0}")]
    Storage(#[from] macrodoc_vault::StorageError),
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),
    #[error("keystore bridge error: {0}")]
    Keystore(#[from] KeystoreError),
    #[error("MDOCSTR2 stream error: {0}")]
    Stream(#[from] macrodoc_vault::StreamError),
    #[error("sync job {0} not found")]
    JobNotFound(String),
    #[error("invalid state transition from {from:?} to {to:?}")]
    InvalidTransition {
        from: OutboxJobState,
        to: OutboxJobState,
    },
    #[error("job {0} TTL (72h) expired before delivery")]
    TtlExpired(String),
    #[error("CSPRNG failure")]
    RngFailed,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum TargetKind {
    PaperlessNgx,
    GitInbox,
}

impl TargetKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::PaperlessNgx => "PAPERLESS_NGX",
            Self::GitInbox => "GIT_INBOX",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "PAPERLESS_NGX" => Some(Self::PaperlessNgx),
            "GIT_INBOX" => Some(Self::GitInbox),
            _ => None,
        }
    }
}

/// Full 10-state transactional outbox state machine.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OutboxJobState {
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

impl OutboxJobState {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Queued => "queued",
            Self::ReadyForSync => "ready_for_sync",
            Self::Uploading => "uploading",
            Self::UploadUncertain => "upload_uncertain",
            Self::AwaitingRemoteAck => "awaiting_remote_ack",
            Self::PatchingPostConsume => "patching_post_consume",
            Self::RetryableWait => "retryable_wait",
            Self::TerminalActionRequired => "terminal_action_required",
            Self::Succeeded => "succeeded",
            Self::Cancelled => "cancelled",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "queued" => Some(Self::Queued),
            "ready_for_sync" => Some(Self::ReadyForSync),
            "uploading" => Some(Self::Uploading),
            "upload_uncertain" => Some(Self::UploadUncertain),
            "awaiting_remote_ack" => Some(Self::AwaitingRemoteAck),
            "patching_post_consume" => Some(Self::PatchingPostConsume),
            "retryable_wait" => Some(Self::RetryableWait),
            "terminal_action_required" => Some(Self::TerminalActionRequired),
            "succeeded" => Some(Self::Succeeded),
            "cancelled" => Some(Self::Cancelled),
            _ => None,
        }
    }

    pub fn can_transition_to(self, next: Self) -> bool {
        matches!(
            (self, next),
            (Self::Queued, Self::ReadyForSync | Self::Cancelled)
                | (
                    Self::ReadyForSync,
                    Self::Uploading | Self::Cancelled | Self::TerminalActionRequired
                )
                | (
                    Self::Uploading,
                    Self::UploadUncertain
                        | Self::AwaitingRemoteAck
                        | Self::Succeeded
                        | Self::RetryableWait
                        | Self::TerminalActionRequired
                        | Self::Cancelled
                )
                | (
                    Self::UploadUncertain,
                    Self::AwaitingRemoteAck
                        | Self::Succeeded
                        | Self::RetryableWait
                        | Self::TerminalActionRequired
                        | Self::Cancelled
                )
                | (
                    Self::AwaitingRemoteAck,
                    Self::PatchingPostConsume
                        | Self::Succeeded
                        | Self::RetryableWait
                        | Self::TerminalActionRequired
                        | Self::Cancelled
                )
                | (
                    Self::PatchingPostConsume,
                    Self::Succeeded | Self::RetryableWait | Self::TerminalActionRequired
                )
                | (
                    Self::RetryableWait,
                    Self::Uploading
                        | Self::ReadyForSync
                        | Self::TerminalActionRequired
                        | Self::Cancelled
                )
                | (
                    Self::TerminalActionRequired,
                    Self::ReadyForSync | Self::Cancelled
                )
        )
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct NetworkCondition {
    pub connected: bool,
    pub unmetered: bool,
    pub under_vpn_tun0: bool,
}

impl NetworkCondition {
    /// Enforces network policy: `<= 5 MiB` allowed on any connected network (Wi-Fi or Cellular);
    /// `> 5 MiB` requires unmetered Wi-Fi (including inspecting underlying metering beneath `tun0`).
    pub fn allows_payload(&self, payload_bytes: u64) -> bool {
        if !self.connected {
            return false;
        }
        if payload_bytes <= CELLULAR_IMMEDIATE_MAX_BYTES {
            true
        } else {
            self.unmetered
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SyncJobRecord {
    pub job_id: String,
    pub doc_id: String,
    pub target_id: String,
    pub target_kind: TargetKind,
    pub idempotency_key: String,
    pub pdf_sha256: String,
    pub deterministic_filename: String,
    pub sealed_spool_relpath: String,
    pub payload_bytes: u64,
    pub state: OutboxJobState,
    pub bytes_sent_on_wire: u64,
    pub attempt_count: u32,
    pub next_eligible_at_ms: i64,
    pub remote_task_id: Option<String>,
    pub remote_object_ref: Option<String>,
    pub last_error_code: Option<String>,
    pub last_error_detail: Option<String>,
    pub created_at_ms: i64,
    pub updated_at_ms: i64,
}

/// Per-job delivery metadata sealed under a domain-separated HKDF subkey derived from `K_job`
/// (`OUTBOX_META_SEAL_INFO`) so background `AFU` sync uploads accurate title, date, and tags
/// while keeping `K_vault` locked and shredding the sealed copy on ACK or 72h TTL expiry.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OutboxSyncMeta {
    pub title: String,
    pub doc_date: String,
    pub tags: Vec<String>,
}

pub struct EnqueueOutboxRequest<'a> {
    pub doc_id: &'a str,
    pub target_id: &'a str,
    pub target_kind: TargetKind,
    pub canonical_meta_sha256: &'a Sha256Digest,
    pub deterministic_filename: &'a str,
    pub payload_plaintext: &'a [u8],
    pub sync_meta: Option<&'a OutboxSyncMeta>,
    pub now_ms: i64,
}

/// Manages `outbox_spool/` (`outbox.sqlite` under `KEK_outbox` + `jobs/<job_id>/payload.sealed`).
pub struct OutboxManager {
    spool_root: PathBuf,
    conn: Connection,
}

impl OutboxManager {
    /// Opens `outbox_spool/outbox.sqlite` using `KEK_outbox` (`AFU`-accessible hardware tier,
    /// `kdf_iter = 1`, `PRAGMA secure_delete = ON`), and fences any interrupted `Uploading` jobs
    /// with `bytes_sent_on_wire > 0` into `UploadUncertain`.
    pub fn open(
        spool_root: impl AsRef<Path>,
        _staged_ingress_dir: impl AsRef<Path>,
        kek_outbox_alias: &str,
        kek_outbox_db_key: &[u8; 32],
    ) -> Result<Self, OutboxError> {
        Self::open_internal(spool_root, kek_outbox_alias, kek_outbox_db_key, true)
    }

    /// Opens `outbox_spool/outbox.sqlite` via SQLCipher without mutating active `uploading` jobs
    /// (for read-only inspection paths such as `macrodoc_control_list_outbox_jobs`).
    pub fn open_readonly(
        spool_root: impl AsRef<Path>,
        _staged_ingress_dir: impl AsRef<Path>,
        kek_outbox_alias: &str,
        kek_outbox_db_key: &[u8; 32],
    ) -> Result<Self, OutboxError> {
        Self::open_internal(spool_root, kek_outbox_alias, kek_outbox_db_key, false)
    }

    fn open_internal(
        spool_root: impl AsRef<Path>,
        _kek_outbox_alias: &str,
        kek_outbox_db_key: &[u8; 32],
        run_recovery: bool,
    ) -> Result<Self, OutboxError> {
        let spool_root = spool_root.as_ref().to_path_buf();
        std::fs::create_dir_all(spool_root.join("jobs"))?;

        let db_path = spool_root.join("outbox.sqlite");
        let conn = open_sqlcipher_connection(&db_path, kek_outbox_db_key)?;
        conn.execute_batch(
            "PRAGMA secure_delete = ON;
             CREATE TABLE IF NOT EXISTS sync_jobs (
                job_id                  TEXT PRIMARY KEY,
                doc_id                  TEXT NOT NULL,
                target_id               TEXT NOT NULL,
                target_kind             TEXT NOT NULL CHECK (target_kind IN ('PAPERLESS_NGX', 'GIT_INBOX')),
                idempotency_key         TEXT NOT NULL UNIQUE,
                pdf_sha256              TEXT NOT NULL,
                deterministic_filename  TEXT NOT NULL,
                sealed_spool_relpath    TEXT NOT NULL,
                wrapped_job_key         BLOB NOT NULL,
                sealed_job_meta         BLOB,
                payload_bytes           INTEGER NOT NULL,
                state                   TEXT NOT NULL CHECK (state IN (
                                            'queued', 'ready_for_sync', 'uploading', 'upload_uncertain',
                                            'awaiting_remote_ack', 'patching_post_consume',
                                            'retryable_wait', 'terminal_action_required', 'succeeded', 'cancelled'
                                        )),
                bytes_sent_on_wire      INTEGER NOT NULL DEFAULT 0,
                attempt_count           INTEGER NOT NULL DEFAULT 0,
                next_eligible_at_ms     INTEGER NOT NULL DEFAULT 0,
                lease_owner             TEXT,
                lease_expires_at_ms     INTEGER NOT NULL DEFAULT 0,
                remote_task_id          TEXT,
                remote_object_ref       TEXT,
                last_error_code         TEXT,
                last_error_detail       TEXT,
                created_at_ms           INTEGER NOT NULL,
                updated_at_ms           INTEGER NOT NULL
            ) STRICT;
            CREATE INDEX IF NOT EXISTS idx_sync_jobs_sched
                ON sync_jobs(state, next_eligible_at_ms, target_id);",
        )?;
        let has_sealed_meta: bool = {
            let mut stmt = conn.prepare("PRAGMA table_info(sync_jobs)")?;
            let names: Vec<String> = stmt
                .query_map([], |r| r.get::<_, String>(1))?
                .collect::<Result<Vec<_>, _>>()?;
            names.iter().any(|n| n == "sealed_job_meta")
        };
        if !has_sealed_meta {
            conn.execute_batch("ALTER TABLE sync_jobs ADD COLUMN sealed_job_meta BLOB;")?;
        }

        let mut mgr = Self { spool_root, conn };
        if run_recovery {
            let now_ms = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_millis() as i64)
                .unwrap_or(0);
            mgr.recover_interrupted_uploads(now_ms)?;
        }
        Ok(mgr)
    }

    /// Crash fence: promotes any `uploading` job with `bytes_sent_on_wire > 0` to `upload_uncertain`,
    /// and resets zero-byte `uploading` jobs back to `ready_for_sync`.
    pub fn recover_interrupted_uploads(&mut self, now_ms: i64) -> Result<usize, OutboxError> {
        let tx = self
            .conn
            .transaction_with_behavior(macrodoc_vault::rusqlite::TransactionBehavior::Immediate)?;
        let uncertain = tx.execute(
            "UPDATE sync_jobs
             SET state = 'upload_uncertain', lease_owner = NULL, lease_expires_at_ms = 0, updated_at_ms = ?1
             WHERE state = 'uploading' AND bytes_sent_on_wire > 0",
            params![now_ms],
        )?;
        let requeued = tx.execute(
            "UPDATE sync_jobs
             SET state = 'ready_for_sync', lease_owner = NULL, lease_expires_at_ms = 0, updated_at_ms = ?1
             WHERE state = 'uploading' AND bytes_sent_on_wire = 0",
            params![now_ms],
        )?;
        tx.commit()?;
        Ok(uncertain + requeued)
    }

    /// Pre-seals an outbound wire package (`payload.sealed`) under a fresh 256-bit `K_job`
    /// wrapped by `AFU` `KEK_outbox` while the vault is unlocked.
    pub fn enqueue_and_preseal(
        &mut self,
        kek_outbox: &[u8; 32],
        req: EnqueueOutboxRequest<'_>,
    ) -> Result<SyncJobRecord, OutboxError> {
        let pdf_sha256 = Sha256Digest(Sha256::digest(req.payload_plaintext).into());
        let pdf_hex = pdf_sha256.to_hex();

        let mut idem_hasher = Sha256::new();
        idem_hasher.update(req.target_id.as_bytes());
        idem_hasher.update(b"|");
        idem_hasher.update(pdf_sha256.0);
        idem_hasher.update(b"|");
        idem_hasher.update(req.canonical_meta_sha256.0);
        let idempotency_key = Sha256Digest(idem_hasher.finalize().into()).to_hex();

        if let Some(existing) = self.get_by_idempotency_key(&idempotency_key)? {
            let is_expired_dead = existing.state == OutboxJobState::TerminalActionRequired
                && existing.last_error_code.as_deref() == Some("TTL_EXPIRED");
            if !is_expired_dead {
                return Ok(existing);
            }
            // Expired 72h AFU job: shred any leftover file and delete dead row so re-sealing succeeds.
            let old_path = self.spool_root.join(&existing.sealed_spool_relpath);
            std::fs::remove_file(&old_path).ok();
            if let Some(job_dir) = old_path.parent() {
                std::fs::remove_dir(job_dir).ok();
            }
            self.conn.execute(
                "DELETE FROM sync_jobs WHERE job_id = ?1",
                params![existing.job_id],
            )?;
        }

        let job_id = DocUlid::new().to_string();
        let relpath = format!("jobs/{job_id}/payload.sealed");
        let full_path = self.spool_root.join(&relpath);
        if let Some(parent) = full_path.parent() {
            std::fs::create_dir_all(parent)?;
        }

        let k_job = random_bytes_32()?;
        let wrapped_job_key = wrap_outbox_job_key(kek_outbox, &job_id, &k_job)?;
        let sealed_job_meta = match req.sync_meta {
            Some(meta) => {
                let meta_json = serde_json::to_vec(meta)
                    .map_err(|e| OutboxError::Io(std::io::Error::other(e.to_string())))?;
                Some(seal_outbox_job_meta(&k_job, &job_id, &meta_json)?)
            }
            None => None,
        };

        let header = MdocStreamHeader::generate(StreamAlgorithm::Aes256Gcm)?;
        let cipher = MdocStreamCipher::new(&k_job, header, pdf_sha256)?;

        // Stream 64 KiB chunks to disk via unified MDOCSTR2 writer without extra full-file buffers.
        let part_path = full_path.with_extension("sealed.part");
        {
            use std::io::Write as _;
            let f = OpenOptions::new()
                .create(true)
                .truncate(true)
                .write(true)
                .open(&part_path)?;
            let mut writer = MdocStreamWriter::start(&cipher, f)?;
            writer.write_all(req.payload_plaintext)?;
            let (f, _, _) = writer.finish()?;
            f.sync_all()?;
        }
        std::fs::rename(&part_path, &full_path)?;
        if let Some(job_dir) = full_path.parent() {
            File::open(job_dir)?.sync_all()?;
        }

        let payload_bytes = req.payload_plaintext.len() as u64;
        let tx = self
            .conn
            .transaction_with_behavior(macrodoc_vault::rusqlite::TransactionBehavior::Immediate)?;
        tx.execute(
            "INSERT INTO sync_jobs (
                job_id, doc_id, target_id, target_kind, idempotency_key, pdf_sha256,
                deterministic_filename, sealed_spool_relpath, wrapped_job_key, sealed_job_meta,
                payload_bytes, state, bytes_sent_on_wire, attempt_count, next_eligible_at_ms,
                created_at_ms, updated_at_ms
            ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, 'ready_for_sync', 0, 0, ?12, ?12, ?12)",
            params![
                job_id,
                req.doc_id,
                req.target_id,
                req.target_kind.as_str(),
                idempotency_key,
                pdf_hex,
                req.deterministic_filename,
                relpath,
                wrapped_job_key,
                sealed_job_meta,
                payload_bytes as i64,
                req.now_ms,
            ],
        )?;
        tx.commit()?;

        self.get_job(&job_id)
    }

    pub fn get_job(&self, job_id: &str) -> Result<SyncJobRecord, OutboxError> {
        self.conn
            .query_row(
                "SELECT job_id, doc_id, target_id, target_kind, idempotency_key, pdf_sha256,
                        deterministic_filename, sealed_spool_relpath, payload_bytes, state,
                        bytes_sent_on_wire, attempt_count, next_eligible_at_ms,
                        remote_task_id, remote_object_ref, last_error_code, last_error_detail,
                        created_at_ms, updated_at_ms
                 FROM sync_jobs WHERE job_id = ?1",
                params![job_id],
                row_to_job_record,
            )
            .optional()?
            .ok_or_else(|| OutboxError::JobNotFound(job_id.to_owned()))
    }

    fn get_by_idempotency_key(&self, key: &str) -> Result<Option<SyncJobRecord>, OutboxError> {
        Ok(self
            .conn
            .query_row(
                "SELECT job_id, doc_id, target_id, target_kind, idempotency_key, pdf_sha256,
                        deterministic_filename, sealed_spool_relpath, payload_bytes, state,
                        bytes_sent_on_wire, attempt_count, next_eligible_at_ms,
                        remote_task_id, remote_object_ref, last_error_code, last_error_detail,
                        created_at_ms, updated_at_ms
                 FROM sync_jobs WHERE idempotency_key = ?1",
                params![key],
                row_to_job_record,
            )
            .optional()?)
    }

    /// Picks eligible jobs obeying network gating (`<= 5 MiB` cellular cap) and `72h` TTL expiry.
    pub fn next_eligible_job(
        &mut self,
        net: NetworkCondition,
        now_ms: i64,
    ) -> Result<Option<SyncJobRecord>, OutboxError> {
        let mut stmt = self.conn.prepare(
            "SELECT job_id, doc_id, target_id, target_kind, idempotency_key, pdf_sha256,
                    deterministic_filename, sealed_spool_relpath, payload_bytes, state,
                    bytes_sent_on_wire, attempt_count, next_eligible_at_ms,
                    remote_task_id, remote_object_ref, last_error_code, last_error_detail,
                    created_at_ms, updated_at_ms
             FROM sync_jobs
             WHERE state IN ('ready_for_sync', 'retryable_wait', 'upload_uncertain', 'awaiting_remote_ack', 'patching_post_consume')
               AND next_eligible_at_ms <= ?1
             ORDER BY created_at_ms ASC",
        )?;
        let jobs: Vec<SyncJobRecord> = stmt
            .query_map(params![now_ms], row_to_job_record)?
            .collect::<Result<Vec<_>, _>>()?;
        drop(stmt);

        for job in jobs {
            if now_ms.saturating_sub(job.created_at_ms) > OUTBOX_PAYLOAD_TTL_MS {
                let expired_path = self.spool_root.join(&job.sealed_spool_relpath);
                std::fs::remove_file(&expired_path).ok();
                if let Some(job_dir) = expired_path.parent() {
                    std::fs::remove_dir(job_dir).ok();
                }
                self.conn
                    .execute(
                        "UPDATE sync_jobs SET wrapped_job_key = X'', sealed_job_meta = X'' WHERE job_id = ?1",
                        params![job.job_id],
                    )
                    .ok();
                self.transition_state(
                    &job.job_id,
                    OutboxJobState::TerminalActionRequired,
                    Some("TTL_EXPIRED"),
                    Some("Pre-sealed 72h AFU payload expired; unlock vault to re-seal"),
                    now_ms,
                    0,
                )?;
                continue;
            }
            if net.allows_payload(job.payload_bytes) {
                return Ok(Some(job));
            }
        }
        Ok(None)
    }

    /// Unseals the optional per-job [`OutboxSyncMeta`] using `KEK_outbox` while `K_vault` stays locked.
    pub fn open_sealed_job_meta(
        &self,
        kek_outbox: &[u8; 32],
        job_id: &str,
        now_ms: i64,
    ) -> Result<Option<OutboxSyncMeta>, OutboxError> {
        let (wrapped_key, sealed_meta_opt, created_at_ms): (Vec<u8>, Option<Vec<u8>>, i64) = self
            .conn
            .query_row(
                "SELECT wrapped_job_key, sealed_job_meta, created_at_ms
                 FROM sync_jobs WHERE job_id = ?1",
                params![job_id],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .optional()?
            .ok_or_else(|| OutboxError::JobNotFound(job_id.to_owned()))?;
        if now_ms.saturating_sub(created_at_ms) > OUTBOX_PAYLOAD_TTL_MS {
            return Err(OutboxError::TtlExpired(job_id.to_owned()));
        }
        let Some(sealed_meta) = sealed_meta_opt.filter(|b| !b.is_empty()) else {
            return Ok(None);
        };
        let k_job = unwrap_outbox_job_key(kek_outbox, job_id, &wrapped_key)?;
        let pt = open_outbox_job_meta(&k_job, job_id, &sealed_meta)?;
        let meta: OutboxSyncMeta = serde_json::from_slice(&pt)
            .map_err(|e| OutboxError::Io(std::io::Error::other(e.to_string())))?;
        Ok(Some(meta))
    }

    /// Streams decrypted `64 KiB` plaintext chunks from `payload.sealed` using ONLY `KEK_outbox`
    /// (`K_vault` stays zeroed), yielding `futures_util::stream::Stream` for `reqwest::Body::wrap_stream`.
    pub fn open_sealed_chunk_stream(
        &self,
        kek_outbox: &[u8; 32],
        job_id: &str,
        now_ms: i64,
    ) -> Result<
        impl futures_util::Stream<Item = Result<Vec<u8>, OutboxError>> + Send + 'static,
        OutboxError,
    > {
        use std::io::Read as _;
        let (relpath, wrapped_key, pdf_hex, payload_bytes, created_at_ms): (
            String,
            Vec<u8>,
            String,
            i64,
            i64,
        ) = self
            .conn
            .query_row(
                "SELECT sealed_spool_relpath, wrapped_job_key, pdf_sha256, payload_bytes, created_at_ms
                 FROM sync_jobs WHERE job_id = ?1",
                params![job_id],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
            )
            .optional()?
            .ok_or_else(|| OutboxError::JobNotFound(job_id.to_owned()))?;

        if now_ms.saturating_sub(created_at_ms) > OUTBOX_PAYLOAD_TTL_MS {
            return Err(OutboxError::TtlExpired(job_id.to_owned()));
        }

        let k_job = unwrap_outbox_job_key(kek_outbox, job_id, &wrapped_key)?;
        let sha = Sha256Digest::from_hex(&pdf_hex)
            .map_err(|e| OutboxError::Io(std::io::Error::other(e.to_string())))?;
        let full_path = self.spool_root.join(relpath);
        let mut file = File::open(&full_path)?;
        let mut hdr_bytes = [0u8; MDOCSTR2_HEADER_LEN];
        file.read_exact(&mut hdr_bytes)?;
        let header = MdocStreamHeader::parse(&hdr_bytes)?;
        let total_plain = payload_bytes.max(0) as usize;
        let total_chunks = total_plain
            .div_ceil(macrodoc_vault::MDOCSTR2_CHUNK_PLAIN_LEN)
            .max(1);
        let cipher = MdocStreamCipher::new(&k_job, header, sha)?;

        let chunk_iter = (0..total_chunks).map(move |idx| {
            let (_off, ct_len, is_final) =
                MdocStreamCipher::chunk_byte_range(total_plain, idx as u32)?;
            let mut ct = vec![0u8; ct_len];
            file.read_exact(&mut ct)?;
            let pt = cipher.open_chunk(idx as u32, is_final, &ct)?;
            Ok(pt)
        });

        Ok(stream::iter(chunk_iter))
    }

    pub fn record_wire_bytes_sent(
        &mut self,
        job_id: &str,
        bytes_sent: u64,
        now_ms: i64,
    ) -> Result<(), OutboxError> {
        self.conn.execute(
            "UPDATE sync_jobs SET bytes_sent_on_wire = MAX(bytes_sent_on_wire, ?2), updated_at_ms = ?3 WHERE job_id = ?1",
            params![job_id, bytes_sent as i64, now_ms],
        )?;
        Ok(())
    }

    pub fn transition_state(
        &mut self,
        job_id: &str,
        next: OutboxJobState,
        error_code: Option<&str>,
        error_detail: Option<&str>,
        now_ms: i64,
        next_eligible_at_ms: i64,
    ) -> Result<(), OutboxError> {
        let cur = self.get_job(job_id)?;
        if cur.state != next && !cur.state.can_transition_to(next) {
            return Err(OutboxError::InvalidTransition {
                from: cur.state,
                to: next,
            });
        }
        let bump_attempt = i64::from(matches!(next, OutboxJobState::RetryableWait));
        self.conn.execute(
            "UPDATE sync_jobs
             SET state = ?2,
                 attempt_count = attempt_count + ?3,
                 next_eligible_at_ms = ?4,
                 last_error_code = ?5,
                 last_error_detail = ?6,
                 updated_at_ms = ?7
             WHERE job_id = ?1",
            params![
                job_id,
                next.as_str(),
                bump_attempt,
                next_eligible_at_ms,
                error_code,
                error_detail,
                now_ms,
            ],
        )?;
        Ok(())
    }

    pub fn set_remote_refs(
        &mut self,
        job_id: &str,
        remote_task_id: Option<&str>,
        remote_object_ref: Option<&str>,
        now_ms: i64,
    ) -> Result<(), OutboxError> {
        self.conn.execute(
            "UPDATE sync_jobs
             SET remote_task_id = COALESCE(?2, remote_task_id),
                 remote_object_ref = COALESCE(?3, remote_object_ref),
                 updated_at_ms = ?4
             WHERE job_id = ?1",
            params![job_id, remote_task_id, remote_object_ref, now_ms],
        )?;
        Ok(())
    }

    /// Forward-secure completion on remote `ACK` while `K_vault` is zeroed (`AFU`):
    /// 1. Overwrites `wrapped_job_key = X''` (`PRAGMA secure_delete = ON`) + `wal_checkpoint(TRUNCATE)`.
    /// 2. Records `state = 'succeeded'` and `remote_object_ref` directly in `outbox.sqlite`.
    /// 3. Unlinks `payload.sealed` and removes the job directory.
    pub fn mark_acknowledged_and_shred(
        &mut self,
        job_id: &str,
        remote_object_ref: &str,
        now_ms: i64,
    ) -> Result<(), OutboxError> {
        let cur = self.get_job(job_id)?;
        if cur.state != OutboxJobState::Succeeded
            && !cur.state.can_transition_to(OutboxJobState::Succeeded)
        {
            return Err(OutboxError::InvalidTransition {
                from: cur.state,
                to: OutboxJobState::Succeeded,
            });
        }

        let relpath = cur.sealed_spool_relpath.clone();
        {
            let tx = self.conn.transaction_with_behavior(
                macrodoc_vault::rusqlite::TransactionBehavior::Immediate,
            )?;
            tx.execute(
                "UPDATE sync_jobs
                 SET state = 'succeeded',
                     wrapped_job_key = X'',
                     sealed_job_meta = X'',
                     remote_object_ref = ?2,
                     updated_at_ms = ?3
                 WHERE job_id = ?1",
                params![job_id, remote_object_ref, now_ms],
            )?;
            tx.commit()?;
        }
        self.conn
            .execute_batch("PRAGMA wal_checkpoint(TRUNCATE);")?;

        let sealed_path = self.spool_root.join(&relpath);
        if sealed_path.exists() {
            std::fs::remove_file(&sealed_path)?;
        }
        if let Some(job_dir) = sealed_path.parent() {
            std::fs::remove_dir(job_dir).ok();
        }

        Ok(())
    }
}

/// Maximum honored `Retry-After` delay (`24 h`) so a hostile server cannot postpone sync indefinitely.
const MAX_RETRY_AFTER_SECS: u64 = 86_400;

/// Parses HTTP `Retry-After` headers (either integer delta-seconds or IMF-fixdate), clamped to 24h.
pub fn parse_retry_after_secs(header_val: &str, now_unix_secs: i64) -> Option<u64> {
    let trimmed = header_val.trim();
    if let Ok(secs) = trimmed.parse::<u64>() {
        return Some(secs.min(MAX_RETRY_AFTER_SECS));
    }
    parse_imf_fixdate_unix_secs(trimmed).map(|target| {
        (target.saturating_sub(now_unix_secs).max(0) as u64).min(MAX_RETRY_AFTER_SECS)
    })
}

fn parse_imf_fixdate_unix_secs(s: &str) -> Option<i64> {
    // Format: "Wed, 21 Oct 2015 07:28:00 GMT"
    let (_, rest) = s.split_once(',')?;
    let parts: Vec<&str> = rest.split_whitespace().collect();
    if parts.len() != 5 || !parts[4].eq_ignore_ascii_case("GMT") {
        return None;
    }
    let day: i64 = parts[0].parse().ok()?;
    let month: i64 = match parts[1] {
        "Jan" => 1,
        "Feb" => 2,
        "Mar" => 3,
        "Apr" => 4,
        "May" => 5,
        "Jun" => 6,
        "Jul" => 7,
        "Aug" => 8,
        "Sep" => 9,
        "Oct" => 10,
        "Nov" => 11,
        "Dec" => 12,
        _ => return None,
    };
    let year: i64 = parts[2].parse().ok()?;
    if !(1970..=9999).contains(&year) {
        return None;
    }
    let leap = (year % 4 == 0 && year % 100 != 0) || (year % 400 == 0);
    let max_day = match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 => {
            if leap {
                29
            } else {
                28
            }
        }
        _ => return None,
    };
    if !(1..=max_day).contains(&day) {
        return None;
    }
    let hms: Vec<&str> = parts[3].split(':').collect();
    if hms.len() != 3 {
        return None;
    }
    let hour: i64 = hms[0].parse().ok()?;
    let min: i64 = hms[1].parse().ok()?;
    let sec: i64 = hms[2].parse().ok()?;
    if !(0..=23).contains(&hour) || !(0..=59).contains(&min) || !(0..=60).contains(&sec) {
        return None;
    }
    let days = days_from_civil(year, month, day);
    Some(days * 86_400 + hour * 3600 + min * 60 + sec.min(59))
}

fn days_from_civil(y: i64, m: i64, d: i64) -> i64 {
    let y = y - i64::from(m <= 2);
    let era = y.div_euclid(400);
    let yoe = y.rem_euclid(400);
    let doy = (153 * (m + if m > 2 { -3 } else { 9 }) + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

/// Computes full-jitter backoff: `max(retry_after, Uniform(0, min(3600, 5 * 2^min(attempt, 10))))`.
pub fn compute_full_jitter_backoff_secs(attempt: u32, retry_after_secs: Option<u64>) -> u64 {
    let exp = attempt.min(10);
    let cap = 3600u64.min(5u64.saturating_mul(1u64 << exp));
    let rnd = random_u64().unwrap_or(0);
    let jitter = rnd % (cap + 1);
    jitter.max(retry_after_secs.unwrap_or(0))
}

fn row_to_job_record(
    r: &macrodoc_vault::rusqlite::Row<'_>,
) -> macrodoc_vault::rusqlite::Result<SyncJobRecord> {
    let kind_str: String = r.get(3)?;
    let state_str: String = r.get(9)?;
    let target_kind = TargetKind::parse(&kind_str).ok_or_else(|| {
        macrodoc_vault::rusqlite::Error::FromSqlConversionFailure(
            3,
            macrodoc_vault::rusqlite::types::Type::Text,
            Box::new(std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                format!("unknown sync target_kind '{kind_str}'"),
            )),
        )
    })?;
    let state = OutboxJobState::parse(&state_str).ok_or_else(|| {
        macrodoc_vault::rusqlite::Error::FromSqlConversionFailure(
            9,
            macrodoc_vault::rusqlite::types::Type::Text,
            Box::new(std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                format!("unknown sync job state '{state_str}'"),
            )),
        )
    })?;
    Ok(SyncJobRecord {
        job_id: r.get(0)?,
        doc_id: r.get(1)?,
        target_id: r.get(2)?,
        target_kind,
        idempotency_key: r.get(4)?,
        pdf_sha256: r.get(5)?,
        deterministic_filename: r.get(6)?,
        sealed_spool_relpath: r.get(7)?,
        payload_bytes: r.get::<_, i64>(8)? as u64,
        state,
        bytes_sent_on_wire: r.get::<_, i64>(10)? as u64,
        attempt_count: r.get::<_, i64>(11)? as u32,
        next_eligible_at_ms: r.get(12)?,
        remote_task_id: r.get(13)?,
        remote_object_ref: r.get(14)?,
        last_error_code: r.get(15)?,
        last_error_detail: r.get(16)?,
        created_at_ms: r.get(17)?,
        updated_at_ms: r.get(18)?,
    })
}

#[cfg(test)]
mod tests;
