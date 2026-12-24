// SPDX-License-Identifier: MPL-2.0

//! Atomic local-first batch commit into encrypted `MDOCSTR2` CAS + SQLCipher (`batch_uuid`-idempotent),
//! optional outbox sync enqueueing (decoupled via frozen `sync_filename_stem`), vault data-plane
//! PDF/preview reads (with `3u -> 2u` scrubbing of PDFs that Macrodoc made), and off-UI orphan GC.

use std::collections::HashSet;
use std::fs::OpenOptions;
use std::io::Write;
use std::path::Path;
use std::time::{Duration, SystemTime};

use macrodoc_imaging::{DocUlid, ExtractionStatus, Sha256Digest, sanitize_git_relpath};
use macrodoc_ml::grounded_validators::NormalizedFieldValue;
use macrodoc_vault::rusqlite::{OptionalExtension, ToSql, params};
use macrodoc_vault::{
    ArtifactKind, CasStore, DocumentOrigin, NewBarcodeRecord, NewDocumentRecord, NewExtractedField,
    NewPageRecord, insert_document_aligned, open_sqlcipher_connection, open_vault_db,
};
use sha2::{Digest, Sha256};
use zeroize::Zeroizing;

use crate::page_pipeline::PipelineOutput;
use crate::pdf_scrub::{PdfScrubMode, scrub_macrodoc_pdf_to_2u};
use crate::sync_git::InboxLayoutConfig;
use crate::{EnqueueOutboxRequest, OutboxManager, OutboxSyncMeta, SyncJobRecord, TargetKind};

use super::{CommitSummary, SweepSummary, VaultOpError, now_unix_ms, slugify_title, utc_date_iso};

#[derive(Debug, Clone)]
pub struct SaveSyncTarget {
    pub target_id: String,
    pub target_kind: TargetKind,
}

pub struct SaveBatchArgs<'a> {
    pub vault_root: &'a Path,
    pub outbox_root: Option<&'a Path>,
    pub k_db: &'a [u8; 32],
    pub k_cas: &'a [u8; 32],
    pub kek_outbox: Option<&'a [u8; 32]>,
    pub batch_uuid: &'a str,
    pub title: &'a str,
    /// Empty string auto-selects the unique verified receipt/invoice date or falls back to today.
    pub doc_date_iso: &'a str,
    pub sync_target: Option<SaveSyncTarget>,
    pub origin: DocumentOrigin,
}

fn compute_deterministic_filename(
    target_kind: TargetKind,
    stem_date: &str,
    stem_slug: &str,
    pdf_sha256: &Sha256Digest,
) -> Result<String, VaultOpError> {
    match target_kind {
        TargetKind::GitInbox => InboxLayoutConfig::default()
            .deterministic_pdf_relpath(stem_date, stem_slug, pdf_sha256)
            .map_err(|e| VaultOpError::InvalidIdentifier(e.to_string())),
        TargetKind::PaperlessNgx => sanitize_git_relpath(&format!(
            "{stem_date}_{stem_slug}_{}.pdf",
            pdf_sha256.short_prefix_8()
        ))
        .map_err(|e| VaultOpError::InvalidIdentifier(e.to_string())),
    }
}

fn split_frozen_stem(
    stem: Option<&str>,
    fallback_date: &str,
    fallback_slug: &str,
) -> (String, String) {
    if let Some(raw) = stem
        && raw.len() > 11
        && raw.as_bytes()[4] == b'-'
        && raw.as_bytes()[7] == b'-'
        && raw.as_bytes()[10] == b'_'
    {
        return (raw[..10].to_owned(), raw[11..].to_owned());
    }
    (fallback_date.to_owned(), fallback_slug.to_owned())
}

fn validate_batch_uuid(batch_uuid: &str) -> Result<String, VaultOpError> {
    let trimmed = batch_uuid.trim();
    if trimmed.is_empty()
        || trimmed.len() > 128
        || trimmed.contains('/')
        || trimmed.contains('\\')
        || trimmed.bytes().any(|b| b <= 0x1f || b == 0x7f)
    {
        return Err(VaultOpError::InvalidIdentifier(
            "batch_uuid must be a clean non-empty identifier".to_owned(),
        ));
    }
    Ok(trimmed.to_owned())
}

fn normalize_doc_date(raw: &str) -> Result<String, VaultOpError> {
    let s = raw.trim();
    let parts: Vec<&str> = s.split('-').collect();
    if parts.len() != 3
        || parts[0].len() != 4
        || parts[1].len() != 2
        || parts[2].len() != 2
        || !parts.iter().all(|p| p.bytes().all(|b| b.is_ascii_digit()))
    {
        return Err(VaultOpError::InvalidConfig(format!(
            "doc_date_iso must be YYYY-MM-DD, got '{s}'"
        )));
    }
    Ok(s.to_owned())
}

