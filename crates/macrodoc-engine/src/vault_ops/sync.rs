// SPDX-License-Identifier: MPL-2.0

//! Unified AFU outbox flush loop, `Paperless-ngx` v10/v9 job delivery, and user-approved
//! Paperless tag creation.

use std::collections::{HashMap, HashSet};
use std::io::Cursor;
use std::path::Path;
use std::time::Duration;

use futures_util::StreamExt;
use zeroize::Zeroizing;

use crate::sync_paperless::{
    PaperlessClient, PaperlessError, PostDocumentMetadata, ReconcileOutcome,
};
use crate::{
    NetworkCondition, OCR_PENDING_TAG, OCR_REVIEW_NEEDED_TAG, OutboxJobState, OutboxManager,
    OutboxSyncMeta, SyncJobRecord, TargetKind, compute_full_jitter_backoff_secs,
    parse_retry_after_secs,
};

use super::git_delivery::{deliver_git_http_job, reject_unsupported_git_transport};
use super::target_config::{
    JobDeliveryOutcome, SyncTargetConfig, parse_target_configs, run_on_dedicated_tokio,
};
use super::{FlushSummary, VaultOpError, now_unix_ms, now_unix_secs, utc_date_iso};

async fn resolve_paperless_tag_ids(
    client: &PaperlessClient,
    cfg: &SyncTargetConfig,
    meta: Option<&OutboxSyncMeta>,
) -> Vec<i64> {
    let mut tag_ids = cfg.tag_ids.clone();
    let Some(meta) = meta else {
        return tag_ids;
    };
    let mut non_system_tags = Vec::new();
    for raw_tag in &meta.tags {
        let tag = raw_tag.trim();
        if tag.is_empty() {
            continue;
        }
        if tag == OCR_REVIEW_NEEDED_TAG || tag == OCR_PENDING_TAG {
            if let Ok(item) = client.create_tag_if_allowed(tag, false).await
                && !tag_ids.contains(&item.id)
            {
                tag_ids.push(item.id);
            }
        } else {
            non_system_tags.push(tag);
        }
    }
    if !non_system_tags.is_empty()
        && let Ok(mirror) = client.mirror_taxonomy().await
    {
        for tag in non_system_tags {
            if let Some(existing) = mirror
                .tags
                .iter()
                .find(|t| t.name.eq_ignore_ascii_case(tag))
                && !tag_ids.contains(&existing.id)
            {
                tag_ids.push(existing.id);
            }
        }
    }
    tag_ids
}

async fn deliver_paperless_job(
    cfg: &SyncTargetConfig,
    job_state: OutboxJobState,
    deterministic_filename: &str,
    pdf_sha256: &str,
    sync_meta: Option<OutboxSyncMeta>,
    payload: Vec<u8>,
) -> JobDeliveryOutcome {
    let http = match cfg.build_http_client(&cfg.base_url) {
        Ok(c) => c,
        Err(e) => {
            return JobDeliveryOutcome::Terminal {
                code: "TLS_OR_SSRF_REJECTED",
                detail: e.to_string(),
            };
        }
    };
    let mut client = PaperlessClient::new(
        http,
        &cfg.base_url,
        Zeroizing::new(cfg.auth_token.clone()),
        HashMap::new(),
    );
    if let Err(e) = client.negotiate_capabilities().await {
        return classify_paperless_error(e);
    }

    let task_uuid = if job_state == OutboxJobState::UploadUncertain {
        match client.adopt_uncertain(deterministic_filename).await {
            Ok(Some(adopted)) => adopted.task_uuid,
            Ok(None) => {
                match upload_paperless_payload(
                    &client,
                    cfg,
                    deterministic_filename,
                    sync_meta.as_ref(),
                    payload,
                )
                .await
                {
                    Ok(t) => t,
                    Err(e) => return classify_paperless_error(e),
                }
            }
            Err(e) => return classify_paperless_error(e),
        }
    } else {
        match upload_paperless_payload(
            &client,
            cfg,
            deterministic_filename,
            sync_meta.as_ref(),
            payload,
        )
        .await
        {
            Ok(t) => t,
            Err(e) => return classify_paperless_error(e),
        }
    };

    for _ in 0..10 {
        match client.reconcile_task(&task_uuid, pdf_sha256, &[]).await {
            Ok(ReconcileOutcome::Succeeded { document_id, .. }) => {
                return JobDeliveryOutcome::Succeeded {
                    remote_ref: format!("doc:{document_id}"),
                };
            }
            Ok(ReconcileOutcome::Pending) => {
                tokio::time::sleep(Duration::from_millis(200)).await;
            }
            Ok(ReconcileOutcome::NeedsPostConsumePatch { document_id, .. }) => {
                return JobDeliveryOutcome::Succeeded {
                    remote_ref: format!("doc:{document_id}"),
                };
            }
            Ok(ReconcileOutcome::TerminalActionRequired { reason }) => {
                return JobDeliveryOutcome::Terminal {
                    code: "PAPERLESS_TERMINAL",
                    detail: reason,
                };
            }
            Ok(ReconcileOutcome::RetryableError { reason }) => {
                return JobDeliveryOutcome::Deferred {
                    retry_after_secs: None,
                    code: "PAPERLESS_RETRYABLE",
                    detail: reason,
                };
            }
            Err(e) => return classify_paperless_error(e),
        }
    }

    JobDeliveryOutcome::PendingAck { task_id: task_uuid }
}

