// SPDX-License-Identifier: MPL-2.0

//! Signed out-of-Git model pack installer (`Ed25519` / `minisign` + atomic `tar.zst`).
//!
//! Supports `core-cv` (`MobileNetV4-DocSeg-320` + `UVDoc-Crease-65x45`) and `PP-OCRv5`
//! Base/Per-Script packs via custom LAN HTTP(S) mirrors or offline `.tar.zst` import.
//!
//! Every installation enforces full `SHA-256` + offline `Ed25519` (`ed25519-dalek` / `minisign`)
//! verification **before** staging extraction, rejects path-traversal/absolute/symlink tar entries,
//! and commits atomically with RAII rollback leaving `0` partial files on any failure.

mod installer;
mod lan_mirror;
mod signature;

use std::sync::atomic::{AtomicU64, Ordering};

use serde::{Deserialize, Serialize};

pub use installer::{
    PackInstallDescriptor, build_deterministic_tar_zst, install_pack_from_tar_zst_bytes,
    install_pack_from_tar_zst_file,
};
pub use lan_mirror::{
    LanMirrorDescriptor, PackCatalogDocument, PackPairingInfo,
    fetch_and_install_pack_from_lan_mirror, fetch_lan_pack_catalog,
    fetch_lan_pack_catalog_blocking, install_pack_from_lan_blocking, parse_pairing_uri,
};
pub use macrodoc_ml::model_registry::{
    ExpectedPackFile, InstalledPackRecord, MAX_RECEIPT_JSON_BYTES as MAX_CATALOG_JSON_BYTES,
    ModelPackError, ModelPackKind, OnnxModelKind, VerifiedInstalledPack, list_installed_packs,
    remove_installed_pack, resolve_verified_model_file, validate_pack_id_clean, verify_file_sha256,
    verify_installed_pack,
};
pub use signature::{
    PackSignature, PackSigningKey, PackVerifyingKey, verify_pack_signature_for_digest,
    verify_pack_signature_for_pack,
};

/// Default maximum decompressed pack payload (2 GiB) preventing zstd/tar decompression bombs.
pub const DEFAULT_MAX_PACK_UNCOMPRESSED_BYTES: u64 = 2 * 1024 * 1024 * 1024;
/// Maximum `.tar.zst` archive file read cap (1 GiB).
pub const MAX_ARCHIVE_FILE_BYTES: u64 = 1024 * 1024 * 1024;

static STAGING_SEQ: AtomicU64 = AtomicU64::new(1);

pub(super) fn next_staging_seq() -> u64 {
    STAGING_SEQ.fetch_add(1, Ordering::Relaxed)
}

pub(super) fn default_max_uncompressed() -> u64 {
    DEFAULT_MAX_PACK_UNCOMPRESSED_BYTES
}

/// Built-in metadata entry describing an opt-in downloadable model pack.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PackCatalogEntry {
    pub pack: ModelPackKind,
    pub pack_id: String,
    pub upstream_repo: String,
    pub spdx_license: String,
    pub approx_size_bytes: u64,
}

/// Returns the canonical catalog of supported out-of-Git OSI packs.
pub fn built_in_pack_catalog() -> Vec<PackCatalogEntry> {
    let entries = [
        (ModelPackKind::CoreCvCleanRoom, 9_500_000),
        (ModelPackKind::PpOcrV5Base, 15_700_000),
        (
            ModelPackKind::PpOcrV5PerScript {
                script: "latin".to_owned(),
            },
            6_400_000,
        ),
        (
            ModelPackKind::PpOcrV5PerScript {
                script: "korean".to_owned(),
            },
            7_200_000,
        ),
    ];
    entries
        .into_iter()
        .map(|(pack, approx_size_bytes)| PackCatalogEntry {
            pack_id: pack.pack_id(),
            upstream_repo: pack.upstream_repo().to_owned(),
            spdx_license: pack.spdx_license().to_owned(),
            pack,
            approx_size_bytes,
        })
        .collect()
}

#[cfg(test)]
mod tests;