fn resolve_default_doc_date(
    raw: &str,
    out: &PipelineOutput,
    now_ms: i64,
) -> Result<String, VaultOpError> {
    if !raw.trim().is_empty() {
        return normalize_doc_date(raw);
    }
    let mut verified_dates: HashSet<&str> = HashSet::new();
    for ext in &out.extractions {
        if ext.status == ExtractionStatus::Verified
            && let Some(NormalizedFieldValue::IsoDate { value }) = ext.normalized_value.as_ref()
            && matches!(ext.field.as_str(), "invoice_date" | "receipt_date" | "date")
        {
            verified_dates.insert(value.as_str());
        }
    }
    if verified_dates.len() == 1
        && let Some(only) = verified_dates.into_iter().next()
        && let Ok(valid) = normalize_doc_date(only)
    {
        return Ok(valid);
    }
    Ok(utc_date_iso(now_ms / 1000))
}

struct ExistingBatchRow {
    doc_id: String,
    pdf_sha256: String,
    title: String,
    doc_date: String,
    slug: String,
    sync_filename_stem: Option<String>,
}

fn recover_existing_batch(
    conn: &macrodoc_vault::rusqlite::Connection,
    cas: &CasStore,
    args: &SaveBatchArgs<'_>,
    existing: ExistingBatchRow,
) -> Result<CommitSummary, VaultOpError> {
    let pdf_digest = Sha256Digest::from_hex(&existing.pdf_sha256)
        .map_err(|e| VaultOpError::Unavailable(format!("corrupt pdf_sha256: {e}")))?;
    let plaintext_bytes: i64 = conn
        .query_row(
            "SELECT COALESCE(plaintext_bytes, 0) FROM cas_blobs WHERE sha256 = ?1 LIMIT 1",
            [&existing.pdf_sha256],
            |r| r.get(0),
        )
        .unwrap_or(0);

    let (job_id, deterministic_filename) = if let Some(ref target) = args.sync_target {
        let outbox_root = args.outbox_root.ok_or_else(|| {
            VaultOpError::InvalidConfig("outbox_root required when sync_target is set".to_owned())
        })?;
        let kek_outbox = args
            .kek_outbox
            .ok_or_else(|| VaultOpError::Unavailable("outbox key not registered".to_owned()))?;
        let (stem_date, stem_slug) = split_frozen_stem(
            existing.sync_filename_stem.as_deref(),
            &existing.doc_date,
            &existing.slug,
        );
        let det_name = compute_deterministic_filename(
            target.target_kind,
            &stem_date,
            &stem_slug,
            &pdf_digest,
        )?;
        let staged_ingress = outbox_root.join("staged_ingress");
        let mut mgr = OutboxManager::open(
            outbox_root,
            &staged_ingress,
            "com.sealambda.macrodoc.outbox.kek.v1",
            kek_outbox,
        )
        .map_err(|e| VaultOpError::Unavailable(format!("open outbox: {e}")))?;
        let existing_job_id: Option<String> = {
            let ob_conn = open_sqlcipher_connection(&outbox_root.join("outbox.sqlite"), kek_outbox)
                .map_err(|e| VaultOpError::Unavailable(format!("open outbox db: {e}")))?;
            ob_conn
                .query_row(
                    "SELECT job_id FROM sync_jobs WHERE doc_id = ?1 AND target_id = ?2 LIMIT 1",
                    params![existing.doc_id, target.target_id.trim()],
                    |r| r.get(0),
                )
                .optional()
                .map_err(|e| VaultOpError::Unavailable(format!("query outbox retry: {e}")))?
        };
        let jid = if let Some(jid) = existing_job_id {
            jid
        } else {
            let pdf_bytes = cas
                .read_blob(conn, args.k_cas, &pdf_digest)
                .map_err(|e| VaultOpError::Unavailable(format!("CAS read for retry: {e}")))?;
            let existing_tags = query_doc_tags(conn, &existing.doc_id)?;
            let sync_meta = OutboxSyncMeta {
                title: existing.title,
                doc_date: existing.doc_date,
                tags: existing_tags,
            };
            let canonical_meta_sha256 = Sha256Digest(
                Sha256::digest(
                    format!(
                        "{}|{}|{}|{}",
                        existing.doc_id, sync_meta.title, sync_meta.doc_date, target.target_id
                    )
                    .as_bytes(),
                )
                .into(),
            );
            let job = mgr
                .enqueue_and_preseal(
                    kek_outbox,
                    EnqueueOutboxRequest {
                        doc_id: &existing.doc_id,
                        target_id: target.target_id.trim(),
                        target_kind: target.target_kind,
                        canonical_meta_sha256: &canonical_meta_sha256,
                        deterministic_filename: &det_name,
                        payload_plaintext: &pdf_bytes,
                        sync_meta: Some(&sync_meta),
                        now_ms: now_unix_ms(),
                    },
                )
                .map_err(|e| VaultOpError::Unavailable(format!("outbox enqueue retry: {e}")))?;
            job.job_id
        };
        (Some(jid), Some(det_name))
    } else {
        (None, None)
    };

    Ok(CommitSummary {
        doc_id: existing.doc_id,
        pdf_sha256: existing.pdf_sha256,
        job_id,
        deterministic_filename,
        plaintext_bytes: plaintext_bytes.max(0) as u64,
        staging_wiped: true,
    })
}

