// SPDX-License-Identifier: MPL-2.0

//! `KEK_recovery` + encrypted `.mdocbackup` archive (`tar` + `zstd` + `HPKE`/`MDOCSTR2`)
//! enabling 100% vault key & CAS recovery after Keychain loss (`errSecItemNotFound -25300`).

use std::fs::{File, OpenOptions};
use std::io::{BufReader, Read, Write};
use std::path::{Component, Path, PathBuf};

use hpke::aead::ChaCha20Poly1305;
use hpke::kdf::HkdfSha256;
use hpke::kem::X25519HkdfSha256;
use hpke::{
    Deserializable, Kem as KemTrait, OpModeR, OpModeS, Serializable, setup_receiver, setup_sender,
};
use rand::TryRng;
use rand::rngs::SysRng;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use thiserror::Error;
use zeroize::{Zeroize, Zeroizing};

use macrodoc_imaging::Sha256Digest;

use crate::mdocstr2::{
    MDOCSTR2_HEADER_LEN, MdocStreamCipher, MdocStreamHeader, MdocStreamReader, MdocStreamWriter,
    StreamAlgorithm, StreamError,
};

const BACKUP_MAGIC: &[u8; 8] = b"MDOCBAK1";
const BACKUP_HPKE_INFO: &[u8] = b"macrodoc.v1.recovery.backup";
const BACKUP_KEY_AAD: &[u8] = b"mdocbak1-kbackup";

type Kem = X25519HkdfSha256;
type Aead = ChaCha20Poly1305;
type Kdf = HkdfSha256;