async fn upload_paperless_payload(
    client: &PaperlessClient,
    cfg: &SyncTargetConfig,
    deterministic_filename: &str,
    sync_meta: Option<&OutboxSyncMeta>,
    payload: Vec<u8>,
) -> Result<String, PaperlessError> {
    let len = payload.len() as u64;
    let title = sync_meta
        .map(|m| m.title.as_str())
        .filter(|t| !t.trim().is_empty())
        .map(str::to_owned)
        .or_else(|| cfg.title.clone())
        .unwrap_or_else(|| deterministic_filename.to_owned());
    let created = sync_meta
        .map(|m| m.doc_date.as_str())
        .filter(|d| !d.trim().is_empty())
        .map(str::to_owned)
        .or_else(|| cfg.doc_date_iso.clone())
        .unwrap_or_else(|| utc_date_iso(now_unix_secs()));
    let tag_ids = resolve_paperless_tag_ids(client, cfg, sync_meta).await;
    client
        .post_document_chunked(
            Cursor::new(payload),
            len,
            &PostDocumentMetadata {
                title,
                deterministic_filename: deterministic_filename.to_owned(),
                created_iso_date: created,
                correspondent_id: cfg.correspondent_id,
                document_type_id: cfg.document_type_id,
                storage_path_id: cfg.storage_path_id,
                archive_serial_number: None,
                tag_ids,
                custom_fields: vec![],
            },
        )
        .await
}

pub(super) fn classify_paperless_error(err: PaperlessError) -> JobDeliveryOutcome {
    match err {
        PaperlessError::HttpStatus {
            status,
            body,
            retry_after,
        } => {
            if status == 429 || status >= 500 {
                let retry_after_secs = retry_after
                    .as_deref()
                    .and_then(|hdr| parse_retry_after_secs(hdr, now_unix_secs()));
                JobDeliveryOutcome::Deferred {
                    retry_after_secs,
                    code: "PAPERLESS_HTTP_TRANSIENT",
                    detail: format!("HTTP {status}: {body}"),
                }
            } else {
                JobDeliveryOutcome::Terminal {
                    code: "PAPERLESS_HTTP_TERMINAL",
                    detail: format!("HTTP {status}: {body}"),
                }
            }
        }
        PaperlessError::Reqwest(e) => JobDeliveryOutcome::Deferred {
            retry_after_secs: None,
            code: "NETWORK_ERROR",
            detail: e.to_string(),
        },
        other => JobDeliveryOutcome::Terminal {
            code: "PAPERLESS_ERROR",
            detail: other.to_string(),
        },
    }
}