fn query_doc_tags(
    conn: &macrodoc_vault::rusqlite::Connection,
    doc_id: &str,
) -> Result<Vec<String>, VaultOpError> {
    let mut stmt = conn
        .prepare("SELECT tag FROM document_tags WHERE doc_id = ?1 ORDER BY tag ASC")
        .map_err(|e| VaultOpError::Unavailable(format!("query doc tags: {e}")))?;
    stmt.query_map(params![doc_id], |r| r.get::<_, String>(0))
        .map_err(|e| VaultOpError::Unavailable(format!("map doc tags: {e}")))?
        .collect::<Result<Vec<_>, _>>()
        .map_err(|e| VaultOpError::Unavailable(format!("collect doc tags: {e}")))
}

fn build_batch_page_records(
    conn: &mut macrodoc_vault::rusqlite::Connection,
    cas: &CasStore,
    k_cas: &[u8; 32],
    doc_id: &str,
    out: &PipelineOutput,
    previews: &[Vec<u8>],
    now_ms: i64,
) -> Result<Vec<NewPageRecord>, VaultOpError> {
    let num_pages = previews.len().max(out.page_ocr_texts.len()).max(1);
    let mut page_records = Vec::with_capacity(num_pages);
    for idx in 0..num_pages {
        let preview_sha256 = if let Some(preview_webp) = previews.get(idx) {
            let preview_commit = cas
                .commit_bytes(
                    conn,
                    k_cas,
                    ArtifactKind::PagePreviewWebp,
                    preview_webp,
                    now_ms,
                )
                .map_err(|e| VaultOpError::Unavailable(format!("CAS commit preview: {e}")))?;
            Some(preview_commit.sha256.to_hex())
        } else {
            None
        };
        let page_tokens = out.page_ocr_tokens.get(idx).cloned().unwrap_or_default();
        let page_text = out.page_ocr_texts.get(idx).cloned().unwrap_or_default();
        let ocr_json = serde_json::to_vec(&serde_json::json!({
            "doc_id": doc_id,
            "page_num": idx + 1,
            "ocr_pending": out.ocr_pending,
            "tokens": page_tokens,
        }))
        .map_err(|e| VaultOpError::Unavailable(format!("serialize ocr json: {e}")))?;
        let ocr_commit = cas
            .commit_bytes(conn, k_cas, ArtifactKind::OcrTokensJson, &ocr_json, now_ms)
            .map_err(|e| VaultOpError::Unavailable(format!("CAS commit ocr json: {e}")))?;
        page_records.push(NewPageRecord {
            page_num: (idx as i64) + 1,
            preview_sha256,
            ocr_json_sha256: ocr_commit.sha256.to_hex(),
            ocr_plain_text: page_text,
        });
    }
    Ok(page_records)
}

pub(crate) fn collect_extracted_fields_and_barcodes(
    out: &PipelineOutput,
) -> (Vec<NewExtractedField>, Vec<NewBarcodeRecord>) {
    let mut fields = Vec::with_capacity(out.extractions.len());
    for ext in &out.extractions {
        let (currency_code, amount_minor_units, decimal_scale, norm_date, norm_code) =
            match ext.normalized_value.as_ref() {
                Some(NormalizedFieldValue::Money {
                    amount_minor_units,
                    decimal_scale,
                    currency,
                }) => (
                    Some(currency.clone()),
                    Some(*amount_minor_units),
                    Some(i64::from(*decimal_scale)),
                    None,
                    None,
                ),
                Some(NormalizedFieldValue::IsoDate { value: d }) => {
                    (None, None, None, Some(d.clone()), None)
                }
                Some(NormalizedFieldValue::Identifier { value: id }) => {
                    (None, None, None, None, Some(id.clone()))
                }
                None => (None, None, None, None, None),
            };
        fields.push(NewExtractedField {
            field_kind: ext.field.clone(),
            currency_code,
            amount_minor_units,
            decimal_scale,
            norm_date,
            norm_code,
            page_num: (ext.page_index as i64) + 1,
            ocr_token_start: ext.token_span.map(|s| s[0] as i64).unwrap_or(-1),
            ocr_token_end: ext.token_span.map(|s| s[1] as i64).unwrap_or(-1),
            verbatim_ocr_span: ext.verbatim_ocr_text.clone(),
            validator_passed: ext.validator_proof.clone(),
            status: ext.status,
        });
    }

    let mut barcodes = Vec::new();
    for (idx, maybe_bc) in out.decoded_barcodes.iter().enumerate() {
        if let Some(bc) = maybe_bc {
            barcodes.push(NewBarcodeRecord {
                page_num: (idx as i64) + 1,
                symbology: bc.symbology.clone(),
                raw_payload: bc.raw_payload.clone(),
                norm_payload: bc.raw_payload.trim().to_owned(),
                has_mandatory_checksum: bc.has_mandatory_checksum,
                parity_verified: bc.parity_verified,
                raw_bytes: bc.raw_bytes.clone(),
            });
        }
    }
    (fields, barcodes)
}

struct OutboxEnqueueParams<'a> {
    outbox_root: &'a Path,
    kek_outbox: &'a [u8; 32],
    target: &'a SaveSyncTarget,
    doc_id: &'a str,
    sync_meta: &'a OutboxSyncMeta,
    deterministic_filename: &'a str,
    pdf_bytes: &'a [u8],
    now_ms: i64,
}