#[derive(Debug, Error)]
pub enum RecoveryError {
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),
    #[error("JSON serialization error: {0}")]
    Json(#[from] serde_json::Error),
    #[error("MDOCSTR2 stream error: {0}")]
    Stream(#[from] StreamError),
    #[error("HPKE key recovery unwrap failed")]
    HpkeFailed,
    #[error("invalid .mdocbackup header or corrupted archive")]
    InvalidArchive,
    #[error("invalid KEK_recovery hex string")]
    InvalidRecoveryKey,
    #[error("CSPRNG failure")]
    RngFailed,
}

/// 256-bit `KEK_recovery` held offline by the user to recover after `errSecItemNotFound (-25300)`.
#[derive(Clone)]
pub struct RecoveryKey(Zeroizing<[u8; 32]>);

impl Drop for RecoveryKey {
    fn drop(&mut self) {
        self.0.zeroize();
    }
}

impl RecoveryKey {
    pub fn generate() -> Result<Self, RecoveryError> {
        let mut raw = Zeroizing::new([0u8; 32]);
        SysRng
            .try_fill_bytes(raw.as_mut())
            .map_err(|_| RecoveryError::RngFailed)?;
        Ok(Self(raw))
    }

    pub fn from_bytes(bytes: [u8; 32]) -> Self {
        Self(Zeroizing::new(bytes))
    }

    pub fn as_bytes(&self) -> &[u8; 32] {
        &self.0
    }

    pub fn to_hex(&self) -> Zeroizing<String> {
        let mut out = Zeroizing::new(String::with_capacity(64));
        for b in self.0.iter() {
            use std::fmt::Write;
            write!(&mut *out, "{b:02x}").ok();
        }
        out
    }

    pub fn from_hex(hex_str: &str) -> Result<Self, RecoveryError> {
        let trimmed = hex_str.trim();
        let digest =
            Sha256Digest::from_hex(trimmed).map_err(|_| RecoveryError::InvalidRecoveryKey)?;
        Ok(Self(Zeroizing::new(digest.0)))
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BackupManifest {
    pub version: u32,
    pub vault_uuid: String,
    pub created_at_ms: i64,
    pub cas_blob_count: usize,
    pub has_vault_db: bool,
}

#[derive(Debug, Clone)]
pub struct BackupCasPath<'a> {
    pub relpath: &'a str,
    pub path: &'a Path,
}

/// Constant-RAM streaming restore result referencing extracted files staged on disk.
pub struct RestoredVaultBackupFiles {
    pub manifest: BackupManifest,
    pub k_vault: Zeroizing<[u8; 32]>,
    pub staged_vault_db: Option<PathBuf>,
    pub staged_cas_files: Vec<(String, PathBuf)>,
}

/// Streams an encrypted `.mdocbackup` archive directly from disk paths (constant RAM even on
/// multi-hundred-MiB vaults) without loading CAS blobs or `macrodoc.sqlite` into memory.
pub fn export_encrypted_backup_from_paths(
    kek_recovery: &RecoveryKey,
    vault_uuid: &str,
    created_at_ms: i64,
    k_vault: &[u8; 32],
    vault_db_path: Option<&Path>,
    cas_files: &[BackupCasPath<'_>],
    out_path: &Path,
) -> Result<BackupManifest, RecoveryError> {
    if let Some(parent) = out_path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let manifest = BackupManifest {
        version: 1,
        vault_uuid: vault_uuid.to_owned(),
        created_at_ms,
        cas_blob_count: cas_files.len(),
        has_vault_db: vault_db_path.is_some(),
    };

    let manifest_bytes = serde_json::to_vec(&manifest)?;
    for item in cas_files {
        validate_cas_relpath(item.relpath.trim_start_matches('/'))?;
    }

    // 1. Pass 1 (constant RAM): stream deterministic tar -> zstd -> Sha256 straight from disk.
    let hash_sink = write_backup_tar_zst_paths(
        Sha256Sink(Sha256::new()),
        &manifest_bytes,
        k_vault,
        vault_db_path,
        cas_files,
    )?;
    let tzst_sha = Sha256Digest(hash_sink.0.finalize().into());

    // 2. Wrap ephemeral K_backup via HPKE to X25519(KEK_recovery).
    let mut k_backup = Zeroizing::new([0u8; 32]);
    SysRng
        .try_fill_bytes(k_backup.as_mut())
        .map_err(|_| RecoveryError::RngFailed)?;
    let (_, rec_pk) = Kem::derive_keypair(kek_recovery.as_bytes());
    let (enc, mut hpke_ctx) =
        setup_sender::<Aead, Kdf, Kem>(&OpModeS::Base, &rec_pk, BACKUP_HPKE_INFO)
            .map_err(|_| RecoveryError::HpkeFailed)?;
    let wrapped_k_backup = hpke_ctx
        .seal(k_backup.as_ref(), BACKUP_KEY_AAD)
        .map_err(|_| RecoveryError::HpkeFailed)?;
    let enc_bytes = enc.to_bytes();
    if enc_bytes.len() != 32 || wrapped_k_backup.len() != 48 {
        return Err(RecoveryError::HpkeFailed);
    }

    // 3. Pass 2: stream tar -> zstd -> 64 KiB MDOCSTR2 directly to atomic `.part`, fsync & rename.
    let header = MdocStreamHeader::generate(StreamAlgorithm::Aes256Gcm)?;
    let cipher = MdocStreamCipher::new(&k_backup, header, tzst_sha)?;
    let tmp_out = out_path.with_extension("mdocbackup.part");
    let write_res: Result<(), RecoveryError> = (|| {
        let mut dst = OpenOptions::new()
            .create(true)
            .truncate(true)
            .write(true)
            .open(&tmp_out)?;
        dst.write_all(BACKUP_MAGIC)?;
        dst.write_all(&enc_bytes)?;
        dst.write_all(&wrapped_k_backup)?;
        dst.write_all(&tzst_sha.0)?;

        let stream_writer = MdocStreamWriter::start(&cipher, dst)?;
        let stream_writer = write_backup_tar_zst_paths(
            stream_writer,
            &manifest_bytes,
            k_vault,
            vault_db_path,
            cas_files,
        )?;
        let (dst, _, _) = stream_writer.finish()?;
        dst.sync_data()?;
        Ok(())
    })();
    if let Err(err) = write_res {
        std::fs::remove_file(&tmp_out).ok();
        return Err(err);
    }
    std::fs::rename(&tmp_out, out_path)?;
    Ok(manifest)
}

/// Constant-RAM streaming restore from `.mdocbackup` into `staging_dir` on disk.
/// Authenticates every `MDOCSTR2` chunk and the full archive SHA-256 before returning.
pub fn restore_encrypted_backup_to_dir(
    kek_recovery: &RecoveryKey,
    backup_path: &Path,
    staging_dir: &Path,
) -> Result<RestoredVaultBackupFiles, RecoveryError> {
    std::fs::create_dir_all(staging_dir)?;
    let mut reader = BufReader::new(File::open(backup_path)?);
    let mut prefix = [0u8; 8 + 32 + 48 + 32 + MDOCSTR2_HEADER_LEN];
    reader
        .read_exact(&mut prefix)
        .map_err(|_| RecoveryError::InvalidArchive)?;
    if &prefix[..8] != BACKUP_MAGIC {
        return Err(RecoveryError::InvalidArchive);
    }

    let enc = <Kem as KemTrait>::EncappedKey::from_bytes(&prefix[8..40])
        .map_err(|_| RecoveryError::HpkeFailed)?;
    let (rec_sk, _) = Kem::derive_keypair(kek_recovery.as_bytes());
    let mut hpke_ctx =
        setup_receiver::<Aead, Kdf, Kem>(&OpModeR::Base, &rec_sk, &enc, BACKUP_HPKE_INFO)
            .map_err(|_| RecoveryError::HpkeFailed)?;
    let unwrapped = Zeroizing::new(
        hpke_ctx
            .open(&prefix[40..88], BACKUP_KEY_AAD)
            .map_err(|_| RecoveryError::HpkeFailed)?,
    );
    if unwrapped.len() != 32 {
        return Err(RecoveryError::HpkeFailed);
    }
    let mut k_backup = Zeroizing::new([0u8; 32]);
    k_backup.copy_from_slice(&unwrapped);

    let mut sha_arr = [0u8; 32];
    sha_arr.copy_from_slice(&prefix[88..120]);
    let expected_sha = Sha256Digest(sha_arr);

    let header = MdocStreamHeader::parse(&prefix[120..120 + MDOCSTR2_HEADER_LEN])?;
    let cipher = MdocStreamCipher::new(&k_backup, header, expected_sha)?;
    let stream_reader = MdocStreamReader::open(&cipher, reader, true)?;
    let mut zstd_dec = zstd::stream::Decoder::new(stream_reader)?;

    let mut manifest: Option<BackupManifest> = None;
    let mut k_vault: Option<Zeroizing<[u8; 32]>> = None;
    let mut staged_vault_db: Option<PathBuf> = None;
    let mut staged_cas_files: Vec<(String, PathBuf)> = Vec::new();

    {
        let mut archive = tar::Archive::new(&mut zstd_dec);
        for entry_res in archive.entries()? {
            let mut entry = entry_res?;
            let path_str = entry.path()?.to_string_lossy().into_owned();
            if path_str == "manifest.json" {
                let mut data = Vec::new();
                entry.read_to_end(&mut data)?;
                manifest = Some(serde_json::from_slice(&data)?);
            } else if path_str == "vault_key.bin" {
                let mut data = Zeroizing::new(Vec::new());
                entry.read_to_end(&mut data)?;
                if data.len() != 32 {
                    return Err(RecoveryError::InvalidArchive);
                }
                let mut kv = Zeroizing::new([0u8; 32]);
                kv.copy_from_slice(&data);
                k_vault = Some(kv);
            } else if path_str == "vault/db/macrodoc.sqlite" {
                let db_out = staging_dir.join("macrodoc.sqlite");
                let mut f = File::create(&db_out)?;
                std::io::copy(&mut entry, &mut f)?;
                f.sync_all()?;
                staged_vault_db = Some(db_out);
            } else if let Some(rel) = path_str.strip_prefix("vault/cas/") {
                validate_cas_relpath(rel)?;
                let cas_out = staging_dir.join("cas").join(rel);
                if let Some(parent) = cas_out.parent() {
                    std::fs::create_dir_all(parent)?;
                }
                let mut f = File::create(&cas_out)?;
                std::io::copy(&mut entry, &mut f)?;
                staged_cas_files.push((rel.to_owned(), cas_out));
            }
        }
    }

    // Drain any trailing zstd/tar padding bytes through MdocStreamReader so final-chunk tag and
    // full archive SHA-256 are strictly verified before returning!
    let mut drain = [0u8; 4096];
    while zstd_dec.read(&mut drain)? > 0 {}
    let mut inner_reader = zstd_dec.finish();
    while inner_reader.read(&mut drain)? > 0 {}

    Ok(RestoredVaultBackupFiles {
        manifest: manifest.ok_or(RecoveryError::InvalidArchive)?,
        k_vault: k_vault.ok_or(RecoveryError::InvalidArchive)?,
        staged_vault_db,
        staged_cas_files,
    })
}

fn validate_cas_relpath(rel: &str) -> Result<(), RecoveryError> {
    if rel.is_empty() || rel.contains('\\') || rel.contains('\0') {
        return Err(RecoveryError::InvalidArchive);
    }
    let mut has_normal = false;
    for comp in Path::new(rel).components() {
        match comp {
            Component::Normal(_) => has_normal = true,
            _ => return Err(RecoveryError::InvalidArchive),
        }
    }
    if !has_normal {
        return Err(RecoveryError::InvalidArchive);
    }
    Ok(())
}

struct Sha256Sink(Sha256);

impl Write for Sha256Sink {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.0.update(buf);
        Ok(buf.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

fn write_backup_tar_zst_paths<W: Write>(
    writer: W,
    manifest_bytes: &[u8],
    k_vault: &[u8; 32],
    vault_db_path: Option<&Path>,
    cas_files: &[BackupCasPath<'_>],
) -> Result<W, RecoveryError> {
    let zstd_enc = zstd::stream::Encoder::new(writer, 3)?;
    let mut tar_builder = tar::Builder::new(zstd_enc);

    append_tar_entry(&mut tar_builder, "manifest.json", manifest_bytes)?;
    append_tar_entry(&mut tar_builder, "vault_key.bin", k_vault)?;

    if let Some(db_path) = vault_db_path {
        append_tar_file(&mut tar_builder, "vault/db/macrodoc.sqlite", db_path)?;
    }
    for item in cas_files {
        let entry_name = format!("vault/cas/{}", item.relpath.trim_start_matches('/'));
        append_tar_file(&mut tar_builder, &entry_name, item.path)?;
    }

    let zstd_enc = tar_builder.into_inner()?;
    Ok(zstd_enc.finish()?)
}

fn append_tar_file<W: Write>(
    builder: &mut tar::Builder<W>,
    relpath: &str,
    src_path: &Path,
) -> Result<(), RecoveryError> {
    let mut f = File::open(src_path)?;
    let len = f.metadata()?.len();
    let mut header = tar::Header::new_ustar();
    header.set_size(len);
    header.set_mode(0o600);
    header.set_mtime(1_765_411_200);
    header.set_cksum();
    builder.append_data(&mut header, relpath, &mut f)?;
    Ok(())
}

fn append_tar_entry<W: Write>(
    builder: &mut tar::Builder<W>,
    relpath: &str,
    data: &[u8],
) -> Result<(), RecoveryError> {
    let mut header = tar::Header::new_ustar();
    header.set_size(data.len() as u64);
    header.set_mode(0o600);
    header.set_mtime(1_765_411_200);
    header.set_cksum();
    builder.append_data(&mut header, relpath, data)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recovery_backup_recovers_keys_and_cas_after_keychain_loss() {
        let mut orig_k_vault = Zeroizing::new([0u8; 32]);
        for (i, b) in orig_k_vault.iter_mut().enumerate() {
            *b = (i as u8).wrapping_mul(7).wrapping_add(13);
        }

        let kek_recovery = RecoveryKey::generate().unwrap();
        let rec_hex = kek_recovery.to_hex();
        let parsed_rec = RecoveryKey::from_hex(&rec_hex).unwrap();

        let dir = std::env::temp_dir().join(format!("macrodoc_recovery_{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let cas_1 = vec![0xD1u8; 1024];
        let cas_2 = vec![0xE2u8; 70_000];
        let db_bytes = b"SQLite format 3\0encrypted-payload".to_vec();

        let src_db = dir.join("src_db.sqlite");
        let src_cas1 = dir.join("c1.blob");
        let src_cas2 = dir.join("c2.blob");
        std::fs::write(&src_db, &db_bytes).unwrap();
        std::fs::write(&src_cas1, &cas_1).unwrap();
        std::fs::write(&src_cas2, &cas_2).unwrap();
        let stream_backup = dir.join("stream.mdocbackup");
        export_encrypted_backup_from_paths(
            &kek_recovery,
            "0195a3b0-1111-7000-8000-abcdef012345",
            1_765_411_200_000,
            &orig_k_vault,
            Some(&src_db),
            &[
                BackupCasPath {
                    relpath: "aa/bb/aabb.blob",
                    path: &src_cas1,
                },
                BackupCasPath {
                    relpath: "cc/dd/ccdd.blob",
                    path: &src_cas2,
                },
            ],
            &stream_backup,
        )
        .unwrap();

        // Wrong recovery key must fail closed
        let stage_dir = dir.join("restore_stage");
        let wrong_rec = RecoveryKey::generate().unwrap();
        assert!(restore_encrypted_backup_to_dir(&wrong_rec, &stream_backup, &stage_dir).is_err());

        let files =
            restore_encrypted_backup_to_dir(&parsed_rec, &stream_backup, &stage_dir).unwrap();
        assert_eq!(files.k_vault.as_ref(), orig_k_vault.as_ref());
        assert_eq!(
            std::fs::read(files.staged_vault_db.as_ref().unwrap()).unwrap(),
            db_bytes
        );
        assert_eq!(files.staged_cas_files.len(), 2);
        assert_eq!(files.staged_cas_files[0].0, "aa/bb/aabb.blob");
        assert_eq!(files.staged_cas_files[1].0, "cc/dd/ccdd.blob");
        assert_eq!(std::fs::read(&files.staged_cas_files[0].1).unwrap(), cas_1);
        assert_eq!(std::fs::read(&files.staged_cas_files[1].1).unwrap(), cas_2);

        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn export_fails_and_leaves_no_file_when_a_source_changes_between_passes() {
        let dir = std::env::temp_dir().join(format!("macrodoc_backup_race_{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let out_path = dir.join("vault.mdocbackup");
        // The second pass truncates and rewrites its own `.part` file, so using that file as a
        // source changes it between the two passes on every run.
        let part_path = out_path.with_extension("mdocbackup.part");
        std::fs::write(&part_path, vec![0xD1u8; 1024]).unwrap();

        let result = export_encrypted_backup_from_paths(
            &RecoveryKey::generate().unwrap(),
            "0195a3b0-1111-7000-8000-abcdef012345",
            1_765_411_200_000,
            &[0x42u8; 32],
            None,
            &[BackupCasPath {
                relpath: "aa/bb/aabb.blob",
                path: &part_path,
            }],
            &out_path,
        );

        assert!(matches!(
            result,
            Err(RecoveryError::Stream(
                StreamError::PlaintextHashMismatch { .. }
            ))
        ));
        assert!(!part_path.exists());
        assert!(!out_path.exists());

        std::fs::remove_dir_all(&dir).ok();
    }
}
