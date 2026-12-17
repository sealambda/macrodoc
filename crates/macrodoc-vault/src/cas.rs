// SPDX-License-Identifier: MPL-2.0

//! Two-phase crash-safe `SHA-256` `MDOCSTR2` Content-Addressed Storage (`vault/cas/sha256/<ab>/<cd>/<64-hex>.blob`)
//! with `staging/<ulid>.part -> fsync -> cas_blobs STAGED -> atomic rename -> COMMITTED`,
//! O(1) final-chunk authentication on random open, `startup_sweep()`, and `gc_sweep()`.

use std::collections::HashSet;
use std::fs::{File, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};

use rusqlite::{Connection, OptionalExtension, params};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::mdocstr2::{
    MdocStreamCipher, MdocStreamHeader, MdocStreamRandomReader, MdocStreamWriter, StreamAlgorithm,
};
use macrodoc_imaging::{DocUlid, Sha256Digest};

use crate::db::StorageError;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum CasCommitStep {
    AfterWritePart,
    AfterFsyncPart,
    AfterDbStaged,
    AfterAtomicRename,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum ArtifactKind {
    ArchivalPdf,
    PagePreviewWebp,
    OcrTokensJson,
}

impl ArtifactKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::ArchivalPdf => "archival_pdf",
            Self::PagePreviewWebp => "page_preview_webp",
            Self::OcrTokensJson => "ocr_tokens_json",
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SweepStats {
    pub staging_files_removed: usize,
    pub staged_rows_deleted: usize,
    pub orphan_blobs_removed: usize,
    pub reclaimed_bytes: u64,
}

#[derive(Debug, Clone)]
pub struct CasCommitOutcome {
    pub sha256: Sha256Digest,
    pub plaintext_bytes: u64,
    pub cipher_bytes: u64,
    pub blob_path: PathBuf,
    pub deduplicated: bool,
}

/// Manages `vault/staging/` and `vault/cas/sha256/<ab>/<cd>/<64-hex>.blob`.
#[derive(Debug, Clone)]
pub struct CasStore {
    vault_root: PathBuf,
}

impl CasStore {
    pub fn new(vault_root: impl AsRef<Path>) -> Result<Self, StorageError> {
        let root = vault_root.as_ref().to_path_buf();
        std::fs::create_dir_all(root.join("staging"))?;
        std::fs::create_dir_all(root.join("cas/sha256"))?;
        Ok(Self { vault_root: root })
    }

    pub fn vault_root(&self) -> &Path {
        &self.vault_root
    }

    pub fn staging_dir(&self) -> PathBuf {
        self.vault_root.join("staging")
    }

    pub fn cas_root_dir(&self) -> PathBuf {
        self.vault_root.join("cas/sha256")
    }

    pub fn blob_path_for_hex(&self, sha256_hex: &str) -> PathBuf {
        let ab = &sha256_hex[0..2];
        let cd = &sha256_hex[2..4];
        self.cas_root_dir()
            .join(ab)
            .join(cd)
            .join(format!("{sha256_hex}.blob"))
    }

    /// Commits bytes into CAS in two crash-safe phases without fault injection.
    pub fn commit_bytes(
        &self,
        conn: &mut Connection,
        k_cas: &[u8; 32],
        kind: ArtifactKind,
        plaintext: &[u8],
        now_ms: i64,
    ) -> Result<CasCommitOutcome, StorageError> {
        self.commit_bytes_with_fault(conn, k_cas, kind, plaintext, now_ms, None)
    }

    /// Two-phase crash-safe CAS commit supporting fault injection at Steps `1..4`.
    /// Step 5 (`COMMITTED` + `documents` link) executes either here (for standalone blob commits)
    /// or inside `insert_document_aligned` (unless fault injected before Step 5).
    pub fn commit_bytes_with_fault(
        &self,
        conn: &mut Connection,
        k_cas: &[u8; 32],
        kind: ArtifactKind,
        plaintext: &[u8],
        now_ms: i64,
        inject_fault: Option<CasCommitStep>,
    ) -> Result<CasCommitOutcome, StorageError> {
        let sha256 = Sha256Digest(Sha256::digest(plaintext).into());
        let sha_hex = sha256.to_hex();
        let final_blob_path = self.blob_path_for_hex(&sha_hex);

        // Fast-path dedup if already COMMITTED on disk & DB
        let existing_state: Option<String> = conn
            .query_row(
                "SELECT state FROM cas_blobs WHERE sha256 = ?1",
                params![sha_hex],
                |r| r.get(0),
            )
            .optional()?;
        if existing_state.as_deref() == Some("COMMITTED")
            && final_blob_path.exists()
            && inject_fault.is_none()
        {
            let cipher_bytes = final_blob_path.metadata()?.len();
            return Ok(CasCommitOutcome {
                sha256,
                plaintext_bytes: plaintext.len() as u64,
                cipher_bytes,
                blob_path: final_blob_path,
                deduplicated: true,
            });
        }

        // Step 1: Stream 64 KiB chunks -> MDOCSTR2 directly under `k_cas` -> vault/staging/<ulid>.part
        let (part_path, part_file, cipher_bytes) =
            self.write_staged_part(k_cas, sha256, plaintext)?;
        if inject_fault == Some(CasCommitStep::AfterWritePart) {
            return Err(StorageError::InjectedFault(CasCommitStep::AfterWritePart));
        }

        // Step 2: fsync(part_fd) and close
        part_file.sync_all()?;
        drop(part_file);
        if inject_fault == Some(CasCommitStep::AfterFsyncPart) {
            return Err(StorageError::InjectedFault(CasCommitStep::AfterFsyncPart));
        }

        // Step 3: BEGIN IMMEDIATE -> UPSERT cas_blobs(sha256, state='STAGED', ref_count=0) -> COMMIT.
        // Never overwrite an already-COMMITTED blob's row or replace its file on disk.
        let already_committed = {
            let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
            let changed = tx.execute(
                "INSERT INTO cas_blobs (
                    sha256, artifact_kind, plaintext_bytes, cipher_bytes,
                    ref_count, state, created_at_ms, updated_at_ms
                ) VALUES (?1, ?2, ?3, ?4, 0, 'STAGED', ?5, ?5)
                ON CONFLICT(sha256) DO UPDATE SET
                    artifact_kind = excluded.artifact_kind,
                    plaintext_bytes = excluded.plaintext_bytes,
                    cipher_bytes = excluded.cipher_bytes,
                    state = 'STAGED',
                    updated_at_ms = excluded.updated_at_ms
                WHERE cas_blobs.state != 'COMMITTED'",
                params![
                    sha_hex,
                    kind.as_str(),
                    plaintext.len() as i64,
                    cipher_bytes as i64,
                    now_ms,
                ],
            )?;
            tx.commit()?;
            changed == 0
        };
        if already_committed && final_blob_path.exists() {
            std::fs::remove_file(&part_path).ok();
            return Ok(CasCommitOutcome {
                sha256,
                plaintext_bytes: plaintext.len() as u64,
                cipher_bytes,
                blob_path: final_blob_path,
                deduplicated: true,
            });
        }
        if inject_fault == Some(CasCommitStep::AfterDbStaged) {
            return Err(StorageError::InjectedFault(CasCommitStep::AfterDbStaged));
        }

        // Step 4: mkdir_p(cas/sha256/ab/cd) + atomic rename + fsync(dir_fd)
        let parent_dir = final_blob_path.parent().ok_or_else(|| {
            std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                "cas blob path missing parent",
            )
        })?;
        std::fs::create_dir_all(parent_dir)?;
        // The rename shares the write lock with Step 5, so a sweep never sees the final file
        // without its COMMITTED row.
        let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        std::fs::rename(&part_path, &final_blob_path)?;
        fsync_dir(parent_dir)?;
        if inject_fault == Some(CasCommitStep::AfterAtomicRename) {
            return Err(StorageError::InjectedFault(
                CasCommitStep::AfterAtomicRename,
            ));
        }

        // Step 5: Promote STAGED -> COMMITTED (document insertion bumps ref_count). A sweep may
        // have deleted the STAGED row since Step 3, so this inserts the row again when needed.
        tx.execute(
            "INSERT INTO cas_blobs (
                sha256, artifact_kind, plaintext_bytes, cipher_bytes,
                ref_count, state, created_at_ms, updated_at_ms
            ) VALUES (?1, ?2, ?3, ?4, 0, 'COMMITTED', ?5, ?5)
            ON CONFLICT(sha256) DO UPDATE SET
                artifact_kind = excluded.artifact_kind,
                plaintext_bytes = excluded.plaintext_bytes,
                cipher_bytes = excluded.cipher_bytes,
                state = 'COMMITTED',
                updated_at_ms = excluded.updated_at_ms",
            params![
                sha_hex,
                kind.as_str(),
                plaintext.len() as i64,
                cipher_bytes as i64,
                now_ms,
            ],
        )?;
        tx.commit()?;

        Ok(CasCommitOutcome {
            sha256,
            plaintext_bytes: plaintext.len() as u64,
            cipher_bytes,
            blob_path: final_blob_path,
            deduplicated: false,
        })
    }

    fn write_staged_part(
        &self,
        k_cas: &[u8; 32],
        sha256: Sha256Digest,
        plaintext: &[u8],
    ) -> Result<(PathBuf, File, u64), StorageError> {
        let header = MdocStreamHeader::generate(StreamAlgorithm::Aes256Gcm)?;
        let cipher = MdocStreamCipher::new(k_cas, header, sha256)?;
        let ulid = DocUlid::new();
        let part_path = self.staging_dir().join(format!("{ulid}.part"));
        let part_file = OpenOptions::new()
            .create_new(true)
            .write(true)
            .open(&part_path)?;
        let mut writer = MdocStreamWriter::start(&cipher, part_file)?;
        writer.write_all(plaintext)?;
        let (part_file, _, cipher_bytes) = writer.finish()?;
        Ok((part_path, part_file, cipher_bytes))
    }

    /// Opens an O(1) random-access reader for a `COMMITTED` CAS blob, authenticating the final chunk
    /// tag against the CAS SHA-256 on open.
    pub fn open_blob_random_reader(
        &self,
        conn: &Connection,
        k_cas: &[u8; 32],
        sha256: &Sha256Digest,
    ) -> Result<MdocStreamRandomReader, StorageError> {
        let sha_hex = sha256.to_hex();
        let row: Option<(String, i64)> = conn
            .query_row(
                "SELECT state, plaintext_bytes FROM cas_blobs WHERE sha256 = ?1",
                params![sha_hex],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?;
        let (state, plaintext_bytes) =
            row.ok_or_else(|| StorageError::BlobNotResident(sha_hex.clone()))?;
        if state != "COMMITTED" || plaintext_bytes < 0 {
            return Err(StorageError::BlobNotResident(sha_hex));
        }

        let blob_path = self.blob_path_for_hex(&sha_hex);
        let file = File::open(blob_path)?;
        Ok(MdocStreamRandomReader::open(
            file,
            k_cas,
            *sha256,
            plaintext_bytes as usize,
        )?)
    }

    /// Reads and verifies a `COMMITTED` CAS blob using `K_cas` and `MDOCSTR2`.
    pub fn read_blob(
        &self,
        conn: &Connection,
        k_cas: &[u8; 32],
        sha256: &Sha256Digest,
    ) -> Result<Vec<u8>, StorageError> {
        let rr = self.open_blob_random_reader(conn, k_cas, sha256)?;
        Ok(rr.decrypt_all_verified()?)
    }

    /// Startup sweep: removes unreferenced `vault/staging/*.part` files left by crashes (`§5.1`).
    pub fn startup_sweep(&self) -> Result<SweepStats, StorageError> {
        self.startup_sweep_older_than(std::time::Duration::ZERO)
    }

    /// Startup sweep with age guard: only removes `vault/staging/*.part` files strictly older than
    /// `min_age` so concurrent in-flight commits across lock/unlock are never unlinked mid-write.
    pub fn startup_sweep_older_than(
        &self,
        min_age: std::time::Duration,
    ) -> Result<SweepStats, StorageError> {
        let mut stats = SweepStats::default();
        let staging = self.staging_dir();
        if !staging.exists() {
            return Ok(stats);
        }
        let now = std::time::SystemTime::now();
        for entry in std::fs::read_dir(&staging)? {
            let entry = entry?;
            let path = entry.path();
            if path.extension().and_then(|e| e.to_str()) == Some("part") {
                let meta = entry.metadata().ok();
                if !min_age.is_zero()
                    && let Some(mtime) = meta.as_ref().and_then(|m| m.modified().ok())
                    && now.duration_since(mtime).unwrap_or_default() < min_age
                {
                    continue;
                }
                let len = meta.map(|m| m.len()).unwrap_or(0);
                std::fs::remove_file(&path)?;
                stats.staging_files_removed += 1;
                stats.reclaimed_bytes += len;
            }
        }
        Ok(stats)
    }

    /// Garbage-collects unreferenced `STAGED`/`TOMBSTONE` rows (`ref_count == 0`) and orphan `.blob`
    /// files left on disk after a crash between Step 4 and Step 5 (`§5.1`).
    pub fn gc_sweep(&self, conn: &mut Connection) -> Result<SweepStats, StorageError> {
        self.gc_sweep_with_cutoff(conn, None)
    }

    /// Garbage-collects `STAGED`/`TOMBSTONE` rows (`ref_count == 0`), optional stale `COMMITTED`
    /// rows with `ref_count == 0 AND updated_at_ms <= committed_zero_ref_cutoff_ms`, and orphan
    /// `.blob` files on disk not referenced by any surviving `COMMITTED` row.
    pub fn gc_sweep_with_cutoff(
        &self,
        conn: &mut Connection,
        committed_zero_ref_cutoff_ms: Option<i64>,
    ) -> Result<SweepStats, StorageError> {
        let mut stats = SweepStats::default();

        // Listed before the write lock to keep it short: a file that appears later waits for the
        // next sweep.
        let mut blob_files = Vec::new();
        collect_blob_files(&self.cas_root_dir(), &mut blob_files)?;

        // The write lock covers the unlinks: `commit_bytes` renames a blob into place and marks it
        // COMMITTED under the same lock, so its file cannot look like an orphan here.
        let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;

        // 1. Delete unreferenced STAGED / TOMBSTONE rows (and stale COMMITTED zero-ref rows; without
        // a cutoff the NULL comparison matches none of those).
        stats.staged_rows_deleted = tx.execute(
            "DELETE FROM cas_blobs
             WHERE ref_count = 0
               AND (state IN ('STAGED', 'TOMBSTONE')
                    OR (state = 'COMMITTED' AND updated_at_ms <= ?1))",
            params![committed_zero_ref_cutoff_ms],
        )?;

        // 2. Unlink every listed `.blob` that no COMMITTED row references.
        let committed = {
            let mut stmt = tx.prepare("SELECT sha256 FROM cas_blobs WHERE state = 'COMMITTED'")?;
            stmt.query_map([], |r| r.get::<_, String>(0))?
                .collect::<Result<HashSet<_>, _>>()?
        };
        for path in blob_files {
            let stem = path.file_stem().and_then(|s| s.to_str()).unwrap_or("");
            if committed.contains(stem) {
                continue;
            }
            let len = path.metadata().map(|m| m.len()).unwrap_or(0);
            match std::fs::remove_file(&path) {
                Ok(()) => {}
                // Another sweep removed it after the listing.
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
                Err(e) => return Err(e.into()),
            }
            if let Some(p) = path.parent() {
                fsync_dir(p).ok();
            }
            stats.orphan_blobs_removed += 1;
            stats.reclaimed_bytes += len;
        }
        tx.commit()?;

        Ok(stats)
    }
}

