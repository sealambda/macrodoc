// SPDX-License-Identifier: MPL-2.0

//! `Paperless-ngx` API v10/v9 sync client, taxonomy mirror, and two-stage reconciler.

pub mod reconciler;
pub mod taxonomy;

use std::collections::HashMap;
use std::io::Read;

use bytes::Bytes;
use futures_util::stream;
use reqwest::Client;
use reqwest::multipart::{Form, Part};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use thiserror::Error;
use zeroize::Zeroizing;

pub use reconciler::{
    NormalizedTaskRecord, PaperlessDocumentMeta, PaperlessTaskV9, PaperlessTaskV10,
    PaperlessTaskV10ResultData, ReconcileOutcome, ReconcileTaskRequest, acknowledge_task_pk,
    adopt_uncertain_task_by_filename, parse_v9_duplicate_doc_id, patch_post_consume_custom_fields,
    poll_and_reconcile_task,
};
pub use taxonomy::{
    CustomFieldDef, CustomFieldExtraData, MatchingAlgorithm, OfflineTaxonomyMatch, SelectOption,
    TaxonomyItem, TaxonomyMirror, ensure_tag_with_guard, fetch_taxonomy_mirror, item_matches_text,
};

pub const PAPERLESS_NEGOTIATED_MAX_VERSION: u8 = 10;
const PAPERLESS_VERSION_LADDER: [u8; 4] = [10, 9, 7, 6];
const UPLOAD_CHUNK_BYTES: usize = 65_536;

