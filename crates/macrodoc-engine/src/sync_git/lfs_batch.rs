// SPDX-License-Identifier: MPL-2.0

//! Fail-closed Git LFS Batch API v1 client.
//!
//! - Parses `.gitattributes` (`filter=lfs`) and `.lfsconfig` (`[lfs] url = ...`).
//! - Fails closed (`terminal_action_required`) when LFS is required and no reachable LFS endpoint exists.
//! - Isolates `actions.upload.header` on pre-signed `PUT` uploads (never attaches Git auth headers).
//! - Executes `actions.verify` when provided and produces the canonical 130-byte LFS v1 pointer.

use std::collections::HashMap;

use reqwest::Client;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use macrodoc_imaging::Sha256Digest;

use super::GitSyncError;

#[derive(Debug, Clone, Default)]
pub struct LfsRepoRules {
    pub lfs_patterns: Vec<String>,
    pub lfs_url_from_config: Option<String>,
}

impl LfsRepoRules {
    pub fn parse(gitattributes: Option<&str>, lfsconfig: Option<&str>) -> Self {
        let mut lfs_patterns = Vec::new();
        if let Some(attrs) = gitattributes {
            for line in attrs.lines() {
                let trimmed = line.trim();
                if trimmed.is_empty() || trimmed.starts_with('#') {
                    continue;
                }
                let mut parts = trimmed.split_whitespace();
                let Some(pat) = parts.next() else {
                    continue;
                };
                if parts.any(|tok| tok == "filter=lfs") {
                    lfs_patterns.push(pat.to_owned());
                }
            }
        }
        let lfs_url_from_config = lfsconfig.and_then(parse_lfsconfig_url);
        Self {
            lfs_patterns,
            lfs_url_from_config,
        }
    }

    pub fn requires_lfs_for_path(&self, relpath: &str, force_require_lfs: bool) -> bool {
        if force_require_lfs {
            return true;
        }
        let filename = relpath.rsplit('/').next().unwrap_or(relpath);
        self.lfs_patterns.iter().any(|pat| {
            let pat = pat.trim_start_matches('/');
            if pat.contains('/') {
                gitattributes_glob_match(pat, relpath)
            } else {
                gitattributes_glob_match(pat, filename)
            }
        })
    }
}

/// Exact gitattributes-compatible glob matcher supporting `**` (across `/`, including zero
/// directories in `**/`), `*` (within a single path segment), and `?` (single non-`/` byte).
/// Uses O(P*T) dynamic programming so adjacent `**/*.pdf` wildcards never lose backtrack state.
fn gitattributes_glob_match(pattern: &str, text: &str) -> bool {
    let mut tokens: Vec<GlobTok> = Vec::new();
    let p = pattern.as_bytes();
    let mut i = 0;
    while i < p.len() {
        if i + 1 < p.len() && p[i] == b'*' && p[i + 1] == b'*' {
            while i < p.len() && p[i] == b'*' {
                i += 1;
            }
            if i < p.len() && p[i] == b'/' {
                i += 1;
                tokens.push(GlobTok::DoubleStarSlash);
            } else {
                tokens.push(GlobTok::DoubleStar);
            }
        } else if p[i] == b'*' {
            i += 1;
            tokens.push(GlobTok::Star);
        } else if p[i] == b'?' {
            i += 1;
            tokens.push(GlobTok::Question);
        } else {
            tokens.push(GlobTok::Lit(p[i]));
            i += 1;
        }
    }

    let t = text.as_bytes();
    let m = t.len();
    let mut dp = vec![false; m + 1];
    dp[0] = true;

    for tok in tokens {
        let mut next = vec![false; m + 1];
        match tok {
            GlobTok::DoubleStar => {
                let mut seen = false;
                for j in 0..=m {
                    seen |= dp[j];
                    next[j] = seen;
                }
            }
            GlobTok::DoubleStarSlash => {
                // Matches zero directories (`""`) or any prefix ending in `'/'`.
                let mut seen = false;
                for j in 0..=m {
                    if dp[j] {
                        next[j] = true;
                        seen = true;
                    }
                    if seen && j > 0 && t[j - 1] == b'/' {
                        next[j] = true;
                    }
                }
            }
            GlobTok::Star => {
                let mut active = false;
                for j in 0..=m {
                    if j > 0 && t[j - 1] == b'/' {
                        active = false;
                    }
                    active |= dp[j];
                    next[j] = active;
                }
            }
            GlobTok::Question => {
                for j in 0..m {
                    if dp[j] && t[j] != b'/' {
                        next[j + 1] = true;
                    }
                }
            }
            GlobTok::Lit(b) => {
                for j in 0..m {
                    if dp[j] && t[j] == b {
                        next[j + 1] = true;
                    }
                }
            }
        }
        dp = next;
    }
    dp[m]
}

