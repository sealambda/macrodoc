// SPDX-License-Identifier: MPL-2.0

//! Sync target JSON configuration, hardened TLS/SSRF HTTP client builders, dedicated Tokio
//! worker execution, and normalized outbox delivery outcomes.

use std::collections::HashMap;
use std::time::Duration;

use reqwest::Client;
use serde::Deserialize;

use crate::sync_git::build_git_https_client;
use crate::{
    HomeServerTlsProfile, SsrfPolicy, build_hardened_reqwest_client,
    validate_outbound_https_url_with_policy,
};

use super::VaultOpError;

#[derive(Debug, Clone, Deserialize)]
#[serde(default)]
pub(super) struct SyncTargetConfig {
    pub(super) target_id: String,
    pub(super) kind: String,
    // Paperless-ngx
    pub(super) base_url: String,
    pub(super) auth_token: String,
    pub(super) title: Option<String>,
    pub(super) doc_date_iso: Option<String>,
    pub(super) tag_ids: Vec<i64>,
    pub(super) correspondent_id: Option<i64>,
    pub(super) document_type_id: Option<i64>,
    pub(super) storage_path_id: Option<i64>,
    // Git Inbox
    pub(super) transport: String, // "smart_http"
    pub(super) repo_url: String,
    pub(super) auth_header: Option<String>,
    pub(super) lfs_url: Option<String>,
    pub(super) force_lfs: bool,
    pub(super) branch_ref: String,
    pub(super) author_name: String,
    pub(super) author_email: String,
    // TLS / SSRF / HPKE
    pub(super) custom_ca_pem: Option<String>,
    pub(super) spki_pins_sha256: Vec<String>,
    pub(super) allow_private_rfc1918: bool,
    pub(super) allow_tailscale_cgnat: bool,
    // Release builds never read these from JSON, so a sealed config cannot enable the bypasses.
    #[cfg_attr(not(any(test, feature = "test-insecure-loopback")), serde(skip))]
    pub(super) allow_loopback_for_test: bool,
    #[cfg_attr(not(any(test, feature = "test-insecure-loopback")), serde(skip))]
    pub(super) allow_insecure_http_for_test: bool,
    pub(super) pk_ingress_hex: Option<String>,
}

impl Default for SyncTargetConfig {
    fn default() -> Self {
        Self {
            target_id: String::new(),
            kind: String::new(),
            base_url: String::new(),
            auth_token: String::new(),
            title: None,
            doc_date_iso: None,
            tag_ids: Vec::new(),
            correspondent_id: None,
            document_type_id: None,
            storage_path_id: None,
            transport: "smart_http".to_owned(),
            repo_url: String::new(),
            auth_header: None,
            lfs_url: None,
            force_lfs: false,
            branch_ref: "refs/heads/main".to_owned(),
            author_name: "Macrodoc Device".to_owned(),
            author_email: "macrodoc@local.invalid".to_owned(),
            custom_ca_pem: None,
            spki_pins_sha256: Vec::new(),
            allow_private_rfc1918: true,
            allow_tailscale_cgnat: true,
            allow_loopback_for_test: false,
            allow_insecure_http_for_test: false,
            pk_ingress_hex: None,
        }
    }
}

impl SyncTargetConfig {
    fn ssrf_policy(&self) -> SsrfPolicy {
        SsrfPolicy {
            allow_private_rfc1918: self.allow_private_rfc1918,
            allow_tailscale_cgnat: self.allow_tailscale_cgnat,
            allow_loopback_for_test: self.allow_loopback_for_test,
        }
    }

    fn tls_profile(&self) -> HomeServerTlsProfile {
        HomeServerTlsProfile {
            custom_ca_pem: self.custom_ca_pem.as_ref().map(|s| s.as_bytes().to_vec()),
            use_os_platform_trust: self.custom_ca_pem.is_none(),
            spki_pins_sha256: self.spki_pins_sha256.clone(),
            ssrf_policy: self.ssrf_policy(),
        }
    }