#[derive(Debug, Error)]
pub enum PaperlessError {
    #[error("HTTP transport error: {0}")]
    Reqwest(#[from] reqwest::Error),
    #[error("JSON error: {0}")]
    Json(#[from] serde_json::Error),
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),
    #[error("Paperless HTTP status {status}: {body}")]
    HttpStatus {
        status: u16,
        body: String,
        retry_after: Option<String>,
    },
    #[error("all Paperless API versions (10, 9, 7, 6) rejected with 406 Not Acceptable")]
    VersionNegotiationFailed,
    #[error("tag creation forbidden without explicit user approval: '{0}'")]
    TagCreationForbidden(String),
    #[error("crypto/outbox dependency error: {0}")]
    Dependency(String),
}

pub(crate) async fn http_status_error(resp: reqwest::Response) -> PaperlessError {
    let status = resp.status().as_u16();
    let retry_after = resp
        .headers()
        .get(reqwest::header::RETRY_AFTER)
        .and_then(|v| v.to_str().ok())
        .map(str::to_owned);
    let body = resp.text().await.unwrap_or_default();
    PaperlessError::HttpStatus {
        status,
        body,
        retry_after,
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct PaperlessVersion {
    pub major: u16,
    pub minor: u16,
    pub patch: u16,
}

impl PaperlessVersion {
    pub fn parse(s: &str) -> Option<Self> {
        let clean = s.trim().trim_start_matches('v');
        let mut parts = clean.split('.');
        let major = parts.next()?.parse::<u16>().ok()?;
        let minor = parts.next().unwrap_or("0").parse::<u16>().ok()?;
        let patch_raw = parts.next().unwrap_or("0");
        let patch_digits: String = patch_raw
            .chars()
            .take_while(|c| c.is_ascii_digit())
            .collect();
        let patch = if patch_digits.is_empty() {
            0
        } else {
            patch_digits.parse::<u16>().ok()?
        };
        Some(Self {
            major,
            minor,
            patch,
        })
    }

    /// Upstream PR `#10859` (`X-Version >= 2.19.0`) supports inline JSON `custom_fields` in `post_document`.
    pub fn supports_inline_post_document_custom_fields(self) -> bool {
        (self.major, self.minor, self.patch) >= (2, 19, 0)
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct NegotiatedPaperlessCapabilities {
    pub api_version: u8,
    pub server_version: Option<PaperlessVersion>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CustomFieldValue {
    pub field_id: i64,
    pub value: serde_json::Value,
}

#[derive(Debug, Clone)]
pub struct PostDocumentMetadata {
    pub title: String,
    pub deterministic_filename: String,
    pub created_iso_date: String,
    pub correspondent_id: Option<i64>,
    pub document_type_id: Option<i64>,
    pub storage_path_id: Option<i64>,
    pub archive_serial_number: Option<i64>,
    pub tag_ids: Vec<i64>,
    pub custom_fields: Vec<CustomFieldValue>,
}

/// Stateful-capability client for a single `Paperless-ngx` instance.
pub struct PaperlessClient {
    http: Client,
    base_url: String,
    auth_token: Zeroizing<String>,
    extra_headers: HashMap<String, String>,
    negotiated: Option<NegotiatedPaperlessCapabilities>,
}

impl PaperlessClient {
    pub fn new(
        http: Client,
        base_url: impl Into<String>,
        auth_token: Zeroizing<String>,
        extra_headers: HashMap<String, String>,
    ) -> Self {
        Self {
            http,
            base_url: base_url.into().trim_end_matches('/').to_owned(),
            auth_token,
            extra_headers,
            negotiated: None,
        }
    }

    pub fn negotiated(&self) -> Option<&NegotiatedPaperlessCapabilities> {
        self.negotiated.as_ref()
    }

    /// One-time `POST /api/token/` credential exchange disposing `password` and `mfa_code` cleanly.
    pub async fn bootstrap_token(
        http: &Client,
        base_url: &str,
        username: &str,
        password: Zeroizing<String>,
        mfa_code: Option<Zeroizing<String>>,
    ) -> Result<Zeroizing<String>, PaperlessError> {
        #[derive(Deserialize)]
        struct TokenResp {
            token: String,
        }
        let mut body = serde_json::json!({
            "username": username,
            "password": password.as_str(),
        });
        if let Some(code) = &mfa_code {
            body["code"] = serde_json::Value::String(code.as_str().to_owned());
        }
        let resp = http
            .post(format!("{}/api/token/", base_url.trim_end_matches('/')))
            .json(&body)
            .send()
            .await?;
        drop(password);
        drop(mfa_code);
        let status = resp.status();
        if !status.is_success() {
            return Err(http_status_error(resp).await);
        }
        let parsed: TokenResp = resp.json().await?;
        Ok(Zeroizing::new(parsed.token))
    }

    /// Negotiates `Accept: application/json; version=10`, stepping down `9 -> 7 -> 6` on HTTP `406`.
    /// Falls back from `/api/` to `/api/tags/?page_size=1` when `Paperless-ngx v3.x+` redirects `/api/`
    /// to its HTML `schema/view/` UI endpoint.
    pub async fn negotiate_capabilities(
        &mut self,
    ) -> Result<NegotiatedPaperlessCapabilities, PaperlessError> {
        for &ver in &PAPERLESS_VERSION_LADDER {
            let accept = format!("application/json; version={ver}");
            let mut probe_paths = ["/api/", "/api/tags/?page_size=1"].into_iter();
            let mut chosen_resp = None;

            for probe_path in &mut probe_paths {
                let mut req = self
                    .http
                    .get(format!("{}{probe_path}", self.base_url))
                    .header(
                        "Authorization",
                        format!("Token {}", self.auth_token.as_str()),
                    )
                    .header("Accept", &accept);
                for (k, v) in &self.extra_headers {
                    req = req.header(k.as_str(), v.as_str());
                }
                let resp = req.send().await?;
                let is_html_schema_redirect = resp.url().path().contains("schema/view")
                    || resp
                        .headers()
                        .get(reqwest::header::CONTENT_TYPE)
                        .and_then(|v| v.to_str().ok())
                        .is_some_and(|ct| ct.contains("text/html"));
                if probe_path == "/api/" && is_html_schema_redirect {
                    continue;
                }
                chosen_resp = Some(resp);
                break;
            }

            let Some(resp) = chosen_resp else {
                continue;
            };
            let status = resp.status();
            if status.as_u16() == 406 {
                continue;
            }
            if !status.is_success() {
                return Err(http_status_error(resp).await);
            }
            let hdr_api = resp
                .headers()
                .get("X-Api-Version")
                .and_then(|h| h.to_str().ok())
                .and_then(|s| s.trim().parse::<u8>().ok())
                .unwrap_or(ver);
            let hdr_srv = resp
                .headers()
                .get("X-Version")
                .and_then(|h| h.to_str().ok())
                .and_then(PaperlessVersion::parse);
            let caps = NegotiatedPaperlessCapabilities {
                api_version: hdr_api,
                server_version: hdr_srv,
            };
            self.negotiated = Some(caps.clone());
            return Ok(caps);
        }
        Err(PaperlessError::VersionNegotiationFailed)
    }

    fn accept_header(&self) -> String {
        let ver = self
            .negotiated
            .as_ref()
            .map_or(PAPERLESS_NEGOTIATED_MAX_VERSION, |c| c.api_version);
        format!("application/json; version={ver}")
    }

    pub async fn mirror_taxonomy(&self) -> Result<TaxonomyMirror, PaperlessError> {
        fetch_taxonomy_mirror(
            &self.http,
            &self.base_url,
            self.auth_token.as_str(),
            &self.accept_header(),
            &self.extra_headers,
        )
        .await
    }

    pub async fn create_tag_if_allowed(
        &self,
        tag_name: &str,
        user_approved_create: bool,
    ) -> Result<TaxonomyItem, PaperlessError> {
        ensure_tag_with_guard(
            &self.http,
            &self.base_url,
            self.auth_token.as_str(),
            &self.accept_header(),
            &self.extra_headers,
            tag_name,
            user_approved_create,
        )
        .await
    }

    /// Streams `POST /api/documents/post_document/` in `64 KiB` multipart chunks with explicit
    /// `Content-Length` (required by Paperless-ngx `v3.x` `granian` ASGI, which rejects chunked
    /// multipart request bodies), sending `custom_fields` inline iff `X-Version >= 2.19.0`.
    pub async fn post_document_chunked<R: Read + Send + 'static>(
        &self,
        reader: R,
        content_length: u64,
        meta: &PostDocumentMetadata,
    ) -> Result<String, PaperlessError> {
        let mut chunk_iter_reader = reader;
        let chunk_stream = stream::poll_fn(move |_cx| {
            let mut buf = vec![0u8; UPLOAD_CHUNK_BYTES];
            match chunk_iter_reader.read(&mut buf) {
                Ok(0) => std::task::Poll::Ready(None),
                Ok(n) => {
                    buf.truncate(n);
                    std::task::Poll::Ready(Some(Ok::<Bytes, std::io::Error>(Bytes::from(buf))))
                }
                Err(e) => std::task::Poll::Ready(Some(Err(e))),
            }
        });

        let doc_part =
            Part::stream_with_length(reqwest::Body::wrap_stream(chunk_stream), content_length)
                .file_name(meta.deterministic_filename.clone())
                .mime_str("application/pdf")?;

        let mut form = Form::new()
            .part("document", doc_part)
            .text("title", meta.title.clone())
            .text("created", meta.created_iso_date.clone());

        if let Some(c) = meta.correspondent_id {
            form = form.text("correspondent", c.to_string());
        }
        if let Some(dt) = meta.document_type_id {
            form = form.text("document_type", dt.to_string());
        }
        if let Some(sp) = meta.storage_path_id {
            form = form.text("storage_path", sp.to_string());
        }
        if let Some(asn) = meta.archive_serial_number {
            form = form.text("archive_serial_number", asn.to_string());
        }
        // Repeated `name="tags"` form parts (one per integer tag ID).
        for tag_id in &meta.tag_ids {
            form = form.text("tags", tag_id.to_string());
        }

        // Path A: inline JSON `custom_fields` ONLY when X-Version >= 2.19.0
        let send_inline_cf = !meta.custom_fields.is_empty()
            && self
                .negotiated
                .as_ref()
                .and_then(|c| c.server_version)
                .is_some_and(|v| v.supports_inline_post_document_custom_fields());
        if send_inline_cf {
            let mut map = serde_json::Map::new();
            for cf in &meta.custom_fields {
                map.insert(cf.field_id.to_string(), cf.value.clone());
            }
            let json_str = serde_json::Value::Object(map).to_string();
            form = form.text("custom_fields", json_str);
        }

        let mut req = self
            .http
            .post(format!("{}/api/documents/post_document/", self.base_url))
            .header(
                "Authorization",
                format!("Token {}", self.auth_token.as_str()),
            )
            .header("Accept", self.accept_header())
            .multipart(form);
        for (k, v) in &self.extra_headers {
            req = req.header(k.as_str(), v.as_str());
        }

        let resp = req.send().await?;
        let status = resp.status();
        if !status.is_success() {
            return Err(http_status_error(resp).await);
        }
        let body = resp.text().await?;
        let task_uuid = body.trim().trim_matches('"').to_owned();
        Ok(task_uuid)
    }

    pub async fn adopt_uncertain(
        &self,
        deterministic_filename: &str,
    ) -> Result<Option<NormalizedTaskRecord>, PaperlessError> {
        let api_version = self
            .negotiated
            .as_ref()
            .map_or(PAPERLESS_NEGOTIATED_MAX_VERSION, |c| c.api_version);
        adopt_uncertain_task_by_filename(
            &self.http,
            &self.base_url,
            self.auth_token.as_str(),
            api_version,
            &self.accept_header(),
            &self.extra_headers,
            deterministic_filename,
        )
        .await
    }

    pub async fn reconcile_task(
        &self,
        task_uuid: &str,
        expected_pdf_sha256: &str,
        custom_fields: &[CustomFieldValue],
    ) -> Result<ReconcileOutcome, PaperlessError> {
        let api_version = self
            .negotiated
            .as_ref()
            .map_or(PAPERLESS_NEGOTIATED_MAX_VERSION, |c| c.api_version);
        let server_ver = self.negotiated.as_ref().and_then(|c| c.server_version);
        let accept_header = self.accept_header();
        let outcome = poll_and_reconcile_task(&ReconcileTaskRequest {
            client: &self.http,
            base_url: &self.base_url,
            auth_token: self.auth_token.as_str(),
            api_version,
            server_semver: server_ver,
            accept_header: &accept_header,
            extra_headers: &self.extra_headers,
            task_uuid,
            expected_pdf_sha256,
            has_custom_fields: !custom_fields.is_empty(),
        })
        .await?;

        if let ReconcileOutcome::NeedsPostConsumePatch {
            task_pk_id,
            document_id,
        } = outcome
        {
            patch_post_consume_custom_fields(
                &self.http,
                &self.base_url,
                self.auth_token.as_str(),
                &self.accept_header(),
                &self.extra_headers,
                document_id,
                custom_fields,
            )
            .await?;
            return Ok(ReconcileOutcome::Succeeded {
                task_pk_id,
                document_id,
            });
        }

        Ok(outcome)
    }
}

/// Computes canonical Paperless `Document.checksum` (`SHA-256` lowercase hex).
pub fn pdf_sha256_hex(pdf_bytes: &[u8]) -> String {
    let digest: [u8; 32] = Sha256::digest(pdf_bytes).into();
    macrodoc_imaging::Sha256Digest(digest).to_hex()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::OCR_REVIEW_NEEDED_TAG;
    use std::io::Cursor;
    use wiremock::matchers::{header, method, path, query_param};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    #[tokio::test]
    async fn api_v10_negotiation_tag_guard_inline_custom_fields_and_upload_uncertain_recovery() {
        let server = MockServer::start().await;

        // 1. /api/ responds with v10 + X-Version 2.19.0
        Mock::given(method("GET"))
            .and(path("/api/"))
            .and(header("Accept", "application/json; version=10"))
            .respond_with(
                ResponseTemplate::new(200)
                    .insert_header("X-Api-Version", "10")
                    .insert_header("X-Version", "2.19.0")
                    .set_body_json(serde_json::json!({})),
            )
            .mount(&server)
            .await;

        // 2. Taxonomy endpoints
        Mock::given(method("GET"))
            .and(path("/api/tags/"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "count": 1,
                "next": null,
                "results": [{"id": 7, "name": "tax", "match": "invoice tax", "matching_algorithm": 2, "is_insensitive": true}]
            })))
            .mount(&server)
            .await;
        for empty_ep in [
            "/api/correspondents/",
            "/api/document_types/",
            "/api/storage_paths/",
        ] {
            Mock::given(method("GET"))
                .and(path(empty_ep))
                .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                    "count": 0, "next": null, "results": []
                })))
                .mount(&server)
                .await;
        }
        Mock::given(method("GET"))
            .and(path("/api/custom_fields/"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "count": 1,
                "next": null,
                "results": [{
                    "id": 11,
                    "name": "Category",
                    "data_type": "select",
                    "extra_data": {"select_options": [{"id": "01J9OPTID", "label": "Medical"}]}
                }]
            })))
            .mount(&server)
            .await;

        // 3. Guarded POST /api/tags/ should only receive system/approved tags
        Mock::given(method("POST"))
            .and(path("/api/tags/"))
            .respond_with(ResponseTemplate::new(201).set_body_json(serde_json::json!({
                "id": 99,
                "name": OCR_REVIEW_NEEDED_TAG
            })))
            .mount(&server)
            .await;

        let mut client = PaperlessClient::new(
            crate::transport_tls::build_loopback_http_client(None).unwrap(),
            server.uri(),
            Zeroizing::new("0123456789abcdef0123456789abcdef01234567".to_owned()),
            HashMap::new(),
        );
        let caps = client.negotiate_capabilities().await.unwrap();
        assert_eq!(caps.api_version, 10);
        assert!(
            caps.server_version
                .unwrap()
                .supports_inline_post_document_custom_fields()
        );

        let mirror = client.mirror_taxonomy().await.unwrap();
        let matched = mirror.match_offline(
            "ACME INVOICE TAX RECEIPT",
            &["UnmatchedAISuggestion".to_owned()],
        );
        assert_eq!(matched.tag_ids, vec![7]);
        assert_eq!(
            matched.unmatched_ai_suggestions,
            vec!["UnmatchedAISuggestion"]
        );
        assert_eq!(
            mirror.resolve_select_option_id(11, "medical").as_deref(),
            Some("01J9OPTID")
        );

        // Unapproved AI suggestion MUST NOT call POST /api/tags/
        assert!(matches!(
            client
                .create_tag_if_allowed("UnmatchedAISuggestion", false)
                .await,
            Err(PaperlessError::TagCreationForbidden(_))
        ));
        // System tag macrodoc:ocr-review-needed IS permitted
        let sys_tag = client
            .create_tag_if_allowed(OCR_REVIEW_NEEDED_TAG, false)
            .await
            .unwrap();
        assert_eq!(sys_tag.id, 99);
    }

    #[tokio::test]
    async fn api_v10_inline_custom_fields_upload_and_uncertain_recovery() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/api/"))
            .and(header("Accept", "application/json; version=10"))
            .respond_with(
                ResponseTemplate::new(200)
                    .insert_header("X-Api-Version", "10")
                    .insert_header("X-Version", "2.19.0")
                    .set_body_json(serde_json::json!({})),
            )
            .mount(&server)
            .await;

        let mut client = PaperlessClient::new(
            crate::transport_tls::build_loopback_http_client(None).unwrap(),
            server.uri(),
            Zeroizing::new("0123456789abcdef0123456789abcdef01234567".to_owned()),
            HashMap::new(),
        );
        client.negotiate_capabilities().await.unwrap();

        // 4. Chunked multipart upload with inline custom_fields (`>= 2.19.0`)
        let pdf_data = b"%PDF-1.7\nhello-paperless-v10".repeat(4000);
        let pdf_sha = pdf_sha256_hex(&pdf_data);
        Mock::given(method("POST"))
            .and(path("/api/documents/post_document/"))
            .respond_with(ResponseTemplate::new(200).set_body_string("\"task-uuid-v10-1\""))
            .mount(&server)
            .await;

        let task_uuid = client
            .post_document_chunked(
                Cursor::new(pdf_data.clone()),
                pdf_data.len() as u64,
                &PostDocumentMetadata {
                    title: "Acme Tax".to_owned(),
                    deterministic_filename: "2026-12-11_acme_12345678.pdf".to_owned(),
                    created_iso_date: "2026-12-11".to_owned(),
                    correspondent_id: None,
                    document_type_id: None,
                    storage_path_id: None,
                    archive_serial_number: None,
                    tag_ids: vec![7],
                    custom_fields: vec![CustomFieldValue {
                        field_id: 11,
                        value: serde_json::json!("01J9OPTID"),
                    }],
                },
            )
            .await
            .unwrap();
        assert_eq!(task_uuid, "task-uuid-v10-1");

        // 5. Stage 1 upload_uncertain task adoption by task_file_name
        Mock::given(method("GET"))
            .and(path("/api/tasks/"))
            .and(query_param("task_type", "consume_file"))
            .and(query_param("acknowledged", "false"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "count": 1,
                "results": [{
                    "id": 501,
                    "task_id": "task-uuid-v10-1",
                    "task_file_name": "2026-12-11_acme_12345678.pdf",
                    "task_type": "consume_file",
                    "status": "success",
                    "result_data": {"document_id": 418, "duplicate_of": null, "error_message": null},
                    "related_document_ids": [418]
                }]
            })))
            .mount(&server)
            .await;

        let adopted = client
            .adopt_uncertain("2026-12-11_acme_12345678.pdf")
            .await
            .unwrap()
            .expect("adopted");
        assert_eq!(adopted.pk_id, 501);

        // 6. v10 paginated lowercase task poll + integer PK acknowledge
        Mock::given(method("GET"))
            .and(path("/api/tasks/"))
            .and(query_param("task_id", "task-uuid-v10-1"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "count": 1,
                "results": [{
                    "id": 501,
                    "task_id": "task-uuid-v10-1",
                    "task_file_name": "2026-12-11_acme_12345678.pdf",
                    "task_type": "consume_file",
                    "status": "success",
                    "result_data": {"document_id": 418, "duplicate_of": null, "error_message": null},
                    "related_document_ids": [418]
                }]
            })))
            .mount(&server)
            .await;

        Mock::given(method("POST"))
            .and(path("/api/tasks/acknowledge/"))
            .respond_with(
                ResponseTemplate::new(200).set_body_json(serde_json::json!({"result": 1})),
            )
            .expect(1)
            .mount(&server)
            .await;

        let out = client
            .reconcile_task(&task_uuid, &pdf_sha, &[])
            .await
            .unwrap();
        assert_eq!(
            out,
            ReconcileOutcome::Succeeded {
                task_pk_id: 501,
                document_id: 418
            }
        );
    }

    #[tokio::test]
    async fn api_v9_stepdown_post_consume_patch_and_trashed_duplicate_handling() {
        let server = MockServer::start().await;

        // v10 returns 406 -> step down to v9 (< 2.19.0)
        Mock::given(method("GET"))
            .and(path("/api/"))
            .and(header("Accept", "application/json; version=10"))
            .respond_with(ResponseTemplate::new(406))
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/api/"))
            .and(header("Accept", "application/json; version=9"))
            .respond_with(
                ResponseTemplate::new(200)
                    .insert_header("X-Api-Version", "9")
                    .insert_header("X-Version", "2.18.4")
                    .set_body_json(serde_json::json!({})),
            )
            .mount(&server)
            .await;

        let mut client = PaperlessClient::new(
            crate::transport_tls::build_loopback_http_client(None).unwrap(),
            server.uri(),
            Zeroizing::new("tok".to_owned()),
            HashMap::new(),
        );
        let caps = client.negotiate_capabilities().await.unwrap();
        assert_eq!(caps.api_version, 9);
        assert!(
            !caps
                .server_version
                .unwrap()
                .supports_inline_post_document_custom_fields()
        );

        // v9 uppercase SUCCESS + Path B PATCH /api/documents/77/
        Mock::given(method("GET"))
            .and(path("/api/tasks/"))
            .and(query_param("task_id", "t-v9-ok"))
            .respond_with(
                ResponseTemplate::new(200).set_body_json(serde_json::json!([{
                    "id": 88,
                    "task_id": "t-v9-ok",
                    "task_file_name": "doc.pdf",
                    "task_name": "consume_file",
                    "status": "SUCCESS",
                    "result": "Success. New document id 77 created",
                    "related_document": "77"
                }])),
            )
            .mount(&server)
            .await;
        Mock::given(method("POST"))
            .and(path("/api/tasks/acknowledge/"))
            .respond_with(ResponseTemplate::new(200))
            .mount(&server)
            .await;
        Mock::given(method("PATCH"))
            .and(path("/api/documents/77/"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({"id": 77})))
            .expect(1)
            .mount(&server)
            .await;

        let res = client
            .reconcile_task(
                "t-v9-ok",
                "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
                &[CustomFieldValue {
                    field_id: 5,
                    value: serde_json::json!("INV-2026-0091"),
                }],
            )
            .await
            .unwrap();
        assert_eq!(
            res,
            ReconcileOutcome::Succeeded {
                task_pk_id: 88,
                document_id: 77
            }
        );

        // Trashed duplicate (`deleted_at != null`) MUST transition to terminal_action_required
        Mock::given(method("GET"))
            .and(path("/api/tasks/"))
            .and(query_param("task_id", "t-v9-dup-trash"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!([{
                "id": 89,
                "task_id": "t-v9-dup-trash",
                "task_file_name": "dup.pdf",
                "task_name": "consume_file",
                "status": "FAILURE",
                "result": "ConsumerError: dup.pdf: Not consuming dup.pdf: It is a duplicate of Doc (#418)",
                "related_document": null
            }])))
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/api/documents/418/"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "id": 418,
                "checksum": "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb",
                "deleted_at": "2026-12-10T10:00:00Z"
            })))
            .mount(&server)
            .await;

        let trash_res = client
            .reconcile_task(
                "t-v9-dup-trash",
                "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb",
                &[],
            )
            .await
            .unwrap();
        assert!(matches!(
            trash_res,
            ReconcileOutcome::TerminalActionRequired { .. }
        ));
    }
}
