// SPDX-License-Identifier: MPL-2.0

//! Pure-local model pack registry, identifier validation, and SHA-256 verification.
//!
//! Network fetching, `.tar.zst` archive extraction, and Ed25519/minisign signature
//! verification live in `macrodoc-engine::model_packs`, keeping `macrodoc-ml` free of
//! HTTP, async runtime, compression, and signature crates.

use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, File};
use std::io::{self, Read};
use std::path::{Path, PathBuf};

use macrodoc_imaging::{Sha256Digest, sanitize_git_relpath};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use thiserror::Error;

/// Maximum installed receipt / catalog JSON size (2 MiB).
pub const MAX_RECEIPT_JSON_BYTES: usize = 2 * 1024 * 1024;

const BANNED_MODEL_FRAGMENTS: &[&str] = &[
    "surya",
    "llama",
    "gemma",
    "qwen2.5",
    "gliner_v1",
    "gliner-v1",
    "ultralytics",
    "yolov",
    "docdiff",
    "docres",
    "doctr",
    "geotr",
];

#[derive(Debug, Error)]
pub enum ModelPackError {
    #[error("invalid model pack identifier or banned non-OSI model: {0}")]
    InvalidOrBannedPack(String),
    #[error("invalid LAN mirror descriptor: {0}")]
    InvalidMirrorDescriptor(String),
    #[error("invalid Ed25519 or minisign key/signature format: {0}")]
    InvalidSignatureFormat(String),
    #[error("SHA-256 digest mismatch (expected {expected}, actual {actual})")]
    Sha256Mismatch { expected: String, actual: String },
    #[error("Ed25519 / minisign signature verification failed")]
    SignatureVerificationFailed,
    #[error("minisign key_id mismatch")]
    MinisignKeyIdMismatch,
    #[error("unsafe tar entry rejected: {0}")]
    UnsafeTarEntry(String),
    #[error("pack payload exceeds max uncompressed limit of {0} bytes")]
    UncompressedLimitExceeded(u64),
    #[error("missing expected file '{0}' inside pack archive")]
    MissingExpectedFile(String),
    #[error("model pack not installed or runtime unavailable: {0}")]
    ModelPackNotInstalled(String),
    #[error("archive I/O or zstd/tar decode error: {0}")]
    Io(#[from] io::Error),
    #[error("manifest serialization error: {0}")]
    Json(#[from] serde_json::Error),
    #[error("LAN mirror HTTP error: {0}")]
    Http(String),
}

/// Canonical out-of-Git OSI-approved model packs.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ModelPackKind {
    CoreCvCleanRoom,
    PpOcrV5Base,
    PpOcrV5PerScript { script: String },
}

impl ModelPackKind {
    /// Validates pack parameters and rejects non-OSI / malformed script names.
    pub fn validate(&self) -> Result<(), ModelPackError> {
        if let Self::PpOcrV5PerScript { script } = self
            && (script.is_empty()
                || script.len() > 24
                || !script
                    .bytes()
                    .all(|b| matches!(b, b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_')))
        {
            return Err(ModelPackError::InvalidOrBannedPack(format!(
                "invalid PP-OCRv5 script identifier '{script}'"
            )));
        }
        validate_pack_id_clean(&self.pack_id(), self.upstream_repo())
    }

    /// Stable filesystem-safe directory identifier under `<models_root>/`.
    pub fn pack_id(&self) -> String {
        match self {
            Self::CoreCvCleanRoom => "core-cv".to_owned(),
            Self::PpOcrV5Base => "ppocrv5-base".to_owned(),
            Self::PpOcrV5PerScript { script } => format!("ppocrv5-script-{script}"),
        }
    }

    pub fn upstream_repo(&self) -> &'static str {
        match self {
            Self::CoreCvCleanRoom => "macrodoc/MacroDoc-Synth3D-CC0",
            Self::PpOcrV5Base | Self::PpOcrV5PerScript { .. } => "PaddlePaddle/PP-OCRv5",
        }
    }

    pub fn spdx_license(&self) -> &'static str {
        "Apache-2.0"
    }
}

/// Validates that a pack ID / upstream repository name contains no traversal or banned non-OSI identifiers.
pub fn validate_pack_id_clean(pack_id: &str, repo_id: &str) -> Result<(), ModelPackError> {
    if pack_id.is_empty()
        || pack_id.starts_with('.')
        || pack_id.contains('/')
        || pack_id.contains('\\')
        || pack_id.contains("..")
    {
        return Err(ModelPackError::InvalidOrBannedPack(pack_id.to_owned()));
    }
    let lower_pack = pack_id.to_ascii_lowercase();
    let lower_repo = repo_id.to_ascii_lowercase();
    for banned in BANNED_MODEL_FRAGMENTS {
        if lower_pack.contains(banned) || lower_repo.contains(banned) {
            return Err(ModelPackError::InvalidOrBannedPack(format!(
                "banned model fragment '{banned}' in {pack_id} / {repo_id}"
            )));
        }
    }
    Ok(())
}

/// Optional per-file integrity check inside a `.tar.zst` model pack.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExpectedPackFile {
    pub relpath: String,
    pub sha256: Sha256Digest,
}

/// Receipt written atomically inside `<install_root>/<pack_id>/pack.installed.json`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct InstalledPackRecord {
    pub pack: ModelPackKind,
    pub pack_id: String,
    pub upstream_repo: String,
    pub spdx_license: String,
    pub archive_sha256: Sha256Digest,
    pub files: BTreeMap<String, Sha256Digest>,
    pub total_bytes: u64,
}