fn enqueue_pdf_to_outbox(p: OutboxEnqueueParams<'_>) -> Result<SyncJobRecord, VaultOpError> {
    let staged_ingress = p.outbox_root.join("staged_ingress");
    let mut mgr = OutboxManager::open(
        p.outbox_root,
        &staged_ingress,
        "com.sealambda.macrodoc.outbox.kek.v1",
        p.kek_outbox,
    )
    .map_err(|e| VaultOpError::Unavailable(format!("open outbox: {e}")))?;

    let canonical_meta_sha256 = Sha256Digest(
        Sha256::digest(
            format!(
                "{}|{}|{}|{}",
                p.doc_id, p.sync_meta.title, p.sync_meta.doc_date, p.target.target_id
            )
            .as_bytes(),
        )
        .into(),
    );
    mgr.enqueue_and_preseal(
        p.kek_outbox,
        EnqueueOutboxRequest {
            doc_id: p.doc_id,
            target_id: p.target.target_id.trim(),
            target_kind: p.target.target_kind,
            canonical_meta_sha256: &canonical_meta_sha256,
            deterministic_filename: p.deterministic_filename,
            payload_plaintext: p.pdf_bytes,
            sync_meta: Some(p.sync_meta),
            now_ms: p.now_ms,
        },
    )
    .map_err(|e| VaultOpError::Unavailable(format!("outbox enqueue: {e}")))
}

struct BatchSyncCandidate<'a> {
    doc_id: &'a str,
    clean_title: &'a str,
    clean_date: &'a str,
    slug: &'a str,
    tags: &'a [String],
    pdf_sha256: &'a Sha256Digest,
    pdf_bytes: &'a [u8],
    now_ms: i64,
}

fn maybe_enqueue_batch_sync(
    args: &SaveBatchArgs<'_>,
    cand: &BatchSyncCandidate<'_>,
) -> Result<(Option<String>, Option<String>), VaultOpError> {
    let Some(ref target) = args.sync_target else {
        return Ok((None, None));
    };
    let outbox_root = args.outbox_root.ok_or_else(|| {
        VaultOpError::InvalidConfig("outbox_root required when sync_target is set".to_owned())
    })?;
    let kek_outbox = args
        .kek_outbox
        .ok_or_else(|| VaultOpError::Unavailable("outbox key not registered".to_owned()))?;
    let det_name = compute_deterministic_filename(
        target.target_kind,
        cand.clean_date,
        cand.slug,
        cand.pdf_sha256,
    )?;
    let sync_meta = OutboxSyncMeta {
        title: cand.clean_title.to_owned(),
        doc_date: cand.clean_date.to_owned(),
        tags: cand.tags.to_vec(),
    };
    let job = enqueue_pdf_to_outbox(OutboxEnqueueParams {
        outbox_root,
        kek_outbox,
        target,
        doc_id: cand.doc_id,
        sync_meta: &sync_meta,
        deterministic_filename: &det_name,
        pdf_bytes: cand.pdf_bytes,
        now_ms: cand.now_ms,
    })?;
    Ok((Some(job.job_id), Some(det_name)))
}

