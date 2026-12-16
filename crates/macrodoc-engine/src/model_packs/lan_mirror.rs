// SPDX-License-Identifier: MPL-2.0

//! LAN HTTP(S) pack mirror descriptors, `macrodoc-packs://` pairing URI validation,
//! signed catalog fetching, and streaming `.tar.zst` download/install orchestration.

use std::fs::{self, File};
use std::io::{BufWriter, Write};
use std::net::IpAddr;
use std::path::{Path, PathBuf};

use futures_util::StreamExt;
use macrodoc_imaging::{Sha256Digest, sanitize_git_relpath};
use macrodoc_ml::model_registry::{
    ExpectedPackFile, InstalledPackRecord, ModelPackError, ModelPackKind, validate_pack_id_clean,
};
use serde::{Deserialize, Serialize};

use super::installer::{PackInstallDescriptor, install_pack_from_tar_zst_file};
use super::signature::{PackSignature, PackVerifyingKey, verify_pack_signature_for_digest};
use super::{
    MAX_ARCHIVE_FILE_BYTES, MAX_CATALOG_JSON_BYTES, default_max_uncompressed, next_staging_seq,
};

/// Custom LAN HTTP(S) mirror descriptor for air-gapped or local-network mirrors.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LanMirrorDescriptor {
    pub mirror_base_url: String,
    pub archive_relpath: String,
    #[serde(default)]
    pub manifest_relpath: Option<String>,
    pub pack: ModelPackKind,
    pub expected_sha256: Sha256Digest,
    #[serde(default)]
    pub archive_bytes: u64,
    pub signature: PackSignature,
    #[serde(default)]
    pub expected_files: Vec<ExpectedPackFile>,
    #[serde(default = "default_max_uncompressed")]
    pub max_uncompressed_bytes: u64,
}

impl LanMirrorDescriptor {
    fn validated_base_url(&self) -> Result<String, ModelPackError> {
        self.pack.validate()?;
        let base = self.mirror_base_url.trim();
        let after_scheme = base
            .strip_prefix("https://")
            .or_else(|| base.strip_prefix("http://"))
            .ok_or_else(|| {
                ModelPackError::InvalidMirrorDescriptor(
                    "mirror_base_url must begin with http:// or https://".into(),
                )
            })?;
        if after_scheme.is_empty()
            || after_scheme.starts_with('/')
            || base.contains('?')
            || base.contains('#')
            || base.chars().any(|c| c.is_control() || c.is_whitespace())
        {
            return Err(ModelPackError::InvalidMirrorDescriptor(
                "mirror_base_url contains invalid host, query, fragment, or whitespace".into(),
            ));
        }
        Ok(base.trim_end_matches('/').to_owned())
    }

    /// Validates the LAN mirror URL and relative archive path and builds the full fetch URL.
    pub fn resolved_archive_url(&self) -> Result<String, ModelPackError> {
        let base = self.validated_base_url()?;
        let clean_rel = sanitize_git_relpath(&self.archive_relpath).map_err(|e| {
            ModelPackError::InvalidMirrorDescriptor(format!("unsafe archive_relpath: {e}"))
        })?;
        if !clean_rel.ends_with(".tar.zst") {
            return Err(ModelPackError::InvalidMirrorDescriptor(
                "archive_relpath must end with .tar.zst".into(),
            ));
        }
        Ok(format!("{base}/{clean_rel}"))
    }

    /// Builds the full manifest URL (from `manifest_relpath` or `.tar.zst` -> `.manifest.json`).
    pub fn resolved_manifest_url(&self) -> Result<String, ModelPackError> {
        let base = self.validated_base_url()?;
        if let Some(rel) = &self.manifest_relpath {
            let clean_rel = sanitize_git_relpath(rel).map_err(|e| {
                ModelPackError::InvalidMirrorDescriptor(format!("unsafe manifest_relpath: {e}"))
            })?;
            return Ok(format!("{base}/{clean_rel}"));
        }
        let archive_url = self.resolved_archive_url()?;
        Ok(archive_url.strip_suffix(".tar.zst").map_or_else(
            || format!("{archive_url}.manifest.json"),
            |p| format!("{p}.manifest.json"),
        ))
    }

    pub fn to_install_descriptor(&self) -> PackInstallDescriptor {
        PackInstallDescriptor {
            pack: self.pack.clone(),
            expected_sha256: self.expected_sha256,
            signature: self.signature.clone(),
            expected_files: self.expected_files.clone(),
            max_uncompressed_bytes: self.max_uncompressed_bytes,
        }
    }
}