/// Scans `install_root` for valid committed packs (ignoring staging/backup dirs).
pub fn list_installed_packs(
    install_root: &Path,
) -> Result<Vec<InstalledPackRecord>, ModelPackError> {
    if !install_root.exists() {
        return Ok(Vec::new());
    }
    let mut records = Vec::new();
    let mut seen_ids = BTreeSet::new();
    for entry in fs::read_dir(install_root)? {
        let entry = entry?;
        let name = entry.file_name();
        let name_str = name.to_string_lossy();
        if name_str.starts_with('.') || !entry.file_type()?.is_dir() {
            continue;
        }
        let receipt = entry.path().join("pack.installed.json");
        if receipt.exists() {
            let data = fs::read(receipt)?;
            let rec: InstalledPackRecord = serde_json::from_slice(&data)?;
            if seen_ids.insert(rec.pack_id.clone()) {
                records.push(rec);
            }
        }
    }
    records.sort_by(|a, b| a.pack_id.cmp(&b.pack_id));
    Ok(records)
}

/// Removes an installed pack cleanly by `pack_id`.
pub fn remove_installed_pack(install_root: &Path, pack_id: &str) -> Result<bool, ModelPackError> {
    validate_pack_id_clean(pack_id, "")?;
    let dir = install_root.join(pack_id);
    if !dir.exists() {
        return Ok(false);
    }
    fs::remove_dir_all(dir)?;
    Ok(true)
}

/// Canonical ONNX Runtime models supported by Macrodoc.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OnnxModelKind {
    MobileNetV4DocSeg320,
    UvDocCrease65x45,
    PpDocLayoutS,
    PpOcrV5MobileDet,
    PpOcrV5MobileRec,
}