enum GlobTok {
    DoubleStar,
    DoubleStarSlash,
    Star,
    Question,
    Lit(u8),
}

fn parse_origin(url: &str) -> Option<(String, String, u16)> {
    let parsed = reqwest::Url::parse(url.trim()).ok()?;
    let scheme = parsed.scheme().to_ascii_lowercase();
    let host = parsed.host_str()?.to_ascii_lowercase();
    let port = parsed.port_or_known_default()?;
    Some((scheme, host, port))
}

/// Validates that `lfs_url` may receive the Git `Authorization` credential and plaintext PDF payload:
/// permits only an explicit user-configured `lfs_url` or an endpoint matching `repo_url`'s exact
/// `(scheme, host, port)` origin, blocking credential exfiltration via repo-controlled `.lfsconfig`.
pub fn validate_lfs_endpoint_for_auth(
    repo_url: &str,
    lfs_url: &str,
    user_configured_lfs_url: Option<&str>,
) -> Result<bool, GitSyncError> {
    let lfs_origin = parse_origin(lfs_url).ok_or_else(|| {
        GitSyncError::LfsFailClosed(format!("invalid LFS endpoint URL: {lfs_url}"))
    })?;
    if let Some(explicit) = user_configured_lfs_url
        .map(str::trim)
        .filter(|s| !s.is_empty())
        && parse_origin(explicit) == Some(lfs_origin.clone())
    {
        return Ok(true);
    }
    if let Some(repo_origin) = parse_origin(repo_url)
        && repo_origin == lfs_origin
    {
        return Ok(true);
    }
    Err(GitSyncError::LfsFailClosed(format!(
        "refusing to send Git credentials to cross-origin .lfsconfig endpoint '{lfs_url}' (repo '{repo_url}')"
    )))
}

fn parse_lfsconfig_url(cfg: &str) -> Option<String> {
    let mut in_lfs_section = false;
    for line in cfg.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') || trimmed.starts_with(';') {
            continue;
        }
        if trimmed.starts_with('[') && trimmed.ends_with(']') {
            in_lfs_section = trimmed.eq_ignore_ascii_case("[lfs]");
            continue;
        }
        if in_lfs_section
            && let Some((k, v)) = trimmed.split_once('=')
            && k.trim().eq_ignore_ascii_case("url")
        {
            let val = v.trim().trim_matches('"');
            if !val.is_empty() {
                return Some(val.trim_end_matches('/').to_owned());
            }
        }
    }
    None
}

/// Formats the canonical 130-byte Git LFS v1 pointer (`sha256` + `size`).
pub fn format_lfs_pointer_v1(sha256: &Sha256Digest, size: u64) -> Vec<u8> {
    format!(
        "version https://git-lfs.github.com/spec/v1\noid sha256:{}\nsize {}\n",
        sha256.to_hex(),
        size
    )
    .into_bytes()
}

#[derive(Debug, Serialize)]
struct BatchRequest<'a> {
    operation: &'static str,
    transfers: [&'static str; 1],
    objects: Vec<BatchObjectReq<'a>>,
}

#[derive(Debug, Serialize)]
struct BatchObjectReq<'a> {
    oid: &'a str,
    size: u64,
}

#[derive(Debug, Deserialize)]
struct BatchResponse {
    objects: Vec<BatchObjectResp>,
}

#[derive(Debug, Deserialize)]
struct BatchObjectResp {
    oid: String,
    actions: Option<BatchActions>,
    error: Option<BatchObjError>,
}

#[derive(Debug, Deserialize)]
struct BatchObjError {
    code: u16,
    message: String,
}