/// Signed LAN pack catalog document served as `catalog.json`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PackCatalogDocument {
    pub schema_version: u32,
    pub pubkey_minisign: String,
    pub generated_at_epoch: u64,
    pub packs: Vec<LanMirrorDescriptor>,
}

/// Parsed `macrodoc-packs://` QR pairing URI payload.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PackPairingInfo {
    pub catalog_url: String,
    pub pubkey_minisign: String,
    pub host: String,
    pub port: u16,
}

fn is_loopback_host(host: &str) -> bool {
    if host.eq_ignore_ascii_case("localhost") {
        return true;
    }
    let stripped = host.trim_start_matches('[').trim_end_matches(']');
    match stripped.parse::<IpAddr>() {
        Ok(IpAddr::V4(v4)) => v4.is_loopback(),
        Ok(IpAddr::V6(v6)) => v6.is_loopback(),
        Err(_) => false,
    }
}

fn validate_lan_http_url(raw_url: &str) -> Result<(reqwest::Url, String, u16), ModelPackError> {
    let trimmed = raw_url.trim();
    if trimmed.is_empty()
        || trimmed.contains('#')
        || trimmed.chars().any(|c| c.is_control() || c.is_whitespace())
    {
        return Err(ModelPackError::InvalidMirrorDescriptor(
            "LAN URL must be non-empty without whitespace, control chars, or fragments".into(),
        ));
    }
    let parsed = reqwest::Url::parse(trimmed)
        .map_err(|e| ModelPackError::InvalidMirrorDescriptor(format!("invalid LAN URL: {e}")))?;
    if !matches!(parsed.scheme(), "http" | "https") {
        return Err(ModelPackError::InvalidMirrorDescriptor(
            "LAN URL scheme must be http:// or https://".into(),
        ));
    }
    if !parsed.username().is_empty() || parsed.password().is_some() {
        return Err(ModelPackError::InvalidMirrorDescriptor(
            "LAN URL must not contain credentials".into(),
        ));
    }
    let host_raw = parsed
        .host_str()
        .ok_or_else(|| ModelPackError::InvalidMirrorDescriptor("LAN URL missing host".into()))?;
    let host_unbracketed = host_raw.trim_start_matches('[').trim_end_matches(']');
    let allowed_host = match host_unbracketed.parse::<IpAddr>() {
        Ok(IpAddr::V4(v4)) => v4.is_loopback() || v4.is_private(),
        Ok(IpAddr::V6(v6)) => v6.is_loopback(),
        Err(_) => host_unbracketed.eq_ignore_ascii_case("localhost"),
    };
    if !allowed_host {
        return Err(ModelPackError::InvalidMirrorDescriptor(format!(
            "host '{host_raw}' is not an RFC1918 private IPv4 or loopback address"
        )));
    }
    let port = parsed
        .port_or_known_default()
        .filter(|&p| p != 0)
        .ok_or_else(|| {
            ModelPackError::InvalidMirrorDescriptor("LAN URL missing valid port".into())
        })?;
    let host_owned = host_unbracketed.to_owned();
    Ok((parsed, host_owned, port))
}

/// Parses and validates `macrodoc-packs://http(s)://<rfc1918-or-loopback>:<port>/catalog.json?pubkey=<urlenc>`.
/// Rejects public plaintext HTTP, non-RFC1918/non-loopback hosts, and malformed minisign public keys.
pub fn parse_pairing_uri(uri: &str) -> Result<PackPairingInfo, ModelPackError> {
    let trimmed = uri.trim();
    let inner = trimmed.strip_prefix("macrodoc-packs://").ok_or_else(|| {
        ModelPackError::InvalidMirrorDescriptor(
            "pairing URI must begin with macrodoc-packs://".into(),
        )
    })?;
    let (mut url, host, port) = validate_lan_http_url(inner)?;

    let mut pubkey_minisign: Option<String> = None;
    let mut extra_pairs: Vec<(String, String)> = Vec::new();
    for (k, v) in url.query_pairs() {
        if k == "pubkey" {
            pubkey_minisign = Some(v.into_owned());
        } else {
            extra_pairs.push((k.into_owned(), v.into_owned()));
        }
    }

    let pubkey_str = pubkey_minisign
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty())
        .ok_or_else(|| {
            ModelPackError::InvalidSignatureFormat("pairing URI missing pubkey parameter".into())
        })?;
    let _ = PackVerifyingKey::from_minisign_pubkey(&pubkey_str)?;

    if extra_pairs.is_empty() {
        url.set_query(None);
    } else {
        url.query_pairs_mut().clear().extend_pairs(extra_pairs);
    }

    Ok(PackPairingInfo {
        catalog_url: url.to_string(),
        pubkey_minisign: pubkey_str,
        host,
        port,
    })
}