impl OnnxModelKind {
    pub fn default_filename(self) -> &'static str {
        match self {
            Self::MobileNetV4DocSeg320 => "mobilenetv4_docseg_320.onnx",
            Self::UvDocCrease65x45 => "uvdoc_crease_65x45.onnx",
            Self::PpDocLayoutS => "pp_doclayout_s.onnx",
            Self::PpOcrV5MobileDet => "ppocrv5_mobile_det.onnx",
            Self::PpOcrV5MobileRec => "ppocrv5_mobile_rec.onnx",
        }
    }

    pub fn pack_kind(self) -> Option<ModelPackKind> {
        match self {
            Self::MobileNetV4DocSeg320 | Self::UvDocCrease65x45 => {
                Some(ModelPackKind::CoreCvCleanRoom)
            }
            Self::PpDocLayoutS | Self::PpOcrV5MobileDet | Self::PpOcrV5MobileRec => {
                Some(ModelPackKind::PpOcrV5Base)
            }
        }
    }

    pub fn upstream_repo(self) -> &'static str {
        match self {
            Self::MobileNetV4DocSeg320 => "macrodoc/MobileNetV4-DocSeg-320",
            Self::UvDocCrease65x45 => "macrodoc/UVDoc-Crease-65x45",
            Self::PpDocLayoutS => "PaddlePaddle/PP-DocLayout-S",
            Self::PpOcrV5MobileDet | Self::PpOcrV5MobileRec => "PaddlePaddle/PP-OCRv5",
        }
    }

    pub fn spdx_license(self) -> &'static str {
        "Apache-2.0"
    }
}

/// Verified installed pack directory and manifest record.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VerifiedInstalledPack {
    pub record: InstalledPackRecord,
    pub pack_dir: PathBuf,
}

