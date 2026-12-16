// SPDX-License-Identifier: MPL-2.0

//! Deterministic `.tar.zst` archive packaging, fail-closed `SHA-256` + signature verification,
//! path-traversal/symlink rejection, and atomic RAII staging/commit for model packs.

use std::collections::BTreeMap;
use std::fs::{self, File};
use std::io::{self, BufReader, Read, Write};
use std::path::{Path, PathBuf};

use macrodoc_imaging::{Sha256Digest, sanitize_git_relpath};
use macrodoc_ml::model_registry::{
    ExpectedPackFile, InstalledPackRecord, ModelPackError, ModelPackKind,
};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use tar::{Archive, EntryType};

use super::signature::{
    PackSignature, PackVerifyingKey, verify_pack_signature_for_digest,
    verify_pack_signature_for_pack,
};
use super::{
    DEFAULT_MAX_PACK_UNCOMPRESSED_BYTES, MAX_ARCHIVE_FILE_BYTES, default_max_uncompressed,
    next_staging_seq,
};

/// Maximum archive size allowed for legacy full-archive-in-RAM signature formats (`Ed25519Raw` / `Minisign`).
const LEGACY_FULL_BUFFER_CAP_BYTES: u64 = 64 * 1024 * 1024;

/// Offline or mirror-fetched `.tar.zst` verification & installation descriptor.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PackInstallDescriptor {
    pub pack: ModelPackKind,
    pub expected_sha256: Sha256Digest,
    pub signature: PackSignature,
    #[serde(default)]
    pub expected_files: Vec<ExpectedPackFile>,
    #[serde(default = "default_max_uncompressed")]
    pub max_uncompressed_bytes: u64,
}

struct StagingDirGuard {
    path: PathBuf,
    armed: bool,
}

impl StagingDirGuard {
    fn new(path: PathBuf) -> Self {
        Self { path, armed: true }
    }

    fn disarm(&mut self) {
        self.armed = false;
    }
}

impl Drop for StagingDirGuard {
    fn drop(&mut self) {
        if self.armed {
            fs::remove_dir_all(&self.path).ok();
        }
    }
}

/// Builds a deterministic `.tar.zst` archive from `(relpath, bytes)` slices.
pub fn build_deterministic_tar_zst(entries: &[(&str, &[u8])]) -> Result<Vec<u8>, ModelPackError> {
    let mut zstd_out = Vec::new();
    {
        let enc = zstd::stream::write::Encoder::new(&mut zstd_out, 3)?;
        let mut builder = tar::Builder::new(enc);
        builder.mode(tar::HeaderMode::Deterministic);
        for (rel, content) in entries {
            let clean = sanitize_git_relpath(rel)
                .map_err(|e| ModelPackError::UnsafeTarEntry(format!("'{rel}': {e}")))?;
            let mut hdr = tar::Header::new_gnu();
            hdr.set_size(content.len() as u64);
            hdr.set_mode(0o644);
            hdr.set_uid(0);
            hdr.set_gid(0);
            hdr.set_mtime(1_765_411_200);
            hdr.set_cksum();
            builder.append_data(&mut hdr, clean, *content)?;
        }
        let enc = builder.into_inner()?;
        enc.finish()?;
    }
    Ok(zstd_out)
}

/// Validates a tar entry path strictly against traversal, absolute paths, backslashes, NUL/bidi, and Windows names.
fn validate_tar_entry_path(
    raw_path: &str,
    entry_type: EntryType,
) -> Result<Option<String>, ModelPackError> {
    if raw_path.is_empty() {
        return Err(ModelPackError::UnsafeTarEntry("empty entry path".into()));
    }
    if raw_path == "." || raw_path == "./" {
        return if entry_type == EntryType::Directory {
            Ok(None)
        } else {
            Err(ModelPackError::UnsafeTarEntry(
                "non-directory '.' entry".into(),
            ))
        };
    }
    if raw_path.starts_with('/') || raw_path.starts_with('\\') {
        return Err(ModelPackError::UnsafeTarEntry(format!(
            "absolute path '{raw_path}'"
        )));
    }
    if raw_path.as_bytes().get(1) == Some(&b':') {
        return Err(ModelPackError::UnsafeTarEntry(format!(
            "drive-prefixed path '{raw_path}'"
        )));
    }
    let trimmed = if entry_type == EntryType::Directory {
        raw_path.trim_end_matches('/')
    } else {
        raw_path
    };
    if trimmed.is_empty() || trimmed == "." {
        return if entry_type == EntryType::Directory {
            Ok(None)
        } else {
            Err(ModelPackError::UnsafeTarEntry(raw_path.to_owned()))
        };
    }
    let clean = sanitize_git_relpath(trimmed)
        .map_err(|e| ModelPackError::UnsafeTarEntry(format!("'{raw_path}': {e}")))?;
    Ok(Some(clean))
}