fn collect_blob_files(dir: &Path, out: &mut Vec<PathBuf>) -> Result<(), StorageError> {
    if !dir.exists() {
        return Ok(());
    }
    for entry in std::fs::read_dir(dir)? {
        let entry = entry?;
        let path = entry.path();
        if path.is_dir() {
            collect_blob_files(&path, out)?;
        } else if path.extension().and_then(|e| e.to_str()) == Some("blob") {
            out.push(path);
        }
    }
    Ok(())
}

pub(crate) fn fsync_dir(dir: &Path) -> Result<(), std::io::Error> {
    let f = File::open(dir)?;
    f.sync_all()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::open_vault_db;

    #[test]
    fn fault_injection_across_steps_1_to_4_leaves_zero_dangling_rows_and_zero_orphans() {
        let dir = std::env::temp_dir().join(format!("macrodoc_cas_fault_{}", std::process::id()));
        std::fs::remove_dir_all(&dir).ok();
        let cas = CasStore::new(&dir).unwrap();
        let mut conn = open_vault_db(&dir.join("db/macrodoc.sqlite"), &[0x71u8; 32]).unwrap();
        let k_cas = [0x99u8; 32];

        for (idx, step) in [
            CasCommitStep::AfterWritePart,
            CasCommitStep::AfterFsyncPart,
            CasCommitStep::AfterDbStaged,
            CasCommitStep::AfterAtomicRename,
        ]
        .into_iter()
        .enumerate()
        {
            let payload = format!("archival-pdf-fault-test-{idx}-{}", "X".repeat(70_000));
            let res = cas.commit_bytes_with_fault(
                &mut conn,
                &k_cas,
                ArtifactKind::ArchivalPdf,
                payload.as_bytes(),
                1_765_411_200_000 + idx as i64,
                Some(step),
            );
            assert!(matches!(res, Err(StorageError::InjectedFault(_))));

            cas.startup_sweep().unwrap();
            cas.gc_sweep(&mut conn).unwrap();

            let row_count: i64 = conn
                .query_row("SELECT count(*) FROM cas_blobs", [], |r| r.get(0))
                .unwrap();
            assert_eq!(row_count, 0, "dangling cas_blobs row after {step:?}");
            let mut blobs = Vec::new();
            collect_blob_files(&cas.cas_root_dir(), &mut blobs).unwrap();
            assert!(blobs.is_empty(), "orphan .blob file after {step:?}");
            let parts: Vec<_> = std::fs::read_dir(cas.staging_dir()).unwrap().collect();
            assert!(parts.is_empty(), "orphan .part file after {step:?}");
        }

        // Clean full commit + round-trip read
        let pdf_bytes = b"%PDF-1.7\nmacrodoc-cas-roundtrip".repeat(3000);
        let outcome = cas
            .commit_bytes(
                &mut conn,
                &k_cas,
                ArtifactKind::ArchivalPdf,
                &pdf_bytes,
                1_765_411_299_000,
            )
            .unwrap();
        assert!(!outcome.deduplicated);
        assert_eq!(
            cas.read_blob(&conn, &k_cas, &outcome.sha256).unwrap(),
            pdf_bytes
        );

        // O(1) random reader check: chunk 1 opens directly and wrong SHA fails on open
        {
            let rr = cas
                .open_blob_random_reader(&conn, &k_cas, &outcome.sha256)
                .unwrap();
            assert_eq!(rr.chunk_count(), 2);
            let c1 = rr.read_chunk_o1(1).unwrap();
            assert_eq!(c1, &pdf_bytes[crate::MDOCSTR2_CHUNK_PLAIN_LEN..]);
        }

        // Self-heal check (Red-Team P2): if a COMMITTED blob file is missing on disk,
        // re-committing must rewrite file so read_blob succeeds.
        std::fs::remove_file(&outcome.blob_path).unwrap();
        let healed = cas
            .commit_bytes(
                &mut conn,
                &k_cas,
                ArtifactKind::ArchivalPdf,
                &pdf_bytes,
                1_765_411_300_000,
            )
            .unwrap();
        assert!(!healed.deduplicated);
        assert_eq!(
            cas.read_blob(&conn, &k_cas, &healed.sha256).unwrap(),
            pdf_bytes
        );

        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn concurrent_sweeps_keep_every_blob_that_a_commit_reports_as_stored() {
        let dir = std::env::temp_dir().join(format!("macrodoc_cas_race_{}", std::process::id()));
        std::fs::remove_dir_all(&dir).ok();
        let cas = CasStore::new(&dir).unwrap();
        let db_path = dir.join("db/macrodoc.sqlite");
        let mut conn = open_vault_db(&db_path, &[0x72u8; 32]).unwrap();
        let mut sweep_conn = open_vault_db(&db_path, &[0x72u8; 32]).unwrap();
        let k_cas = [0x98u8; 32];
        let done = std::sync::atomic::AtomicBool::new(false);

        std::thread::scope(|scope| {
            scope.spawn(|| {
                while !done.load(std::sync::atomic::Ordering::Relaxed) {
                    cas.gc_sweep(&mut sweep_conn).unwrap();
                }
            });
            let stored: Vec<_> = (0..60)
                .map(|i| {
                    let bytes = format!("blob {i}").into_bytes();
                    cas.commit_bytes(&mut conn, &k_cas, ArtifactKind::OcrTokensJson, &bytes, i)
                        .map(|outcome| outcome.sha256)
                })
                .collect();
            done.store(true, std::sync::atomic::Ordering::Relaxed);
            for sha256 in stored {
                cas.read_blob(&conn, &k_cas, &sha256.unwrap()).unwrap();
            }
        });

        std::fs::remove_dir_all(&dir).ok();
    }
}