#[derive(Debug, Deserialize)]
struct BatchActions {
    upload: Option<BatchAction>,
    verify: Option<BatchAction>,
}

#[derive(Debug, Deserialize)]
struct BatchAction {
    href: String,
    #[serde(default)]
    header: HashMap<String, String>,
}

/// Uploads a binary object through Git LFS Batch API v1 (`POST /objects/batch` ->
/// pre-signed `PUT` with isolated `actions.upload.header` -> optional `actions.verify`),
/// returning the 130-byte LFS v1 pointer. Fails closed if `lfs_endpoint` is `None`.
pub async fn upload_object_lfs_batch_v1(
    client: &Client,
    lfs_endpoint_url: Option<&str>,
    git_auth_header: Option<&str>,
    object_bytes: &[u8],
) -> Result<Vec<u8>, GitSyncError> {
    let base = lfs_endpoint_url
        .map(|s| s.trim_end_matches('/'))
        .filter(|s| !s.is_empty())
        .ok_or_else(|| {
            GitSyncError::LfsFailClosed(
                "LFS required by .gitattributes or policy, but no reachable LFS endpoint exists"
                    .into(),
            )
        })?;

    let sha = Sha256Digest(Sha256::digest(object_bytes).into());
    let oid_hex = sha.to_hex();
    let size = object_bytes.len() as u64;

    let mut batch_req = client
        .post(format!("{base}/objects/batch"))
        .header("Accept", "application/vnd.git-lfs+json")
        .header("Content-Type", "application/vnd.git-lfs+json")
        .json(&BatchRequest {
            operation: "upload",
            transfers: ["basic"],
            objects: vec![BatchObjectReq {
                oid: &oid_hex,
                size,
            }],
        });
    if let Some(auth) = git_auth_header {
        batch_req = batch_req.header("Authorization", auth);
    }

    let resp = batch_req.send().await?;
    let status = resp.status();
    if !status.is_success() {
        let body = resp.text().await.unwrap_or_default();
        return Err(GitSyncError::LfsFailClosed(format!(
            "LFS /objects/batch HTTP {}: {body}",
            status.as_u16()
        )));
    }
    let batch: BatchResponse = resp.json().await?;
    let obj = batch
        .objects
        .into_iter()
        .find(|o| o.oid == oid_hex)
        .ok_or_else(|| {
            GitSyncError::LfsFailClosed("LFS batch response missing requested oid".into())
        })?;

    if let Some(err) = obj.error {
        return Err(GitSyncError::LfsFailClosed(format!(
            "LFS object error {}: {}",
            err.code, err.message
        )));
    }

    if let Some(actions) = obj.actions {
        if let Some(upload) = actions.upload {
            // Strictly isolate `actions.upload.header`: NEVER forward `git_auth_header` to S3/MinIO!
            let mut put_req = client
                .put(&upload.href)
                .header("Content-Length", size.to_string())
                .body(object_bytes.to_vec());
            for (k, v) in &upload.header {
                put_req = put_req.header(k.as_str(), v.as_str());
            }
            let put_resp = put_req.send().await?;
            if !put_resp.status().is_success() {
                let code = put_resp.status().as_u16();
                let body = put_resp.text().await.unwrap_or_default();
                return Err(GitSyncError::LfsFailClosed(format!(
                    "LFS pre-signed PUT failed HTTP {code}: {body}"
                )));
            }
        }

        if let Some(verify) = actions.verify {
            let mut ver_req = client
                .post(&verify.href)
                .header("Accept", "application/vnd.git-lfs+json")
                .header("Content-Type", "application/vnd.git-lfs+json")
                .json(&serde_json::json!({ "oid": oid_hex, "size": size }));
            for (k, v) in &verify.header {
                ver_req = ver_req.header(k.as_str(), v.as_str());
            }
            let ver_resp = ver_req.send().await?;
            if !ver_resp.status().is_success() {
                let code = ver_resp.status().as_u16();
                let body = ver_resp.text().await.unwrap_or_default();
                return Err(GitSyncError::LfsFailClosed(format!(
                    "LFS actions.verify failed HTTP {code}: {body}"
                )));
            }
        }
    }

    Ok(format_lfs_pointer_v1(&sha, size))
}
