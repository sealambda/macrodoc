// SPDX-License-Identifier: MPL-2.0

//! Model-pack control-plane implementations: `MODELS_ROOT` configuration, LAN mirror
//! pairing/install, offline archive install, SHA-256 verification, and pack removal.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{OnceLock, RwLock};

#[cfg(test)]
use std::sync::Mutex;

use macrodoc_engine::{
    InstalledPackRecord, ModelPackError, ModelPackKind, PackInstallDescriptor, PackVerifyingKey,
    built_in_pack_catalog, fetch_lan_pack_catalog_blocking, install_pack_from_lan_blocking,
    install_pack_from_tar_zst_file, list_installed_packs, parse_pairing_uri, remove_installed_pack,
    resolve_verified_model_file, validate_pack_id_clean, verify_installed_pack,
};

use crate::{
    FfiControlError, FfiLanPackCatalogEntry, FfiModelPackKind, FfiModelPackStatus,
    FfiPackInstallResult, FfiPackPairingInfo, normalize_root_path,
};

static MODELS_ROOT: OnceLock<RwLock<Option<PathBuf>>> = OnceLock::new();
static MODELS_EPOCH: AtomicU64 = AtomicU64::new(0);
#[cfg(test)]
pub(crate) static MODELS_ROOT_TEST_MUTEX: Mutex<()> = Mutex::new(());

pub(crate) fn models_root_lock() -> &'static RwLock<Option<PathBuf>> {
    MODELS_ROOT.get_or_init(|| RwLock::new(None))
}

pub(crate) fn current_models_root() -> Option<PathBuf> {
    models_root_lock().read().ok().and_then(|g| g.clone())
}

#[cfg(not(target_os = "ios"))]
pub(crate) fn current_models_epoch() -> u64 {
    MODELS_EPOCH.load(Ordering::Acquire)
}

pub(crate) fn bump_models_epoch() {
    MODELS_EPOCH.fetch_add(1, Ordering::Release);
}

fn map_model_pack_kind(kind: &ModelPackKind) -> FfiModelPackKind {
    match kind {
        ModelPackKind::CoreCvCleanRoom => FfiModelPackKind::CoreCv,
        ModelPackKind::PpOcrV5Base | ModelPackKind::PpOcrV5PerScript { .. } => {
            FfiModelPackKind::OcrBase
        }
    }
}

fn map_model_pack_error(err: ModelPackError) -> FfiControlError {
    match err {
        ModelPackError::InvalidOrBannedPack(msg) => FfiControlError::InvalidIdentifier(msg),
        ModelPackError::InvalidMirrorDescriptor(msg)
        | ModelPackError::InvalidSignatureFormat(msg)
        | ModelPackError::UnsafeTarEntry(msg) => FfiControlError::InvalidConfig(msg),
        ModelPackError::Sha256Mismatch { .. }
        | ModelPackError::SignatureVerificationFailed
        | ModelPackError::MinisignKeyIdMismatch
        | ModelPackError::UncompressedLimitExceeded(_)
        | ModelPackError::MissingExpectedFile(_) => FfiControlError::InvalidConfig(err.to_string()),
        ModelPackError::ModelPackNotInstalled(msg) => FfiControlError::Unavailable(msg),
        ModelPackError::Io(e) => FfiControlError::Unavailable(format!("pack I/O error: {e}")),
        ModelPackError::Json(e) => {
            FfiControlError::InvalidConfig(format!("invalid pack JSON: {e}"))
        }
        ModelPackError::Http(msg) => {
            FfiControlError::Unavailable(format!("LAN mirror error: {msg}"))
        }
    }
}