fn validate_descriptor_for_install(
    descriptor: &PackInstallDescriptor,
) -> Result<(String, u64, BTreeMap<String, Sha256Digest>), ModelPackError> {
    descriptor.pack.validate()?;
    let pack_id = descriptor.pack.pack_id();

    for ef in &descriptor.expected_files {
        let _ = sanitize_git_relpath(&ef.relpath).map_err(|e| {
            ModelPackError::UnsafeTarEntry(format!("expected_files '{}': {e}", ef.relpath))
        })?;
    }

    let max_bytes = if descriptor.max_uncompressed_bytes == 0 {
        DEFAULT_MAX_PACK_UNCOMPRESSED_BYTES
    } else {
        descriptor.max_uncompressed_bytes
    };

    let expected_map: BTreeMap<String, Sha256Digest> = descriptor
        .expected_files
        .iter()
        .map(|e| (e.relpath.clone(), e.sha256))
        .collect();

    Ok((pack_id, max_bytes, expected_map))
}

fn install_pack_from_verified_reader<R: Read>(
    install_root: &Path,
    descriptor: &PackInstallDescriptor,
    actual_digest: Sha256Digest,
    pack_id: &str,
    max_bytes: u64,
    expected_map: &BTreeMap<String, Sha256Digest>,
    compressed_reader: R,
) -> Result<InstalledPackRecord, ModelPackError> {
    // Prepare atomic staging directory under `install_root` with automatic RAII rollback.
    fs::create_dir_all(install_root)?;
    let seq = next_staging_seq();
    let staging_dir = install_root.join(format!(".staging-{pack_id}-{}-{seq}", std::process::id()));
    fs::create_dir_all(&staging_dir)?;
    let mut guard = StagingDirGuard::new(staging_dir.clone());

    // Stream zstd -> tar into staging directory with path traversal & bomb checks.
    let zstd_dec = zstd::stream::read::Decoder::new(compressed_reader)?;
    let bounded_reader = zstd_dec.take(max_bytes.saturating_add(1));
    let mut archive = Archive::new(bounded_reader);

    let mut installed_files = BTreeMap::new();
    let mut total_extracted_bytes: u64 = 0;

    for entry_res in archive.entries()? {
        let mut entry = entry_res?;
        let entry_type = entry.header().entry_type();
        if !matches!(entry_type, EntryType::Regular | EntryType::Directory) {
            return Err(ModelPackError::UnsafeTarEntry(format!(
                "forbidden tar entry type {entry_type:?}"
            )));
        }

        let raw_path_bytes = entry.path_bytes();
        let raw_path = std::str::from_utf8(raw_path_bytes.as_ref())
            .map_err(|_| ModelPackError::UnsafeTarEntry("non-UTF-8 tar entry path".into()))?;
        let Some(clean_rel) = validate_tar_entry_path(raw_path, entry_type)? else {
            continue;
        };

        let dst_path = staging_dir.join(&clean_rel);
        if entry_type == EntryType::Directory {
            fs::create_dir_all(&dst_path)?;
            continue;
        }

        if let Some(parent) = dst_path.parent() {
            fs::create_dir_all(parent)?;
        }

        let mut file_hasher = Sha256::new();
        let mut out_file = File::create(&dst_path)?;
        let mut buf = [0u8; 16_384];
        loop {
            let n = entry.read(&mut buf)?;
            if n == 0 {
                break;
            }
            total_extracted_bytes = total_extracted_bytes.saturating_add(n as u64);
            if total_extracted_bytes > max_bytes {
                return Err(ModelPackError::UncompressedLimitExceeded(max_bytes));
            }
            file_hasher.update(&buf[..n]);
            out_file.write_all(&buf[..n])?;
        }
        out_file.sync_all()?;

        let file_sha = Sha256Digest(file_hasher.finalize().into());
        if let Some(exp_sha) = expected_map.get(&clean_rel)
            && !file_sha.ct_eq(exp_sha)
        {
            return Err(ModelPackError::Sha256Mismatch {
                expected: exp_sha.to_hex(),
                actual: file_sha.to_hex(),
            });
        }
        installed_files.insert(clean_rel, file_sha);
    }

    // Ensure bounded decompression stream did not hit overflow cap
    if total_extracted_bytes > max_bytes {
        return Err(ModelPackError::UncompressedLimitExceeded(max_bytes));
    }

    // Verify all expected files are present
    for req_path in expected_map.keys() {
        if !installed_files.contains_key(req_path) {
            return Err(ModelPackError::MissingExpectedFile(req_path.clone()));
        }
    }

    let record = InstalledPackRecord {
        pack: descriptor.pack.clone(),
        pack_id: pack_id.to_owned(),
        upstream_repo: descriptor.pack.upstream_repo().to_owned(),
        spdx_license: descriptor.pack.spdx_license().to_owned(),
        archive_sha256: actual_digest,
        files: installed_files,
        total_bytes: total_extracted_bytes,
    };

    // Write receipt inside staging BEFORE atomic directory swap
    let receipt_path = staging_dir.join("pack.installed.json");
    let receipt_json = serde_json::to_vec_pretty(&record)?;
    {
        let mut rf = File::create(&receipt_path)?;
        rf.write_all(&receipt_json)?;
        rf.sync_all()?;
    }

    // Atomic swap into final `<install_root>/<pack_id>` with backup rollback if replacing an existing pack.
    let final_dir = install_root.join(pack_id);
    let backup_dir = install_root.join(format!(".backup-{pack_id}-{}-{seq}", std::process::id()));
    let had_existing = final_dir.exists();
    if had_existing {
        fs::rename(&final_dir, &backup_dir)?;
    }

    match fs::rename(&staging_dir, &final_dir) {
        Ok(()) => {
            guard.disarm();
            if had_existing {
                fs::remove_dir_all(&backup_dir).ok();
            }
            Ok(record)
        }
        Err(e) => {
            if had_existing && backup_dir.exists() {
                fs::rename(&backup_dir, &final_dir).ok();
            }
            Err(ModelPackError::Io(e))
        }
    }
}