fn lan_http_client() -> Result<reqwest::Client, ModelPackError> {
    crate::transport_tls::build_lan_http_client()
        .map_err(|e| ModelPackError::Http(format!("http client init: {e}")))
}

fn catalog_base_prefix(catalog_url: &reqwest::Url) -> String {
    let mut base = catalog_url.clone();
    base.set_query(None);
    base.set_fragment(None);
    let path = base.path().to_owned();
    let dir_path = match path.rfind('/') {
        Some(idx) if idx > 0 => path[..idx].to_owned(),
        _ => String::new(),
    };
    base.set_path(&dir_path);
    base.to_string().trim_end_matches('/').to_owned()
}

/// Fetches `catalog.json` from an RFC1918/loopback LAN mirror via in-process `reqwest` (`rustls`),
/// validates the pinned `verifying_key`, and normalizes loopback base URLs when accessed over LAN.
pub async fn fetch_lan_pack_catalog(
    catalog_url: &str,
    verifying_key: &PackVerifyingKey,
) -> Result<PackCatalogDocument, ModelPackError> {
    let (parsed_catalog_url, catalog_host, _) = validate_lan_http_url(catalog_url)?;
    let client = lan_http_client()?;
    let resp = client
        .get(parsed_catalog_url.clone())
        .send()
        .await
        .map_err(|e| ModelPackError::Http(format!("catalog fetch failed: {e}")))?;
    if !resp.status().is_success() {
        return Err(ModelPackError::Http(format!(
            "catalog HTTP status {}",
            resp.status()
        )));
    }
    if let Some(len) = resp.content_length()
        && len > MAX_CATALOG_JSON_BYTES as u64
    {
        return Err(ModelPackError::Http(format!(
            "catalog response exceeds {MAX_CATALOG_JSON_BYTES} bytes"
        )));
    }

    let mut body = Vec::new();
    let mut stream = resp.bytes_stream();
    while let Some(chunk_res) = stream.next().await {
        let chunk =
            chunk_res.map_err(|e| ModelPackError::Http(format!("catalog stream error: {e}")))?;
        if body.len().saturating_add(chunk.len()) > MAX_CATALOG_JSON_BYTES {
            return Err(ModelPackError::Http(format!(
                "catalog response exceeds {MAX_CATALOG_JSON_BYTES} bytes"
            )));
        }
        body.extend_from_slice(&chunk);
    }

    let mut doc: PackCatalogDocument = serde_json::from_slice(&body)?;
    if doc.schema_version == 0 {
        return Err(ModelPackError::InvalidMirrorDescriptor(
            "catalog schema_version must be >= 1".into(),
        ));
    }
    let doc_vk = PackVerifyingKey::from_minisign_pubkey(&doc.pubkey_minisign)?;
    if doc_vk.as_bytes() != verifying_key.as_bytes() {
        return Err(ModelPackError::SignatureVerificationFailed);
    }

    let fallback_base = catalog_base_prefix(&parsed_catalog_url);
    let catalog_is_loopback = is_loopback_host(&catalog_host);
    for entry in &mut doc.packs {
        let trimmed_base = entry.mirror_base_url.trim();
        let should_rewrite = trimmed_base.is_empty()
            || trimmed_base == "."
            || (!catalog_is_loopback
                && reqwest::Url::parse(trimmed_base)
                    .ok()
                    .and_then(|u| u.host_str().map(is_loopback_host))
                    .unwrap_or(false));
        if should_rewrite {
            entry.mirror_base_url = fallback_base.clone();
        }
        let archive_url = entry.resolved_archive_url()?;
        let _ = validate_lan_http_url(&archive_url)?;
        let manifest_url = entry.resolved_manifest_url()?;
        let _ = validate_lan_http_url(&manifest_url)?;
        if matches!(entry.signature, PackSignature::MinisignSha256 { .. }) {
            verify_pack_signature_for_digest(
                verifying_key,
                &entry.signature,
                &entry.expected_sha256,
                &entry.pack.pack_id(),
            )?;
        }
    }
    Ok(doc)
}

struct StagingFileGuard {
    file_path: PathBuf,
    tmp_dir: PathBuf,
}

impl Drop for StagingFileGuard {
    fn drop(&mut self) {
        fs::remove_file(&self.file_path).ok();
        // Remove `.tmp` directory when empty (ignoring errors if another download is active).
        fs::remove_dir(&self.tmp_dir).ok();
    }
}