fn is_pack_installed_at(
    root: &Path,
    pack: &ModelPackKind,
    installed_ids: &HashSet<String>,
) -> bool {
    if installed_ids.contains(&pack.pack_id()) {
        return true;
    }
    if *pack == ModelPackKind::CoreCvCleanRoom {
        return resolve_verified_model_file(root, Some(pack), "mobilenetv4_docseg_320.onnx", None)
            .is_ok()
            && resolve_verified_model_file(root, Some(pack), "uvdoc_crease_65x45.onnx", None)
                .is_ok();
    }
    if *pack == ModelPackKind::PpOcrV5Base {
        return [
            "ppocrv5_mobile_det.onnx",
            "ppocrv5_mobile_rec.onnx",
            "ppocrv5_keys.txt",
            "pp_doclayout_s.onnx",
        ]
        .iter()
        .all(|fname| resolve_verified_model_file(root, Some(pack), fname, None).is_ok());
    }
    false
}

fn model_pack_kind_from_id(pack_id: &str) -> Result<ModelPackKind, FfiControlError> {
    validate_pack_id_clean(pack_id, "").map_err(map_model_pack_error)?;
    if let Some(entry) = built_in_pack_catalog()
        .into_iter()
        .find(|e| e.pack_id == pack_id)
    {
        return Ok(entry.pack);
    }
    if let Some(script) = pack_id.strip_prefix("ppocrv5-script-") {
        let kind = ModelPackKind::PpOcrV5PerScript {
            script: script.to_owned(),
        };
        kind.validate().map_err(map_model_pack_error)?;
        return Ok(kind);
    }
    Err(FfiControlError::InvalidIdentifier(format!(
        "unknown model pack_id '{pack_id}'"
    )))
}

pub(crate) fn list_model_packs(
    models_root: String,
) -> Result<Vec<FfiModelPackStatus>, FfiControlError> {
    let root = normalize_root_path(&models_root)?;
    let installed_records = list_installed_packs(&root)
        .map_err(|e| FfiControlError::Unavailable(format!("failed to scan model packs: {e}")))?;
    let installed_by_id: HashMap<String, InstalledPackRecord> = installed_records
        .into_iter()
        .map(|rec| (rec.pack_id.clone(), rec))
        .collect();

    let mut statuses = Vec::new();
    let mut seen_ids = HashSet::new();
    for entry in built_in_pack_catalog() {
        seen_ids.insert(entry.pack_id.clone());
        let installed = installed_by_id.get(&entry.pack_id);
        let (is_installed, total_bytes) = if let Some(rec) = installed {
            (true, rec.total_bytes)
        } else if entry.pack == ModelPackKind::CoreCvCleanRoom
            && is_pack_installed_at(&root, &entry.pack, &HashSet::new())
        {
            let bytes = ["mobilenetv4_docseg_320.onnx", "uvdoc_crease_65x45.onnx"]
                .iter()
                .filter_map(|f| std::fs::metadata(root.join("core-cv").join(f)).ok())
                .map(|m| m.len())
                .sum();
            (true, bytes)
        } else if entry.pack == ModelPackKind::PpOcrV5Base
            && is_pack_installed_at(&root, &entry.pack, &HashSet::new())
        {
            let bytes = [
                "ppocrv5_mobile_det.onnx",
                "ppocrv5_mobile_rec.onnx",
                "ppocrv5_keys.txt",
                "pp_doclayout_s.onnx",
            ]
            .iter()
            .filter_map(|f| std::fs::metadata(root.join("ppocrv5-base").join(f)).ok())
            .map(|m| m.len())
            .sum();
            (true, bytes)
        } else {
            (false, 0)
        };
        statuses.push(FfiModelPackStatus {
            kind: map_model_pack_kind(&entry.pack),
            pack_id: entry.pack_id,
            installed: is_installed,
            total_bytes,
        });
    }

    let mut extra: Vec<&InstalledPackRecord> = installed_by_id
        .values()
        .filter(|r| !seen_ids.contains(&r.pack_id))
        .collect();
    extra.sort_by(|a, b| a.pack_id.cmp(&b.pack_id));
    for rec in extra {
        statuses.push(FfiModelPackStatus {
            kind: map_model_pack_kind(&rec.pack),
            pack_id: rec.pack_id.clone(),
            installed: true,
            total_bytes: rec.total_bytes,
        });
    }

    Ok(statuses)
}