/// Atomically exports the active capture batch straight into encrypted `MDOCSTR2` CAS,
/// indexes full FTS5/fields/barcodes in SQLCipher (idempotent on `documents.batch_uuid`),
/// optionally pre-seals an outbox delivery job only when `sync_target` is `Some`, and invokes `clear_batch`.
pub fn save_batch<FExport, FClear>(
    args: SaveBatchArgs<'_>,
    export_batch: FExport,
    clear_batch: FClear,
) -> Result<CommitSummary, VaultOpError>
where
    FExport: FnOnce(&str) -> Result<(PipelineOutput, Vec<Vec<u8>>), VaultOpError>,
    FClear: FnOnce(),
{
    let clean_batch_uuid = validate_batch_uuid(args.batch_uuid)?;
    if !args.doc_date_iso.trim().is_empty() {
        let _ = normalize_doc_date(args.doc_date_iso)?;
    }
    if let Some(ref t) = args.sync_target
        && t.target_id.trim().is_empty()
    {
        return Err(VaultOpError::InvalidConfig(
            "sync_target.target_id must be non-empty".to_owned(),
        ));
    }

    let mut conn = open_vault_db(&args.vault_root.join("db/macrodoc.sqlite"), args.k_db)
        .map_err(|e| VaultOpError::Unavailable(format!("open vault db: {e}")))?;
    let cas = CasStore::new(args.vault_root)
        .map_err(|e| VaultOpError::Unavailable(format!("open CAS store: {e}")))?;

    if let Some(existing) = conn
        .query_row(
            "SELECT doc_id, pdf_sha256, title, doc_date, slug, sync_filename_stem
             FROM documents WHERE batch_uuid = ?1 LIMIT 1",
            [&clean_batch_uuid],
            |r| {
                Ok(ExistingBatchRow {
                    doc_id: r.get(0)?,
                    pdf_sha256: r.get(1)?,
                    title: r.get(2)?,
                    doc_date: r.get(3)?,
                    slug: r.get(4)?,
                    sync_filename_stem: r.get(5)?,
                })
            },
        )
        .optional()
        .map_err(|e| VaultOpError::Unavailable(format!("lookup batch_uuid: {e}")))?
    {
        let summary = recover_existing_batch(&conn, &cas, &args, existing)?;
        drop(conn);
        clear_batch();
        return Ok(summary);
    }

    let (out, previews) = export_batch(args.title)?;
    if !out.pdf_bytes.starts_with(b"%PDF-") {
        return Err(VaultOpError::InvalidConfig(
            "exported batch output does not have a valid %PDF- header".to_owned(),
        ));
    }

    let now_ms = now_unix_ms();
    let clean_date = resolve_default_doc_date(args.doc_date_iso, &out, now_ms)?;
    let doc_id = DocUlid::new().to_string();
    let clean_title = if args.title.trim().is_empty() {
        format!("Scan {clean_date}")
    } else {
        args.title.trim().to_owned()
    };
    let slug = slugify_title(&clean_title);

    let pdf_commit = cas
        .commit_bytes(
            &mut conn,
            args.k_cas,
            ArtifactKind::ArchivalPdf,
            &out.pdf_bytes,
            now_ms,
        )
        .map_err(|e| VaultOpError::Unavailable(format!("CAS commit PDF: {e}")))?;
    let page_records = build_batch_page_records(
        &mut conn, &cas, args.k_cas, &doc_id, &out, &previews, now_ms,
    )?;
    let (fields, barcodes) = collect_extracted_fields_and_barcodes(&out);
    let sync_stem = format!("{clean_date}_{slug}");

    insert_document_aligned(
        &mut conn,
        &NewDocumentRecord {
            doc_id: doc_id.clone(),
            batch_uuid: Some(clean_batch_uuid),
            title: clean_title.clone(),
            slug: slug.clone(),
            doc_date: clean_date.clone(),
            correspondent_name: None,
            doc_type_name: None,
            tags: out.tags.clone(),
            asn: None,
            pdf_sha256: pdf_commit.sha256.to_hex(),
            origin: args.origin,
            has_embedded_af: true,
            has_digital_sig: false,
            sync_filename_stem: Some(sync_stem),
            pages: page_records,
            fields,
            barcodes,
            now_ms,
        },
    )
    .map_err(|e| VaultOpError::Unavailable(format!("insert vault document: {e}")))?;
    drop(conn);

    let (job_id, deterministic_filename) = maybe_enqueue_batch_sync(
        &args,
        &BatchSyncCandidate {
            doc_id: &doc_id,
            clean_title: &clean_title,
            clean_date: &clean_date,
            slug: &slug,
            tags: &out.tags,
            pdf_sha256: &pdf_commit.sha256,
            pdf_bytes: &out.pdf_bytes,
            now_ms,
        },
    )?;

    clear_batch();

    Ok(CommitSummary {
        doc_id,
        pdf_sha256: pdf_commit.sha256.to_hex(),
        job_id,
        deterministic_filename,
        plaintext_bytes: out.pdf_bytes.len() as u64,
        staging_wiped: true,
    })
}

