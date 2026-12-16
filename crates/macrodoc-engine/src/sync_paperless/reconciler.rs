// SPDX-License-Identifier: MPL-2.0

//! `Paperless-ngx` `/api/tasks/` strict `v10` vs `<= v9` polling, integer PK `{"tasks": [task.id]}`
//! acknowledgment, trashed-duplicate detection (`deleted_at != null` / `404`), and two-stage
//! `upload_uncertain` mid-POST drop convergence.

use std::collections::HashMap;

use reqwest::Client;
use serde::{Deserialize, Serialize};

use super::{CustomFieldValue, PaperlessError, PaperlessVersion, http_status_error};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum ReconcileOutcome {
    Pending,
    NeedsPostConsumePatch { task_pk_id: i64, document_id: i64 },
    Succeeded { task_pk_id: i64, document_id: i64 },
    TerminalActionRequired { reason: String },
    RetryableError { reason: String },
}

#[derive(Debug, Clone, Deserialize)]
pub struct PaperlessTaskV10ResultData {
    pub document_id: Option<i64>,
    pub duplicate_of: Option<i64>,
    pub error_message: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct PaperlessTaskV10 {
    pub id: i64,
    pub task_id: String,
    pub task_file_name: Option<String>,
    pub task_type: Option<String>,
    pub status: String,
    pub result_data: Option<PaperlessTaskV10ResultData>,
    #[serde(default)]
    pub related_document_ids: Vec<i64>,
}

#[derive(Debug, Clone, Deserialize)]
struct TaskPageV10 {
    next: Option<String>,
    results: Vec<PaperlessTaskV10>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct PaperlessTaskV9 {
    pub id: i64,
    pub task_id: String,
    pub task_file_name: Option<String>,
    pub task_name: Option<String>,
    pub status: String,
    pub result: Option<String>,
    pub related_document: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct PaperlessDocumentVersionMeta {
    pub checksum: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct PaperlessDocumentMeta {
    pub id: i64,
    pub checksum: Option<String>,
    pub deleted_at: Option<String>,
    /// Paperless-ngx `v3.x` stores per-version SHA-256 checksums inside `versions[].checksum`.
    #[serde(default)]
    pub versions: Vec<PaperlessDocumentVersionMeta>,
}

impl PaperlessDocumentMeta {
    /// Returns `true` if `expected_sha256` matches top-level `checksum` (`<= v2.x`) or any
    /// entry in `versions[].checksum` (`v3.x+`).
    pub fn matches_checksum(&self, expected_sha256: &str) -> bool {
        self.checksum.as_deref() == Some(expected_sha256)
            || self
                .versions
                .iter()
                .any(|v| v.checksum.as_deref() == Some(expected_sha256))
    }
}

#[derive(Debug, Clone)]
pub struct NormalizedTaskRecord {
    pub pk_id: i64,
    pub task_uuid: String,
    pub task_file_name: Option<String>,
    pub is_success: bool,
    pub is_failure: bool,
    pub related_document_id: Option<i64>,
    pub duplicate_of_id: Option<i64>,
    pub error_detail: Option<String>,
}

impl From<PaperlessTaskV10> for NormalizedTaskRecord {
    fn from(t: PaperlessTaskV10) -> Self {
        let st = t.status.as_str();
        let is_success = st == "success";
        let is_failure = st == "failure" || st == "failed";
        let doc_from_data = t.result_data.as_ref().and_then(|d| d.document_id);
        let dup_from_data = t.result_data.as_ref().and_then(|d| d.duplicate_of);
        let err_from_data = t.result_data.as_ref().and_then(|d| d.error_message.clone());
        let related = doc_from_data.or_else(|| t.related_document_ids.first().copied());
        Self {
            pk_id: t.id,
            task_uuid: t.task_id,
            task_file_name: t.task_file_name,
            is_success,
            is_failure,
            related_document_id: related,
            duplicate_of_id: dup_from_data,
            error_detail: err_from_data,
        }
    }
}

impl From<PaperlessTaskV9> for NormalizedTaskRecord {
    fn from(t: PaperlessTaskV9) -> Self {
        let st = t.status.as_str();
        let is_success = st == "SUCCESS";
        let is_failure = st == "FAILURE" || st == "REVOKED";
        let related = t
            .related_document
            .as_deref()
            .and_then(|s| s.trim().parse::<i64>().ok());
        let duplicate_of_id = t.result.as_deref().and_then(parse_v9_duplicate_doc_id);
        Self {
            pk_id: t.id,
            task_uuid: t.task_id,
            task_file_name: t.task_file_name,
            is_success,
            is_failure,
            related_document_id: related,
            duplicate_of_id,
            error_detail: t.result,
        }
    }
}

/// Extracts `<id>` from Paperless `<= v9` duplicate error messages (`... (#418)`).
pub fn parse_v9_duplicate_doc_id(result_text: &str) -> Option<i64> {
    if !result_text.to_ascii_lowercase().contains("duplicate") {
        return None;
    }
    for segment in result_text.split("(#").skip(1) {
        let digits_len = segment.bytes().take_while(u8::is_ascii_digit).count();
        if digits_len > 0 && segment.as_bytes().get(digits_len) == Some(&b')') {
            return segment[..digits_len].parse::<i64>().ok();
        }
    }
    None
}

fn resolve_same_origin_next_url(
    base_url: &reqwest::Url,
    raw_next: &str,
) -> Result<String, PaperlessError> {
    let resolved = base_url
        .join(raw_next)
        .map_err(|e| PaperlessError::Dependency(format!("invalid pagination URL: {e}")))?;
    let same_origin = resolved.scheme() == base_url.scheme()
        && resolved.host() == base_url.host()
        && resolved.port_or_known_default() == base_url.port_or_known_default();
    if !same_origin {
        return Err(PaperlessError::Dependency(format!(
            "refusing cross-origin pagination URL in Paperless tasks response: {}",
            resolved.origin().ascii_serialization()
        )));
    }
    Ok(resolved.into())
}

/// Stage 1 of `upload_uncertain` recovery:
/// Queries unacknowledged `consume_file` tasks and adopts any task matching `task_file_name == deterministic_filename`.
pub async fn adopt_uncertain_task_by_filename(
    client: &Client,
    base_url: &str,
    auth_token: &str,
    api_version: u8,
    accept_header: &str,
    extra_headers: &HashMap<String, String>,
    deterministic_filename: &str,
) -> Result<Option<NormalizedTaskRecord>, PaperlessError> {
    let base = base_url.trim_end_matches('/');
    let base_parsed = reqwest::Url::parse(base)
        .map_err(|e| PaperlessError::Dependency(format!("{base}: {e}")))?;
    let mut next_url = Some(if api_version >= 10 {
        format!("{base}/api/tasks/?task_type=consume_file&acknowledged=false")
    } else {
        format!("{base}/api/tasks/?task_name=consume_file&acknowledged=false")
    });

    const MAX_TASK_PAGES: usize = 10;
    for _ in 0..MAX_TASK_PAGES {
        let Some(url) = next_url.take() else {
            break;
        };
        let mut req = client
            .get(&url)
            .header("Authorization", format!("Token {auth_token}"))
            .header("Accept", accept_header);
        for (k, v) in extra_headers {
            req = req.header(k.as_str(), v.as_str());
        }
        let resp = req.send().await?;
        let status = resp.status();
        if !status.is_success() {
            return Err(http_status_error(resp).await);
        }

        let tasks: Vec<NormalizedTaskRecord> = if api_version >= 10 {
            let page: TaskPageV10 = resp.json().await?;
            next_url = match page.next.filter(|u| !u.is_empty()) {
                Some(raw_next) => Some(resolve_same_origin_next_url(&base_parsed, &raw_next)?),
                None => None,
            };
            page.results.into_iter().map(Into::into).collect()
        } else {
            let arr: Vec<PaperlessTaskV9> = resp.json().await?;
            arr.into_iter().map(Into::into).collect()
        };

        if let Some(found) = tasks
            .into_iter()
            .find(|t| t.task_file_name.as_deref() == Some(deterministic_filename))
        {
            return Ok(Some(found));
        }
    }

    Ok(None)
}

/// Context bundle for [`poll_and_reconcile_task`].
pub struct ReconcileTaskRequest<'a> {
    pub client: &'a Client,
    pub base_url: &'a str,
    pub auth_token: &'a str,
    pub api_version: u8,
    pub server_semver: Option<PaperlessVersion>,
    pub accept_header: &'a str,
    pub extra_headers: &'a HashMap<String, String>,
    pub task_uuid: &'a str,
    pub expected_pdf_sha256: &'a str,
    pub has_custom_fields: bool,
}

async fn verify_duplicate_and_ack(
    req: &ReconcileTaskRequest<'_>,
    base: &str,
    task_pk_id: i64,
    dup_id: i64,
) -> Result<ReconcileOutcome, PaperlessError> {
    let mut doc_req = req
        .client
        .get(format!("{base}/api/documents/{dup_id}/"))
        .header("Authorization", format!("Token {}", req.auth_token))
        .header("Accept", req.accept_header);
    for (k, v) in req.extra_headers {
        doc_req = doc_req.header(k.as_str(), v.as_str());
    }
    let doc_resp = doc_req.send().await?;
    if doc_resp.status().as_u16() == 404 {
        return Ok(ReconcileOutcome::TerminalActionRequired {
            reason: format!("Duplicate document #{dup_id} returned 404 (in Trash/deleted)"),
        });
    }
    if !doc_resp.status().is_success() {
        let code = doc_resp.status().as_u16();
        if code >= 500 {
            return Ok(ReconcileOutcome::RetryableError {
                reason: format!("HTTP {code} fetching duplicate #{dup_id}"),
            });
        }
        return Ok(ReconcileOutcome::TerminalActionRequired {
            reason: format!("Failed fetching duplicate #{dup_id}: HTTP {code}"),
        });
    }
    let meta: PaperlessDocumentMeta = doc_resp.json().await?;
    if meta.deleted_at.is_some() {
        return Ok(ReconcileOutcome::TerminalActionRequired {
            reason: format!(
                "Duplicate document #{dup_id} is in Paperless Trash (deleted_at != null)"
            ),
        });
    }
    if !meta.matches_checksum(req.expected_pdf_sha256) {
        return Ok(ReconcileOutcome::TerminalActionRequired {
            reason: format!(
                "Duplicate #{dup_id} checksum mismatch (expected {}, got {:?}, versions={:?})",
                req.expected_pdf_sha256, meta.checksum, meta.versions
            ),
        });
    }

    acknowledge_task_pk(
        req.client,
        base,
        req.auth_token,
        req.accept_header,
        req.extra_headers,
        task_pk_id,
    )
    .await?;

    let needs_patch = req.has_custom_fields
        && req
            .server_semver
            .is_none_or(|v| !v.supports_inline_post_document_custom_fields());
    if needs_patch {
        return Ok(ReconcileOutcome::NeedsPostConsumePatch {
            task_pk_id,
            document_id: dup_id,
        });
    }
    Ok(ReconcileOutcome::Succeeded {
        task_pk_id,
        document_id: dup_id,
    })
}

/// Polls `/api/tasks/?task_id=<uuid>`, branches strictly on `api_version >= 10` vs `<= 9`,
/// verifies duplicate SHA-256 checksums (`deleted_at == null`), acknowledges integer PK
/// `{"tasks": [task.id]}`, and indicates whether Path B post-consume `PATCH` is required.
pub async fn poll_and_reconcile_task(
    req: &ReconcileTaskRequest<'_>,
) -> Result<ReconcileOutcome, PaperlessError> {
    let base = req.base_url.trim_end_matches('/');
    let url = reqwest::Url::parse_with_params(
        &format!("{base}/api/tasks/"),
        &[("task_id", req.task_uuid)],
    )
    .map_err(|e| PaperlessError::Dependency(e.to_string()))?;
    let mut http_req = req
        .client
        .get(url)
        .header("Authorization", format!("Token {}", req.auth_token))
        .header("Accept", req.accept_header);
    for (k, v) in req.extra_headers {
        http_req = http_req.header(k.as_str(), v.as_str());
    }
    let resp = http_req.send().await?;
    let status = resp.status();
    if status.as_u16() >= 500 || !status.is_success() {
        return Err(http_status_error(resp).await);
    }

    let task: Option<NormalizedTaskRecord> = if req.api_version >= 10 {
        let page: TaskPageV10 = resp.json().await?;
        page.results.into_iter().next().map(Into::into)
    } else {
        let arr: Vec<PaperlessTaskV9> = resp.json().await?;
        arr.into_iter().next().map(Into::into)
    };

    let Some(task) = task else {
        return Ok(ReconcileOutcome::Pending);
    };

    if task.is_success {
        let Some(doc_id) = task.related_document_id else {
            return Ok(ReconcileOutcome::TerminalActionRequired {
                reason: "Celery task succeeded without related document_id".into(),
            });
        };
        acknowledge_task_pk(
            req.client,
            base,
            req.auth_token,
            req.accept_header,
            req.extra_headers,
            task.pk_id,
        )
        .await?;
        let needs_patch = req.has_custom_fields
            && req
                .server_semver
                .is_none_or(|v| !v.supports_inline_post_document_custom_fields());
        if needs_patch {
            return Ok(ReconcileOutcome::NeedsPostConsumePatch {
                task_pk_id: task.pk_id,
                document_id: doc_id,
            });
        }
        return Ok(ReconcileOutcome::Succeeded {
            task_pk_id: task.pk_id,
            document_id: doc_id,
        });
    }

    if task.is_failure {
        if let Some(dup_id) = task.duplicate_of_id {
            return verify_duplicate_and_ack(req, base, task.pk_id, dup_id).await;
        }

        return Ok(ReconcileOutcome::TerminalActionRequired {
            reason: task
                .error_detail
                .unwrap_or_else(|| "Paperless Celery ConsumerError".to_owned()),
        });
    }

    Ok(ReconcileOutcome::Pending)
}

/// Sends `POST /api/tasks/acknowledge/` with integer primary key `{"tasks": [task_pk_id]}`.
pub async fn acknowledge_task_pk(
    client: &Client,
    base_url: &str,
    auth_token: &str,
    accept_header: &str,
    extra_headers: &HashMap<String, String>,
    task_pk_id: i64,
) -> Result<(), PaperlessError> {
    let base = base_url.trim_end_matches('/');
    let mut req = client
        .post(format!("{base}/api/tasks/acknowledge/"))
        .header("Authorization", format!("Token {auth_token}"))
        .header("Accept", accept_header)
        .json(&serde_json::json!({ "tasks": [task_pk_id] }));
    for (k, v) in extra_headers {
        req = req.header(k.as_str(), v.as_str());
    }
    let resp = req.send().await?;
    let status = resp.status();
    if !status.is_success() {
        return Err(http_status_error(resp).await);
    }
    Ok(())
}

/// Path B (`X-Version < 2.19.0`) idempotent post-consume `PATCH /api/documents/<id>/` for custom fields.
pub async fn patch_post_consume_custom_fields(
    client: &Client,
    base_url: &str,
    auth_token: &str,
    accept_header: &str,
    extra_headers: &HashMap<String, String>,
    document_id: i64,
    custom_fields: &[CustomFieldValue],
) -> Result<(), PaperlessError> {
    let base = base_url.trim_end_matches('/');
    let payload: Vec<serde_json::Value> = custom_fields
        .iter()
        .map(|cf| {
            serde_json::json!({
                "field": cf.field_id,
                "value": cf.value,
            })
        })
        .collect();
    let mut req = client
        .patch(format!("{base}/api/documents/{document_id}/"))
        .header("Authorization", format!("Token {auth_token}"))
        .header("Accept", accept_header)
        .json(&serde_json::json!({ "custom_fields": payload }));
    for (k, v) in extra_headers {
        req = req.header(k.as_str(), v.as_str());
    }
    let resp = req.send().await?;
    let status = resp.status();
    if !status.is_success() {
        return Err(http_status_error(resp).await);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn paperless_pagination_rejects_cross_origin_next_urls() {
        let base = reqwest::Url::parse("https://paperless.lan:8443").unwrap();
        assert_eq!(
            resolve_same_origin_next_url(&base, "/api/tasks/?page=2").unwrap(),
            "https://paperless.lan:8443/api/tasks/?page=2"
        );
        assert_eq!(
            resolve_same_origin_next_url(&base, "https://paperless.lan:8443/api/tasks/?page=3")
                .unwrap(),
            "https://paperless.lan:8443/api/tasks/?page=3"
        );
        assert!(resolve_same_origin_next_url(&base, "https://evil.example/api/tasks/").is_err());
        assert!(
            resolve_same_origin_next_url(&base, "http://paperless.lan:8443/api/tasks/").is_err()
        );
        assert!(
            resolve_same_origin_next_url(&base, "https://paperless.lan:9443/api/tasks/").is_err()
        );
    }
}