pub(super) fn apply_outbox_delivery_outcome(
    mgr: &mut OutboxManager,
    job: &SyncJobRecord,
    outcome: JobDeliveryOutcome,
    summary: &mut FlushSummary,
) -> Result<(), VaultOpError> {
    // Deleting a document during its upload cancels the job. The other jobs must still run.
    if matches!(mgr.get_job(&job.job_id), Ok(j) if j.state == OutboxJobState::Cancelled) {
        return Ok(());
    }
    let done_ms = now_unix_ms();
    match outcome {
        JobDeliveryOutcome::Succeeded { remote_ref } => {
            mgr.mark_acknowledged_and_shred(&job.job_id, &remote_ref, done_ms)
                .map_err(|e| VaultOpError::Unavailable(format!("shred & ack failed: {e}")))?;
            summary.succeeded_count += 1;
        }
        JobDeliveryOutcome::PendingAck { task_id } => {
            mgr.set_remote_refs(&job.job_id, Some(&task_id), None, done_ms)
                .ok();
            mgr.transition_state(
                &job.job_id,
                OutboxJobState::AwaitingRemoteAck,
                None,
                None,
                done_ms,
                done_ms + 5_000,
            )
            .ok();
            summary.deferred_count += 1;
        }
        JobDeliveryOutcome::Deferred {
            retry_after_secs,
            code,
            detail,
        } => {
            let backoff = compute_full_jitter_backoff_secs(job.attempt_count, retry_after_secs);
            mgr.transition_state(
                &job.job_id,
                OutboxJobState::RetryableWait,
                Some(code),
                Some(&detail),
                done_ms,
                done_ms + (backoff as i64) * 1000,
            )
            .ok();
            summary.deferred_count += 1;
        }
        JobDeliveryOutcome::Terminal { code, detail } => {
            mgr.transition_state(
                &job.job_id,
                OutboxJobState::TerminalActionRequired,
                Some(code),
                Some(&detail),
                done_ms,
                0,
            )
            .ok();
            summary.failed_count += 1;
        }
    }
    Ok(())
}

fn unseal_outbox_job_payload(
    mgr: &mut OutboxManager,
    kek_outbox: &[u8; 32],
    job_id: &str,
    now_ms: i64,
) -> Option<Vec<u8>> {
    let stream = match mgr.open_sealed_chunk_stream(kek_outbox, job_id, now_ms) {
        Ok(s) => s,
        Err(e) => {
            mgr.transition_state(
                job_id,
                OutboxJobState::TerminalActionRequired,
                Some("UNSEAL_FAILED"),
                Some(&e.to_string()),
                now_ms,
                0,
            )
            .ok();
            return None;
        }
    };
    let decrypt_res = run_on_dedicated_tokio(async move {
        let mut s = std::pin::pin!(stream);
        let mut out = Vec::new();
        while let Some(chunk) = s.next().await {
            let c = chunk
                .map_err(|e| VaultOpError::Unavailable(format!("chunk decrypt error: {e}")))?;
            out.extend_from_slice(&c);
        }
        Ok(out)
    });
    match decrypt_res {
        Ok(bytes) => Some(bytes),
        Err(e) => {
            mgr.transition_state(
                job_id,
                OutboxJobState::TerminalActionRequired,
                Some("DECRYPT_STREAM_FAILED"),
                Some(&e.to_string()),
                now_ms,
                0,
            )
            .ok();
            None
        }
    }
}