/// Verifies `SHA-256` and `Ed25519`/`minisign` signature on `archive_bytes` BEFORE staging extraction,
/// rejects unsafe tar entries, extracts atomically into a staging directory, verifies optional per-file
/// SHA-256 digests, and atomically commits into `install_root/<pack_id>`.
///
/// Guarantees `0` partial files or staging directories remain on disk on any failure.
pub fn install_pack_from_tar_zst_bytes(
    install_root: &Path,
    descriptor: &PackInstallDescriptor,
    verifying_key: &PackVerifyingKey,
    archive_bytes: &[u8],
) -> Result<InstalledPackRecord, ModelPackError> {
    let (pack_id, max_bytes, expected_map) = validate_descriptor_for_install(descriptor)?;

    // 1. Fail-closed full-archive SHA-256 check BEFORE touching disk or decompressing.
    let actual_digest_bytes: [u8; 32] = Sha256::digest(archive_bytes).into();
    let actual_digest = Sha256Digest(actual_digest_bytes);
    if !actual_digest.ct_eq(&descriptor.expected_sha256) {
        return Err(ModelPackError::Sha256Mismatch {
            expected: descriptor.expected_sha256.to_hex(),
            actual: actual_digest.to_hex(),
        });
    }

    // 2. Fail-closed offline Ed25519 / minisign signature check BEFORE touching disk or decompressing.
    verify_pack_signature_for_pack(
        verifying_key,
        &descriptor.signature,
        archive_bytes,
        &pack_id,
    )?;

    // 3-5. Extract & commit atomically.
    install_pack_from_verified_reader(
        install_root,
        descriptor,
        actual_digest,
        &pack_id,
        max_bytes,
        &expected_map,
        io::Cursor::new(archive_bytes),
    )
}