    pub(super) fn build_http_client(&self, target_url: &str) -> Result<Client, VaultOpError> {
        if self.allow_insecure_http_for_test && self.allow_loopback_for_test {
            let parsed = reqwest::Url::parse(target_url)
                .map_err(|e| VaultOpError::InvalidConfig(format!("invalid url: {e}")))?;
            let host = parsed.host_str().unwrap_or("");
            if host == "127.0.0.1" || host == "localhost" || host == "::1" {
                return crate::transport_tls::build_loopback_http_client(Some(
                    Duration::from_secs(30),
                ))
                .map_err(|e| VaultOpError::Unavailable(format!("http client: {e}")));
            }
        }
        validate_outbound_https_url_with_policy(target_url, self.ssrf_policy())
            .map_err(|e| VaultOpError::InvalidConfig(format!("SSRF/TLS rejected URL: {e}")))?;
        build_hardened_reqwest_client(&self.tls_profile())
            .map_err(|e| VaultOpError::Unavailable(format!("TLS client error: {e}")))
    }

    pub(super) fn build_git_http_client(&self, repo_url: &str) -> Result<Client, VaultOpError> {
        if self.allow_insecure_http_for_test && self.allow_loopback_for_test {
            return self.build_http_client(repo_url);
        }
        validate_outbound_https_url_with_policy(repo_url, self.ssrf_policy())
            .map_err(|e| VaultOpError::InvalidConfig(format!("SSRF/TLS rejected Git URL: {e}")))?;
        build_git_https_client(&self.tls_profile())
            .map_err(|e| VaultOpError::Unavailable(format!("Git TLS client error: {e}")))
    }
}

pub(super) fn parse_target_configs(
    raw_json: &str,
) -> Result<HashMap<String, SyncTargetConfig>, VaultOpError> {
    let val: serde_json::Value = serde_json::from_str(raw_json)
        .map_err(|e| VaultOpError::InvalidConfig(format!("invalid target_configs_json: {e}")))?;
    let mut map = HashMap::new();
    match val {
        serde_json::Value::Array(items) => {
            for item in items {
                let cfg: SyncTargetConfig = serde_json::from_value(item).map_err(|e| {
                    VaultOpError::InvalidConfig(format!("invalid target config item: {e}"))
                })?;
                if cfg.target_id.is_empty() {
                    return Err(VaultOpError::InvalidConfig(
                        "target config missing target_id".to_owned(),
                    ));
                }
                map.insert(cfg.target_id.clone(), cfg);
            }
        }
        serde_json::Value::Object(obj) => {
            if obj.contains_key("target_id") {
                let cfg: SyncTargetConfig = serde_json::from_value(serde_json::Value::Object(obj))
                    .map_err(|e| {
                        VaultOpError::InvalidConfig(format!("invalid target config: {e}"))
                    })?;
                map.insert(cfg.target_id.clone(), cfg);
            } else {
                for (k, v) in obj {
                    let mut cfg: SyncTargetConfig = serde_json::from_value(v).map_err(|e| {
                        VaultOpError::InvalidConfig(format!("invalid target '{k}': {e}"))
                    })?;
                    if cfg.target_id.is_empty() {
                        cfg.target_id = k.clone();
                    }
                    map.insert(k, cfg);
                }
            }
        }
        _ => {
            return Err(VaultOpError::InvalidConfig(
                "target_configs_json must be a JSON object or array".to_owned(),
            ));
        }
    }
    Ok(map)
}

pub(super) fn run_on_dedicated_tokio<F, T>(fut: F) -> Result<T, VaultOpError>
where
    F: Future<Output = Result<T, VaultOpError>> + Send + 'static,
    T: Send + 'static,
{
    std::thread::spawn(move || {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .map_err(|e| VaultOpError::Unavailable(format!("tokio runtime: {e}")))?;
        rt.block_on(fut)
    })
    .join()
    .map_err(|_| VaultOpError::Unavailable("sync worker thread panicked".to_owned()))?
}

pub(super) enum JobDeliveryOutcome {
    Succeeded {
        remote_ref: String,
    },
    Deferred {
        retry_after_secs: Option<u64>,
        code: &'static str,
        detail: String,
    },
    PendingAck {
        task_id: String,
    },
    Terminal {
        code: &'static str,
        detail: String,
    },
}