pub(crate) fn set_models_root(models_root: String) -> Result<(), FfiControlError> {
    let root = normalize_root_path(&models_root)?;
    let mut guard = models_root_lock()
        .write()
        .map_err(|_| FfiControlError::Unavailable("models_root lock poisoned".to_owned()))?;
    *guard = Some(root);
    drop(guard);
    bump_models_epoch();
    Ok(())
}

pub(crate) fn parse_pack_pairing_uri(uri: String) -> Result<FfiPackPairingInfo, FfiControlError> {
    let info = parse_pairing_uri(&uri).map_err(map_model_pack_error)?;
    Ok(FfiPackPairingInfo {
        catalog_url: info.catalog_url,
        pubkey_minisign: info.pubkey_minisign,
        host: info.host,
        port: info.port,
    })
}

pub(crate) fn fetch_lan_pack_catalog(
    catalog_url: String,
    pubkey_minisign: String,
) -> Result<Vec<FfiLanPackCatalogEntry>, FfiControlError> {
    let vk =
        PackVerifyingKey::from_minisign_pubkey(&pubkey_minisign).map_err(map_model_pack_error)?;
    let doc = fetch_lan_pack_catalog_blocking(catalog_url, vk).map_err(map_model_pack_error)?;

    let installed_root = current_models_root();
    let installed_ids: HashSet<String> = installed_root
        .as_deref()
        .and_then(|r| list_installed_packs(r).ok())
        .map(|recs| recs.into_iter().map(|r| r.pack_id).collect())
        .unwrap_or_default();

    let mut out = Vec::with_capacity(doc.packs.len());
    for entry in doc.packs {
        let archive_url = entry.resolved_archive_url().map_err(map_model_pack_error)?;
        let manifest_url = entry
            .resolved_manifest_url()
            .map_err(map_model_pack_error)?;
        let installed = installed_root
            .as_deref()
            .is_some_and(|r| is_pack_installed_at(r, &entry.pack, &installed_ids));
        out.push(FfiLanPackCatalogEntry {
            pack_id: entry.pack.pack_id(),
            kind: map_model_pack_kind(&entry.pack),
            spdx_license: entry.pack.spdx_license().to_owned(),
            archive_url,
            manifest_url,
            archive_sha256: entry.expected_sha256.to_hex(),
            archive_bytes: entry.archive_bytes,
            installed,
        });
    }
    Ok(out)
}

pub(crate) fn install_pack_from_lan(
    models_root: String,
    catalog_url: String,
    pack_id: String,
    pubkey_minisign: String,
) -> Result<FfiPackInstallResult, FfiControlError> {
    let root = normalize_root_path(&models_root)?;
    validate_pack_id_clean(&pack_id, "").map_err(map_model_pack_error)?;
    let vk =
        PackVerifyingKey::from_minisign_pubkey(&pubkey_minisign).map_err(map_model_pack_error)?;

    let rec = install_pack_from_lan_blocking(root, catalog_url, pack_id, vk)
        .map_err(map_model_pack_error)?;
    bump_models_epoch();

    Ok(FfiPackInstallResult {
        pack_id: rec.pack_id,
        kind: map_model_pack_kind(&rec.pack),
        file_count: rec.files.len() as u32,
        total_bytes: rec.total_bytes,
        archive_sha256: rec.archive_sha256.to_hex(),
    })
}