/// Enqueues an already-saved vault document onto a configured sync target using its frozen
/// `sync_filename_stem`, so subsequent local Inspector edits never duplicate remote uploads.
pub fn enqueue_document_sync(
    vault_root: &Path,
    outbox_root: &Path,
    k_db: &[u8; 32],
    k_cas: &[u8; 32],
    kek_outbox: &[u8; 32],
    doc_id: &str,
    target: &SaveSyncTarget,
) -> Result<SyncJobRecord, VaultOpError> {
    let clean_doc_id = doc_id.trim();
    if clean_doc_id.is_empty() || target.target_id.trim().is_empty() {
        return Err(VaultOpError::InvalidIdentifier(
            "doc_id and target_id must be non-empty".to_owned(),
        ));
    }
    let conn = open_vault_db(&vault_root.join("db/macrodoc.sqlite"), k_db)
        .map_err(|e| VaultOpError::Unavailable(format!("open vault db: {e}")))?;
    let row_opt: Option<(String, String, String, String, Option<String>)> = conn
        .query_row(
            "SELECT pdf_sha256, title, doc_date, slug, sync_filename_stem
             FROM documents WHERE doc_id = ?1",
            params![clean_doc_id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
        )
        .optional()
        .map_err(|e| VaultOpError::Unavailable(format!("query doc for sync: {e}")))?;
    let Some((pdf_sha_hex, title, doc_date, slug, frozen_stem)) = row_opt else {
        return Err(VaultOpError::InvalidIdentifier(format!(
            "document not found in vault: {clean_doc_id}"
        )));
    };
    let digest = Sha256Digest::from_hex(&pdf_sha_hex)
        .map_err(|e| VaultOpError::Unavailable(format!("corrupt pdf_sha256: {e}")))?;
    let cas = CasStore::new(vault_root)
        .map_err(|e| VaultOpError::Unavailable(format!("open CAS: {e}")))?;
    let pdf_bytes = cas
        .read_blob(&conn, k_cas, &digest)
        .map_err(|e| VaultOpError::Unavailable(format!("read PDF from CAS: {e}")))?;
    let tags = query_doc_tags(&conn, clean_doc_id)?;
    let (stem_date, stem_slug) = split_frozen_stem(frozen_stem.as_deref(), &doc_date, &slug);
    let det_name =
        compute_deterministic_filename(target.target_kind, &stem_date, &stem_slug, &digest)?;
    let sync_meta = OutboxSyncMeta {
        title,
        doc_date,
        tags,
    };
    enqueue_pdf_to_outbox(OutboxEnqueueParams {
        outbox_root,
        kek_outbox,
        target,
        doc_id: clean_doc_id,
        sync_meta: &sync_meta,
        deterministic_filename: &det_name,
        pdf_bytes: &pdf_bytes,
        now_ms: now_unix_ms(),
    })
}

/// Cancels legacy orphaned placeholder outbox rows (`paperless-default` / `local-default`)
/// created by pre-local-first shells and shreds their sealed payloads and keys.
pub fn cancel_legacy_placeholder_outbox_jobs(
    outbox_root: &Path,
    kek_outbox: &[u8; 32],
) -> Result<u32, VaultOpError> {
    let placeholders = "target_id IN ('paperless-default', 'local-default')";
    cancel_open_jobs(outbox_root, kek_outbox, placeholders, params![])
}

/// Cancels the open sync jobs of one document and shreds their sealed payloads and keys, so a
/// document that the user deletes from the vault does not stay readable or upload later. An upload
/// that is already running can still finish.
pub fn cancel_document_sync_jobs(
    outbox_root: &Path,
    kek_outbox: &[u8; 32],
    doc_id: &str,
) -> Result<u32, VaultOpError> {
    cancel_open_jobs(
        outbox_root,
        kek_outbox,
        "doc_id = ?1",
        params![doc_id.trim()],
    )
}

fn cancel_open_jobs(
    outbox_root: &Path,
    kek_outbox: &[u8; 32],
    job_filter_sql: &str,
    filter_params: &[&dyn ToSql],
) -> Result<u32, VaultOpError> {
    let db_path = outbox_root.join("outbox.sqlite");
    if !db_path.is_file() {
        return Ok(0);
    }
    let conn = open_sqlcipher_connection(&db_path, kek_outbox)
        .map_err(|e| VaultOpError::Unavailable(format!("open outbox db: {e}")))?;
    let mut stmt = conn
        .prepare(&format!(
            "SELECT job_id, sealed_spool_relpath FROM sync_jobs
             WHERE {job_filter_sql} AND state NOT IN ('succeeded', 'cancelled')"
        ))
        .map_err(|e| VaultOpError::Unavailable(format!("query open jobs: {e}")))?;
    let rows: Vec<(String, String)> = stmt
        .query_map(filter_params, |r| Ok((r.get(0)?, r.get(1)?)))
        .map_err(|e| VaultOpError::Unavailable(format!("map open jobs: {e}")))?
        .collect::<Result<Vec<_>, _>>()
        .map_err(|e| VaultOpError::Unavailable(format!("collect open jobs: {e}")))?;
    drop(stmt);

    let now_ms = now_unix_ms();
    let mut cancelled = 0u32;
    for (job_id, relpath) in rows {
        let p = outbox_root.join(&relpath);
        std::fs::remove_file(&p).ok();
        if let Some(parent) = p.parent() {
            std::fs::remove_dir(parent).ok();
        }
        conn.execute(
            "UPDATE sync_jobs
             SET state = 'cancelled', wrapped_job_key = X'', sealed_job_meta = X'', updated_at_ms = ?2
             WHERE job_id = ?1",
            params![job_id, now_ms],
        )
        .map_err(|e| VaultOpError::Unavailable(format!("cancel job: {e}")))?;
        cancelled += 1;
    }
    if cancelled > 0 {
        conn.execute_batch("PRAGMA wal_checkpoint(TRUNCATE);").ok();
    }
    Ok(cancelled)
}

/// Reads a decrypted vault PDF from encrypted CAS. `PdfScrubMode::CleanShare2u` applies the lossless
/// `PDF/A-3u -> PDF/A-2u` scrubber to PDFs that Macrodoc made (`Scan` and `ImportImage`).
/// Third-party imported PDFs (`origin == DocumentOrigin::ImportPdf`) are always returned verbatim.
/// Every plaintext copy is wiped on drop.
pub fn read_vault_pdf_bytes(
    vault_root: &Path,
    k_db: &[u8; 32],
    k_cas: &[u8; 32],
    doc_id: &str,
    scrub_mode: PdfScrubMode,
) -> Result<(Zeroizing<Vec<u8>>, DocumentOrigin), VaultOpError> {
    let clean_doc_id = doc_id.trim();
    if clean_doc_id.is_empty() {
        return Err(VaultOpError::InvalidIdentifier(
            "doc_id must be non-empty".to_owned(),
        ));
    }
    let conn = open_vault_db(&vault_root.join("db/macrodoc.sqlite"), k_db)
        .map_err(|e| VaultOpError::Unavailable(format!("open vault db: {e}")))?;
    let row_opt: Option<(String, String)> = conn
        .query_row(
            "SELECT pdf_sha256, origin FROM documents WHERE doc_id = ?1",
            params![clean_doc_id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()
        .map_err(|e| VaultOpError::Unavailable(format!("query document: {e}")))?;
    let Some((pdf_sha_hex, origin_str)) = row_opt else {
        return Err(VaultOpError::InvalidIdentifier(format!(
            "document not found in vault: {clean_doc_id}"
        )));
    };
    let origin = DocumentOrigin::parse(&origin_str);
    let digest = Sha256Digest::from_hex(&pdf_sha_hex)
        .map_err(|e| VaultOpError::Unavailable(format!("corrupt pdf_sha256: {e}")))?;
    let cas = CasStore::new(vault_root)
        .map_err(|e| VaultOpError::Unavailable(format!("open CAS store: {e}")))?;
    let raw_pdf = cas
        .read_blob(&conn, k_cas, &digest)
        .map(Zeroizing::new)
        .map_err(|e| VaultOpError::Unavailable(format!("read PDF from CAS: {e}")))?;

    let final_bytes = match (scrub_mode, origin) {
        (PdfScrubMode::CleanShare2u, DocumentOrigin::Scan | DocumentOrigin::ImportImage) => {
            scrub_macrodoc_pdf_to_2u(&raw_pdf)
                .map_err(|e| VaultOpError::Unavailable(format!("PDF clean scrub failed: {e}")))?
        }
        _ => raw_pdf,
    };
    Ok((final_bytes, origin))
}

/// Reads a cached encrypted WebP page preview from CAS (`None` if not yet cached for imported PDFs).
pub fn read_vault_page_preview_webp(
    vault_root: &Path,
    k_db: &[u8; 32],
    k_cas: &[u8; 32],
    doc_id: &str,
    page_num: u32,
) -> Result<Option<Zeroizing<Vec<u8>>>, VaultOpError> {
    let clean_doc_id = doc_id.trim();
    if clean_doc_id.is_empty() || page_num == 0 {
        return Err(VaultOpError::InvalidIdentifier(
            "doc_id must be non-empty and page_num >= 1".to_owned(),
        ));
    }
    let conn = open_vault_db(&vault_root.join("db/macrodoc.sqlite"), k_db)
        .map_err(|e| VaultOpError::Unavailable(format!("open vault db: {e}")))?;
    let sha_opt: Option<Option<String>> = conn
        .query_row(
            "SELECT preview_sha256 FROM document_pages WHERE doc_id = ?1 AND page_num = ?2",
            params![clean_doc_id, i64::from(page_num)],
            |r| r.get(0),
        )
        .optional()
        .map_err(|e| VaultOpError::Unavailable(format!("query page preview: {e}")))?;
    let Some(Some(prev_hex)) = sha_opt else {
        return Ok(None);
    };
    let digest = Sha256Digest::from_hex(&prev_hex)
        .map_err(|e| VaultOpError::Unavailable(format!("corrupt preview_sha256: {e}")))?;
    let cas = CasStore::new(vault_root)
        .map_err(|e| VaultOpError::Unavailable(format!("open CAS store: {e}")))?;
    let bytes = cas
        .read_blob(&conn, k_cas, &digest)
        .map_err(|e| VaultOpError::Unavailable(format!("read preview from CAS: {e}")))?;
    Ok(Some(Zeroizing::new(bytes)))
}

fn sweep_matching_files_older_than<F>(
    dir: &Path,
    min_age: Duration,
    mut predicate: F,
) -> Result<(u64, u64), VaultOpError>
where
    F: FnMut(&Path) -> bool,
{
    if !dir.exists() {
        return Ok((0, 0));
    }
    let now = SystemTime::now();
    let mut removed = 0u64;
    let mut reclaimed = 0u64;
    let entries = std::fs::read_dir(dir)
        .map_err(|e| VaultOpError::Unavailable(format!("read dir {}: {e}", dir.display())))?;
    for entry in entries {
        let entry = entry.map_err(|e| VaultOpError::Unavailable(format!("dir entry: {e}")))?;
        let path = entry.path();
        if !path.is_file() || !predicate(&path) {
            continue;
        }
        let meta = entry.metadata().ok();
        if !min_age.is_zero()
            && let Some(mtime) = meta.as_ref().and_then(|m| m.modified().ok())
            && now.duration_since(mtime).unwrap_or_default() < min_age
        {
            continue;
        }
        let len = meta.map(|m| m.len()).unwrap_or(0);
        std::fs::remove_file(&path).map_err(|e| {
            VaultOpError::Unavailable(format!("remove orphan {}: {e}", path.display()))
        })?;
        removed += 1;
        reclaimed += len;
    }
    Ok((removed, reclaimed))
}

pub fn sweep_orphans(
    vault_root: &Path,
    outbox_root: &Path,
    k_db: Option<&[u8; 32]>,
    min_age_secs: u64,
) -> Result<SweepSummary, VaultOpError> {
    let min_age = Duration::from_secs(min_age_secs);
    let cas = CasStore::new(vault_root)
        .map_err(|e| VaultOpError::Unavailable(format!("open CAS store: {e}")))?;
    let mut stats = cas
        .startup_sweep_older_than(min_age)
        .map_err(|e| VaultOpError::Unavailable(format!("CAS staging sweep: {e}")))?;

    let (stale_pdfs, stale_pdf_bytes) =
        sweep_matching_files_older_than(&cas.staging_dir(), min_age, |p| {
            p.extension().and_then(|e| e.to_str()) == Some("pdf")
        })?;
    stats.staging_files_removed += stale_pdfs as usize;
    stats.reclaimed_bytes += stale_pdf_bytes;

    if let Some(db_key) = k_db
        && vault_root.join("db/macrodoc.sqlite").is_file()
    {
        let mut conn = open_vault_db(&vault_root.join("db/macrodoc.sqlite"), db_key)
            .map_err(|e| VaultOpError::Unavailable(format!("open vault db for gc: {e}")))?;
        let cutoff_ms = now_unix_ms().saturating_sub((min_age_secs as i64).saturating_mul(1000));
        let gc = cas
            .gc_sweep_with_cutoff(&mut conn, Some(cutoff_ms))
            .map_err(|e| VaultOpError::Unavailable(format!("CAS gc_sweep: {e}")))?;
        stats.staged_rows_deleted += gc.staged_rows_deleted;
        stats.orphan_blobs_removed += gc.orphan_blobs_removed;
        stats.reclaimed_bytes += gc.reclaimed_bytes;
    }

    let mut outbox_part_files_removed = 0u64;
    let jobs_dir = outbox_root.join("jobs");
    if jobs_dir.is_dir() {
        let job_entries = std::fs::read_dir(&jobs_dir)
            .map_err(|e| VaultOpError::Unavailable(format!("read outbox jobs: {e}")))?;
        for entry in job_entries {
            let entry =
                entry.map_err(|e| VaultOpError::Unavailable(format!("outbox entry: {e}")))?;
            let path = entry.path();
            if path.is_dir() {
                let (cnt, bytes) = sweep_matching_files_older_than(&path, min_age, |p| {
                    p.extension().and_then(|e| e.to_str()) == Some("part")
                })?;
                outbox_part_files_removed += cnt;
                stats.reclaimed_bytes += bytes;
            }
        }
    }

    Ok(SweepSummary {
        staging_files_removed: stats.staging_files_removed as u64,
        staged_rows_deleted: stats.staged_rows_deleted as u64,
        orphan_blobs_removed: stats.orphan_blobs_removed as u64,
        outbox_part_files_removed,
        reclaimed_bytes: stats.reclaimed_bytes,
    })
}

pub fn export_vault_pdf(
    vault_root: &Path,
    k_db: &[u8; 32],
    k_cas: &[u8; 32],
    doc_id: &str,
    out_path: &Path,
) -> Result<u64, VaultOpError> {
    let clean_doc_id = doc_id.trim();
    if clean_doc_id.is_empty() {
        return Err(VaultOpError::InvalidIdentifier(
            "doc_id must be non-empty".to_owned(),
        ));
    }
    let db_path = vault_root.join("db/macrodoc.sqlite");
    let conn = open_vault_db(&db_path, k_db)
        .map_err(|e| VaultOpError::Unavailable(format!("open vault db: {e}")))?;
    let pdf_sha_opt: Option<String> = conn
        .query_row(
            "SELECT pdf_sha256 FROM documents WHERE doc_id = ?1",
            params![clean_doc_id],
            |r| r.get(0),
        )
        .optional()
        .map_err(|e| VaultOpError::Unavailable(format!("query document: {e}")))?;
    let Some(pdf_sha_hex) = pdf_sha_opt else {
        return Err(VaultOpError::InvalidIdentifier(format!(
            "document not found in vault: {clean_doc_id}"
        )));
    };
    let digest = Sha256Digest::from_hex(&pdf_sha_hex)
        .map_err(|e| VaultOpError::Unavailable(format!("corrupt pdf_sha256: {e}")))?;
    let cas = CasStore::new(vault_root)
        .map_err(|e| VaultOpError::Unavailable(format!("open CAS store: {e}")))?;
    let pdf_bytes = cas
        .read_blob(&conn, k_cas, &digest)
        .map_err(|e| VaultOpError::Unavailable(format!("read PDF from CAS: {e}")))?;

    if let Some(parent) = out_path.parent()
        && !parent.as_os_str().is_empty()
    {
        std::fs::create_dir_all(parent)
            .map_err(|e| VaultOpError::Unavailable(format!("create export dir: {e}")))?;
    }
    let mut f = OpenOptions::new()
        .create(true)
        .truncate(true)
        .write(true)
        .open(out_path)
        .map_err(|e| VaultOpError::Unavailable(format!("create export PDF: {e}")))?;
    f.write_all(&pdf_bytes)
        .map_err(|e| VaultOpError::Unavailable(format!("write export PDF: {e}")))?;
    f.sync_all()
        .map_err(|e| VaultOpError::Unavailable(format!("sync export PDF: {e}")))?;
    Ok(pdf_bytes.len() as u64)
}