/// Streams a `.tar.zst` pack from a validated LAN mirror directly to `<install_root>/.tmp/<staging>.tar.zst`
/// in chunks (`O(1)` RAM, zero `nsurlsessiond`), verifies `SHA-256` + signature, and installs atomically.
pub async fn fetch_and_install_pack_from_lan_mirror(
    install_root: &Path,
    mirror: &LanMirrorDescriptor,
    verifying_key: &PackVerifyingKey,
) -> Result<InstalledPackRecord, ModelPackError> {
    mirror.pack.validate()?;
    let archive_url = mirror.resolved_archive_url()?;
    let (parsed_url, _, _) = validate_lan_http_url(&archive_url)?;

    fs::create_dir_all(install_root)?;
    let tmp_dir = install_root.join(".tmp");
    fs::create_dir_all(&tmp_dir)?;
    let seq = next_staging_seq();
    let staging_path = tmp_dir.join(format!(
        "{}-{}-{seq}.tar.zst",
        mirror.pack.pack_id(),
        std::process::id()
    ));
    let _staging_guard = StagingFileGuard {
        file_path: staging_path.clone(),
        tmp_dir,
    };

    let client = lan_http_client()?;
    let resp = client
        .get(parsed_url)
        .send()
        .await
        .map_err(|e| ModelPackError::Http(format!("pack download failed: {e}")))?;
    if !resp.status().is_success() {
        return Err(ModelPackError::Http(format!(
            "pack download HTTP status {}",
            resp.status()
        )));
    }
    if let Some(len) = resp.content_length()
        && len > MAX_ARCHIVE_FILE_BYTES
    {
        return Err(ModelPackError::UncompressedLimitExceeded(
            MAX_ARCHIVE_FILE_BYTES,
        ));
    }

    {
        let file = File::create(&staging_path)?;
        let mut writer = BufWriter::with_capacity(64 * 1024, file);
        let mut downloaded: u64 = 0;
        let mut stream = resp.bytes_stream();
        while let Some(chunk_res) = stream.next().await {
            let chunk = chunk_res
                .map_err(|e| ModelPackError::Http(format!("pack download stream error: {e}")))?;
            downloaded = downloaded.saturating_add(chunk.len() as u64);
            if downloaded > MAX_ARCHIVE_FILE_BYTES {
                return Err(ModelPackError::UncompressedLimitExceeded(
                    MAX_ARCHIVE_FILE_BYTES,
                ));
            }
            writer.write_all(&chunk)?;
        }
        writer.flush()?;
        writer.get_ref().sync_all()?;
    }

    install_pack_from_tar_zst_file(
        install_root,
        &mirror.to_install_descriptor(),
        verifying_key,
        &staging_path,
    )
}

fn run_pack_blocking<F, T>(fut: F) -> Result<T, ModelPackError>
where
    F: Future<Output = Result<T, ModelPackError>> + Send + 'static,
    T: Send + 'static,
{
    std::thread::spawn(move || {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .map_err(|e| ModelPackError::Http(format!("tokio runtime: {e}")))?;
        rt.block_on(fut)
    })
    .join()
    .map_err(|_| ModelPackError::Http("pack worker thread panicked".to_owned()))?
}

/// Blocking wrapper around `fetch_lan_pack_catalog` for synchronous FFI/CLI callers.
pub fn fetch_lan_pack_catalog_blocking(
    catalog_url: String,
    verifying_key: PackVerifyingKey,
) -> Result<PackCatalogDocument, ModelPackError> {
    run_pack_blocking(async move { fetch_lan_pack_catalog(&catalog_url, &verifying_key).await })
}

/// Blocking wrapper that fetches a signed LAN catalog, locates `pack_id`, and installs it atomically.
pub fn install_pack_from_lan_blocking(
    install_root: PathBuf,
    catalog_url: String,
    pack_id: String,
    verifying_key: PackVerifyingKey,
) -> Result<InstalledPackRecord, ModelPackError> {
    validate_pack_id_clean(&pack_id, "")?;
    run_pack_blocking(async move {
        let doc = fetch_lan_pack_catalog(&catalog_url, &verifying_key).await?;
        let mirror = doc
            .packs
            .iter()
            .find(|p| p.pack.pack_id() == pack_id)
            .ok_or_else(|| {
                ModelPackError::ModelPackNotInstalled(format!(
                    "pack '{pack_id}' not offered by LAN catalog"
                ))
            })?;
        fetch_and_install_pack_from_lan_mirror(&install_root, mirror, &verifying_key).await
    })
}