pub(crate) fn install_pack_from_file(
    models_root: String,
    archive_path: String,
    manifest_path: String,
    pubkey_minisign: String,
) -> Result<FfiPackInstallResult, FfiControlError> {
    let root = normalize_root_path(&models_root)?;
    let arch_trimmed = archive_path.trim();
    let man_trimmed = manifest_path.trim();
    if arch_trimmed.is_empty() || man_trimmed.is_empty() {
        return Err(FfiControlError::InvalidConfig(
            "archive_path and manifest_path must be non-empty".to_owned(),
        ));
    }
    let vk =
        PackVerifyingKey::from_minisign_pubkey(&pubkey_minisign).map_err(map_model_pack_error)?;
    const MAX_MANIFEST_BYTES: usize = 2 * 1024 * 1024;
    let manifest_file = std::fs::File::open(man_trimmed)
        .map_err(|e| FfiControlError::Unavailable(format!("open manifest '{man_trimmed}': {e}")))?;
    let mut manifest_bytes = Vec::new();
    std::io::Read::read_to_end(
        &mut std::io::Read::take(manifest_file, (MAX_MANIFEST_BYTES + 1) as u64),
        &mut manifest_bytes,
    )
    .map_err(|e| FfiControlError::Unavailable(format!("read manifest '{man_trimmed}': {e}")))?;
    if manifest_bytes.len() > MAX_MANIFEST_BYTES {
        return Err(FfiControlError::InvalidConfig(format!(
            "manifest '{man_trimmed}' exceeds {MAX_MANIFEST_BYTES} bytes"
        )));
    }
    let desc: PackInstallDescriptor = serde_json::from_slice(&manifest_bytes).map_err(|e| {
        FfiControlError::InvalidConfig(format!("invalid manifest JSON '{man_trimmed}': {e}"))
    })?;
    let rec = install_pack_from_tar_zst_file(&root, &desc, &vk, Path::new(arch_trimmed))
        .map_err(map_model_pack_error)?;
    bump_models_epoch();

    Ok(FfiPackInstallResult {
        pack_id: rec.pack_id,
        kind: map_model_pack_kind(&rec.pack),
        file_count: rec.files.len() as u32,
        total_bytes: rec.total_bytes,
        archive_sha256: rec.archive_sha256.to_hex(),
    })
}

pub(crate) fn verify_model_pack(
    models_root: String,
    pack_id: String,
) -> Result<FfiModelPackStatus, FfiControlError> {
    let root = normalize_root_path(&models_root)?;
    let kind = model_pack_kind_from_id(&pack_id)?;
    match verify_installed_pack(&root, &kind) {
        Ok(verified) => Ok(FfiModelPackStatus {
            kind: map_model_pack_kind(&verified.record.pack),
            pack_id: verified.record.pack_id,
            installed: true,
            total_bytes: verified.record.total_bytes,
        }),
        Err(ModelPackError::ModelPackNotInstalled(_)) if kind == ModelPackKind::CoreCvCleanRoom => {
            let mut total_bytes: u64 = 0;
            for fname in ["mobilenetv4_docseg_320.onnx", "uvdoc_crease_65x45.onnx"] {
                let p = resolve_verified_model_file(&root, Some(&kind), fname, None)
                    .map_err(map_model_pack_error)?;
                let len = std::fs::metadata(&p)
                    .map_err(|e| {
                        FfiControlError::Unavailable(format!("stat '{}': {e}", p.display()))
                    })?
                    .len();
                total_bytes = total_bytes.saturating_add(len);
            }
            Ok(FfiModelPackStatus {
                kind: FfiModelPackKind::CoreCv,
                pack_id: kind.pack_id(),
                installed: true,
                total_bytes,
            })
        }
        Err(err) => Err(map_model_pack_error(err)),
    }
}

pub(crate) fn remove_model_pack(
    models_root: String,
    pack_id: String,
) -> Result<bool, FfiControlError> {
    let root = normalize_root_path(&models_root)?;
    let removed = remove_installed_pack(&root, &pack_id).map_err(|e| match e {
        ModelPackError::InvalidOrBannedPack(msg) => FfiControlError::InvalidIdentifier(msg),
        other => FfiControlError::Unavailable(format!("failed to remove model pack: {other}")),
    })?;
    if removed {
        bump_models_epoch();
    }
    Ok(removed)
}