pub fn flush_outbox(
    _vault_root: &Path,
    outbox_root: &Path,
    kek_outbox: &[u8; 32],
    target_configs_json: &str,
    connected: bool,
    unmetered_wifi: bool,
    is_tun0_vpn: bool,
) -> Result<FlushSummary, VaultOpError> {
    let configs = parse_target_configs(target_configs_json)?;
    let net = NetworkCondition {
        connected,
        unmetered: unmetered_wifi,
        under_vpn_tun0: is_tun0_vpn,
    };
    let staged_ingress = outbox_root.join("staged_ingress");
    let mut mgr = OutboxManager::open(
        outbox_root,
        &staged_ingress,
        "com.sealambda.macrodoc.outbox.kek.v1",
        kek_outbox,
    )
    .map_err(|e| VaultOpError::Unavailable(format!("open outbox: {e}")))?;

    let mut summary = FlushSummary {
        attempted_count: 0,
        succeeded_count: 0,
        deferred_count: 0,
        failed_count: 0,
    };
    let mut seen_jobs = HashSet::new();

    loop {
        let now_ms = now_unix_ms();
        let Some(job) = mgr
            .next_eligible_job(net, now_ms)
            .map_err(|e| VaultOpError::Unavailable(format!("query outbox: {e}")))?
        else {
            break;
        };
        if !seen_jobs.insert(job.job_id.clone()) {
            break;
        }
        summary.attempted_count += 1;

        let Some(cfg) = configs.get(&job.target_id).cloned() else {
            mgr.transition_state(
                &job.job_id,
                OutboxJobState::TerminalActionRequired,
                Some("MISSING_TARGET_CONFIG"),
                Some(&format!("No target configuration for '{}'", job.target_id)),
                now_ms,
                0,
            )
            .ok();
            summary.failed_count += 1;
            continue;
        };

        if matches!(
            job.state,
            OutboxJobState::ReadyForSync | OutboxJobState::RetryableWait
        ) {
            mgr.transition_state(
                &job.job_id,
                OutboxJobState::Uploading,
                None,
                None,
                now_ms,
                0,
            )
            .map_err(|e| VaultOpError::Unavailable(format!("transition uploading: {e}")))?;
        }

        let sync_meta = mgr
            .open_sealed_job_meta(kek_outbox, &job.job_id, now_ms)
            .ok()
            .flatten();
        let Some(payload) = unseal_outbox_job_payload(&mut mgr, kek_outbox, &job.job_id, now_ms)
        else {
            summary.failed_count += 1;
            continue;
        };
        mgr.record_wire_bytes_sent(&job.job_id, payload.len() as u64, now_ms)
            .ok();

        let job_state = job.state;
        let det_name = job.deterministic_filename.clone();
        let pdf_sha = job.pdf_sha256.clone();
        let outbox_clone = outbox_root.to_path_buf();
        let kek_copy = *kek_outbox;

        let outcome = run_on_dedicated_tokio(async move {
            let res = match job.target_kind {
                TargetKind::PaperlessNgx => {
                    deliver_paperless_job(&cfg, job_state, &det_name, &pdf_sha, sync_meta, payload)
                        .await
                }
                TargetKind::GitInbox => {
                    if let Some(rejection) = reject_unsupported_git_transport(&cfg) {
                        rejection
                    } else {
                        deliver_git_http_job(&outbox_clone, &kek_copy, &cfg, &det_name, payload)
                            .await
                    }
                }
            };
            Ok(res)
        })?;
        apply_outbox_delivery_outcome(&mut mgr, &job, outcome, &mut summary)?;
    }

    Ok(summary)
}

pub fn create_paperless_tag_approved(
    target_config_json: &str,
    tag_name: &str,
) -> Result<i64, VaultOpError> {
    let trimmed_tag = tag_name.trim().to_owned();
    if trimmed_tag.is_empty() {
        return Err(VaultOpError::InvalidConfig(
            "tag_name must be non-empty".to_owned(),
        ));
    }
    let configs = parse_target_configs(target_config_json)?;
    let cfg = configs
        .into_values()
        .next()
        .ok_or_else(|| VaultOpError::InvalidConfig("missing target config".to_owned()))?;
    let http = cfg.build_http_client(&cfg.base_url)?;

    run_on_dedicated_tokio(async move {
        let mut client = PaperlessClient::new(
            http,
            &cfg.base_url,
            Zeroizing::new(cfg.auth_token),
            HashMap::new(),
        );
        client
            .negotiate_capabilities()
            .await
            .map_err(|e| VaultOpError::Unavailable(format!("Paperless negotiate: {e}")))?;
        let item = client
            .create_tag_if_allowed(&trimmed_tag, true)
            .await
            .map_err(|e| VaultOpError::Unavailable(format!("Paperless create tag: {e}")))?;
        Ok(item.id)
    })
}