/// Offline `.tar.zst` file import enforcing `MAX_ARCHIVE_FILE_BYTES`.
///
/// `PackSignature::MinisignSha256` streams in `64 KiB` chunks with `O(1)` memory (`0` full-archive `Vec<u8>`),
/// verifying SHA-256 + Ed25519 signature BEFORE opening `zstd`. Legacy `Ed25519Raw`/`Minisign` signatures
/// remain supported for small (`<= 64 MiB`) archives.
pub fn install_pack_from_tar_zst_file(
    install_root: &Path,
    descriptor: &PackInstallDescriptor,
    verifying_key: &PackVerifyingKey,
    archive_path: &Path,
) -> Result<InstalledPackRecord, ModelPackError> {
    let (pack_id, max_bytes, expected_map) = validate_descriptor_for_install(descriptor)?;
    let mut file = File::open(archive_path)?;
    let meta = file.metadata()?;
    if meta.len() > MAX_ARCHIVE_FILE_BYTES {
        return Err(ModelPackError::UncompressedLimitExceeded(
            MAX_ARCHIVE_FILE_BYTES,
        ));
    }

    if matches!(descriptor.signature, PackSignature::MinisignSha256 { .. }) {
        // 1. Stream-hash in 64 KiB chunks (constant RAM).
        let mut hasher = Sha256::new();
        let mut buf = vec![0u8; 64 * 1024];
        let mut total_read: u64 = 0;
        loop {
            let n = file.read(&mut buf)?;
            if n == 0 {
                break;
            }
            total_read = total_read.saturating_add(n as u64);
            if total_read > MAX_ARCHIVE_FILE_BYTES {
                return Err(ModelPackError::UncompressedLimitExceeded(
                    MAX_ARCHIVE_FILE_BYTES,
                ));
            }
            hasher.update(&buf[..n]);
        }
        let actual_digest = Sha256Digest(hasher.finalize().into());
        if !actual_digest.ct_eq(&descriptor.expected_sha256) {
            return Err(ModelPackError::Sha256Mismatch {
                expected: descriptor.expected_sha256.to_hex(),
                actual: actual_digest.to_hex(),
            });
        }

        // 2. Verify domain-separated Ed25519 minisign signature BEFORE opening zstd.
        verify_pack_signature_for_digest(
            verifying_key,
            &descriptor.signature,
            &actual_digest,
            &pack_id,
        )?;

        // 3. Stream-decompress directly from BufReader<File> -> zstd -> tar.
        drop(file);
        let stream_file = File::open(archive_path)?;
        let buf_reader = BufReader::with_capacity(64 * 1024, stream_file);
        return install_pack_from_verified_reader(
            install_root,
            descriptor,
            actual_digest,
            &pack_id,
            max_bytes,
            &expected_map,
            buf_reader,
        );
    }

    if meta.len() > LEGACY_FULL_BUFFER_CAP_BYTES {
        return Err(ModelPackError::UncompressedLimitExceeded(
            LEGACY_FULL_BUFFER_CAP_BYTES,
        ));
    }
    let mut bytes = Vec::with_capacity(meta.len() as usize);
    file.take(LEGACY_FULL_BUFFER_CAP_BYTES + 1)
        .read_to_end(&mut bytes)?;
    if bytes.len() as u64 > LEGACY_FULL_BUFFER_CAP_BYTES {
        return Err(ModelPackError::UncompressedLimitExceeded(
            LEGACY_FULL_BUFFER_CAP_BYTES,
        ));
    }
    install_pack_from_tar_zst_bytes(install_root, descriptor, verifying_key, &bytes)
}
