// SPDX-License-Identifier: MPL-2.0

//! Streaming `MDOCBAK1` recovery backup export and atomic staged vault restore.

use std::path::{Path, PathBuf};

use macrodoc_imaging::sanitize_git_relpath;
use macrodoc_vault::recovery_backup::{
    BackupCasPath, RecoveryKey, export_encrypted_backup_from_paths, restore_encrypted_backup_to_dir,
};
use macrodoc_vault::{VaultSessionKeyring, open_vault_db};

use super::{RestoredBackupMeta, VaultOpError, now_unix_ms, parse_uuid_16};

fn collect_cas_paths_for_backup(
    cas_root: &Path,
    prefix: &Path,
    out: &mut Vec<(String, PathBuf)>,
) -> Result<(), VaultOpError> {
    if !cas_root.exists() {
        return Ok(());
    }
    for entry in std::fs::read_dir(cas_root)
        .map_err(|e| VaultOpError::Unavailable(format!("read cas dir: {e}")))?
    {
        let entry = entry.map_err(|e| VaultOpError::Unavailable(format!("read cas entry: {e}")))?;
        let path = entry.path();
        let rel = prefix.join(entry.file_name());
        if path.is_dir() {
            collect_cas_paths_for_backup(&path, &rel, out)?;
        } else if path.extension().and_then(|e| e.to_str()) == Some("blob") {
            out.push((rel.to_string_lossy().replace('\\', "/"), path));
        }
    }
    Ok(())
}

fn format_uuid_hex(bytes: &[u8; 16]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut s = String::with_capacity(32);
    for &b in bytes {
        s.push(char::from(HEX[usize::from(b >> 4)]));
        s.push(char::from(HEX[usize::from(b & 0x0f)]));
    }
    s
}

pub fn export_recovery_backup(
    vault_root: &Path,
    keyring: &VaultSessionKeyring,
    kek_recovery_hex: &str,
    out_path: &Path,
) -> Result<(), VaultOpError> {
    let recovery_key = RecoveryKey::from_hex(kek_recovery_hex)
        .map_err(|e| VaultOpError::InvalidConfig(e.to_string()))?;
    let k_vault = keyring.k_vault().map_err(|_| VaultOpError::VaultLocked)?;
    let k_db = keyring.k_db().map_err(|_| VaultOpError::VaultLocked)?;
    let vault_uuid_hex = format_uuid_hex(&keyring.vault_uuid());

    let db_path = vault_root.join("db/macrodoc.sqlite");
    let has_db = if db_path.is_file() {
        let conn = open_vault_db(&db_path, k_db)
            .map_err(|e| VaultOpError::Unavailable(format!("open db for backup: {e}")))?;
        conn.execute_batch("PRAGMA wal_checkpoint(TRUNCATE);")
            .map_err(|e| VaultOpError::Unavailable(format!("wal checkpoint: {e}")))?;
        drop(conn);
        true
    } else {
        false
    };

    let mut cas_paths = Vec::new();
    collect_cas_paths_for_backup(
        &vault_root.join("cas/sha256"),
        Path::new("sha256"),
        &mut cas_paths,
    )?;
    cas_paths.sort_by(|a, b| a.0.cmp(&b.0));
    let cas_items: Vec<BackupCasPath<'_>> = cas_paths
        .iter()
        .map(|(rel, path)| BackupCasPath {
            relpath: rel.as_str(),
            path: path.as_path(),
        })
        .collect();

    export_encrypted_backup_from_paths(
        &recovery_key,
        &vault_uuid_hex,
        now_unix_ms(),
        k_vault,
        has_db.then_some(db_path.as_path()),
        &cas_items,
        out_path,
    )
    .map_err(|e| VaultOpError::Unavailable(format!("export recovery backup: {e}")))?;

    Ok(())
}

pub fn restore_recovery_backup(
    vault_root: &Path,
    kek_recovery_hex: &str,
    backup_path: &Path,
) -> Result<(RestoredBackupMeta, VaultSessionKeyring), VaultOpError> {
    let recovery_key = RecoveryKey::from_hex(kek_recovery_hex)
        .map_err(|e| VaultOpError::InvalidConfig(e.to_string()))?;
    let staging_dir = vault_root.join(format!("staging/restore_{}", now_unix_ms()));
    let restored_res = restore_encrypted_backup_to_dir(&recovery_key, backup_path, &staging_dir);
    let restored = match restored_res {
        Ok(r) => r,
        Err(e) => {
            std::fs::remove_dir_all(&staging_dir).ok();
            return Err(VaultOpError::Unavailable(format!(
                "restore backup failed: {e}"
            )));
        }
    };

    let move_result: Result<(RestoredBackupMeta, VaultSessionKeyring), VaultOpError> = (|| {
        let vault_uuid = parse_uuid_16(&restored.manifest.vault_uuid)?;
        let mut kv = macrodoc_vault::random_bytes_32()
            .map_err(|e| VaultOpError::Unavailable(e.to_string()))?;
        kv.copy_from_slice(restored.k_vault.as_ref());
        let keyring = VaultSessionKeyring::unlock(vault_uuid, kv);

        if let Some(ref staged_db) = restored.staged_vault_db {
            // A backup that this build cannot open must not replace the current vault.
            let k_db = keyring.k_db().map_err(|_| VaultOpError::VaultLocked)?;
            open_vault_db(staged_db, k_db)
                .map_err(|e| VaultOpError::Unavailable(format!("open restored db: {e}")))?;

            let db_dir = vault_root.join("db");
            std::fs::create_dir_all(&db_dir)
                .map_err(|e| VaultOpError::Unavailable(format!("create db dir: {e}")))?;
            let db_path = db_dir.join("macrodoc.sqlite");
            // A WAL or SHM left by the replaced database would be replayed onto the restored one.
            for stale_suffix in ["-wal", "-shm"] {
                let stale = db_dir.join(format!("macrodoc.sqlite{stale_suffix}"));
                match std::fs::remove_file(&stale) {
                    Ok(()) => {}
                    Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                    Err(e) => {
                        return Err(VaultOpError::Unavailable(format!(
                            "remove stale {}: {e}",
                            stale.display()
                        )));
                    }
                }
            }
            std::fs::rename(staged_db, &db_path)
                .map_err(|e| VaultOpError::Unavailable(format!("rename restored db: {e}")))?;
        }

        let cas_dir = vault_root.join("cas");
        std::fs::create_dir_all(&cas_dir)
            .map_err(|e| VaultOpError::Unavailable(format!("create cas dir: {e}")))?;
        for (rel, staged_path) in &restored.staged_cas_files {
            let clean_rel = sanitize_git_relpath(rel)
                .map_err(|e| VaultOpError::InvalidIdentifier(e.to_string()))?;
            let target = cas_dir.join(&clean_rel);
            if let Some(parent) = target.parent() {
                std::fs::create_dir_all(parent)
                    .map_err(|e| VaultOpError::Unavailable(format!("create cas parent: {e}")))?;
            }
            std::fs::rename(staged_path, &target)
                .map_err(|e| VaultOpError::Unavailable(format!("install cas blob: {e}")))?;
        }

        let meta = RestoredBackupMeta {
            vault_uuid_hex: format_uuid_hex(&vault_uuid),
            created_at_ms: restored.manifest.created_at_ms,
            cas_blob_count: restored.manifest.cas_blob_count as u64,
            has_vault_db: restored.manifest.has_vault_db,
            k_vault_bytes: restored.k_vault.to_vec(),
        };
        Ok((meta, keyring))
    })();

    std::fs::remove_dir_all(&staging_dir).ok();
    move_result
}