/// Streams a file in 64 KiB chunks and verifies its `SHA-256` digest when `expected` is provided.
pub fn verify_file_sha256(
    path: &Path,
    expected: Option<&Sha256Digest>,
) -> Result<Sha256Digest, ModelPackError> {
    if !path.is_file() {
        return Err(ModelPackError::ModelPackNotInstalled(format!(
            "missing model artifact at {}",
            path.display()
        )));
    }
    let mut file = File::open(path)?;
    let mut hasher = Sha256::new();
    let mut buf = vec![0u8; 64 * 1024];
    loop {
        let n = file.read(&mut buf)?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    let actual = Sha256Digest(hasher.finalize().into());
    if let Some(exp) = expected
        && !actual.ct_eq(exp)
    {
        return Err(ModelPackError::Sha256Mismatch {
            expected: exp.to_hex(),
            actual: actual.to_hex(),
        });
    }
    Ok(actual)
}

/// Verifies an installed pack under `install_root/<pack_id>` by validating its manifest
/// and re-hashing every recorded file on disk before runtime loading.
pub fn verify_installed_pack(
    install_root: &Path,
    pack: &ModelPackKind,
) -> Result<VerifiedInstalledPack, ModelPackError> {
    pack.validate()?;
    let pack_id = pack.pack_id();
    let pack_dir = install_root.join(&pack_id);
    let receipt_path = pack_dir.join("pack.installed.json");
    if !receipt_path.is_file() {
        return Err(ModelPackError::ModelPackNotInstalled(format!(
            "pack '{pack_id}' is not installed under {}",
            install_root.display()
        )));
    }

    let receipt_file = File::open(&receipt_path)?;
    let mut data = Vec::new();
    receipt_file
        .take((MAX_RECEIPT_JSON_BYTES + 1) as u64)
        .read_to_end(&mut data)?;
    if data.len() > MAX_RECEIPT_JSON_BYTES {
        return Err(ModelPackError::InvalidMirrorDescriptor(format!(
            "installed receipt '{}' exceeds {MAX_RECEIPT_JSON_BYTES} bytes",
            receipt_path.display()
        )));
    }
    let record: InstalledPackRecord = serde_json::from_slice(&data)?;
    record.pack.validate()?;
    if record.pack_id != pack_id || record.pack != *pack {
        return Err(ModelPackError::InvalidOrBannedPack(format!(
            "receipt pack_id mismatch: expected '{pack_id}', got '{}'",
            record.pack_id
        )));
    }

    for (relpath, expected_sha) in &record.files {
        let clean_rel = sanitize_git_relpath(relpath).map_err(|e| {
            ModelPackError::UnsafeTarEntry(format!("invalid installed relpath '{relpath}': {e}"))
        })?;
        let file_path = pack_dir.join(&clean_rel);
        if !file_path.is_file() {
            return Err(ModelPackError::MissingExpectedFile(clean_rel));
        }
        verify_file_sha256(&file_path, Some(expected_sha))?;
    }

    Ok(VerifiedInstalledPack { record, pack_dir })
}

/// Resolves and SHA-256-verifies a model file (`*.onnx` or dictionary) inside
/// `install_root` (for opt-in packs) or `<install_root>/core-cv` (for bundled clean-room CV models).
pub fn resolve_verified_model_file(
    install_root: &Path,
    pack: Option<&ModelPackKind>,
    relpath: &str,
    expected_sha256: Option<&Sha256Digest>,
) -> Result<PathBuf, ModelPackError> {
    let clean_rel = sanitize_git_relpath(relpath)
        .map_err(|e| ModelPackError::UnsafeTarEntry(format!("unsafe model relpath: {e}")))?;

    if let Some(pack_kind) = pack {
        match verify_installed_pack(install_root, pack_kind) {
            Ok(verified) => {
                let recorded_sha = verified
                    .record
                    .files
                    .get(&clean_rel)
                    .ok_or_else(|| ModelPackError::MissingExpectedFile(clean_rel.clone()))?;
                if let Some(exp) = expected_sha256
                    && !recorded_sha.ct_eq(exp)
                {
                    return Err(ModelPackError::Sha256Mismatch {
                        expected: exp.to_hex(),
                        actual: recorded_sha.to_hex(),
                    });
                }
                return Ok(verified.pack_dir.join(clean_rel));
            }
            // Allow pre-bundled/hydrated `core-cv` and `ppocrv5-base` asset directories
            // verified by `<pack_id>-models.sha256` or `SHA256SUMS` without `pack.installed.json`.
            Err(ModelPackError::ModelPackNotInstalled(_))
                if matches!(
                    pack_kind,
                    ModelPackKind::CoreCvCleanRoom | ModelPackKind::PpOcrV5Base
                ) => {}
            Err(e) => return Err(e),
        }
    }

    let bundle_id = pack
        .filter(|p| {
            matches!(
                p,
                ModelPackKind::CoreCvCleanRoom | ModelPackKind::PpOcrV5Base
            )
        })
        .map(|p| p.pack_id())
        .unwrap_or_else(|| "core-cv".to_owned());
    let bundle_dir = install_root.join(&bundle_id);
    let candidate = bundle_dir.join(&clean_rel);
    if !candidate.is_file() {
        return Err(ModelPackError::ModelPackNotInstalled(format!(
            "bundled model '{}' not installed at {}",
            clean_rel,
            candidate.display()
        )));
    }
    if let Some(exp) = expected_sha256 {
        verify_file_sha256(&candidate, Some(exp))?;
        return Ok(candidate);
    }
    let primary_sums = bundle_dir.join(format!("{bundle_id}-models.sha256"));
    let fallback_sums = bundle_dir.join("SHA256SUMS");
    let sums_path = if primary_sums.is_file() {
        Some(primary_sums)
    } else if fallback_sums.is_file() {
        Some(fallback_sums)
    } else {
        None
    };
    if let Some(sums_path) = sums_path {
        let sums = fs::read_to_string(&sums_path)?;
        for line in sums.lines() {
            let trimmed = line.trim();
            if trimmed.is_empty() || trimmed.starts_with('#') {
                continue;
            }
            let mut parts = trimmed.split_whitespace();
            if let (Some(hex_str), Some(name)) = (parts.next(), parts.next())
                && name.trim_start_matches("./") == clean_rel
            {
                let exp = Sha256Digest::from_hex(hex_str).map_err(|e| {
                    ModelPackError::InvalidSignatureFormat(format!("invalid sha256 manifest: {e}"))
                })?;
                verify_file_sha256(&candidate, Some(&exp))?;
                return Ok(candidate);
            }
        }
    }
    Err(ModelPackError::ModelPackNotInstalled(format!(
        "missing SHA-256 verification digest for model '{}'",
        clean_rel
    )))
}
