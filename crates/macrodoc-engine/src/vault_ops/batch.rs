// SPDX-License-Identifier: MPL-2.0

//! Atomic batch commit into encrypted `MDOCSTR2` CAS + SQLCipher (`batch_uuid`-idempotent),
//! vault PDF export, and off-UI orphan staging/CAS/outbox garbage collection.

use std::fs::OpenOptions;
use std::io::Write;
use std::path::Path;
use std::time::{Duration, SystemTime};

use macrodoc_imaging::{DocUlid, Sha256Digest, sanitize_git_relpath};
use macrodoc_ml::grounded_validators::NormalizedFieldValue;
use macrodoc_vault::rusqlite::{OptionalExtension, params};
use macrodoc_vault::{
    ArtifactKind, CasStore, DocumentOrigin, NewBarcodeRecord, NewDocumentRecord, NewExtractedField,
    NewPageRecord, insert_document_aligned, open_sqlcipher_connection, open_vault_db,
};
use sha2::{Digest, Sha256};

use crate::page_pipeline::PipelineOutput;
use crate::sync_git::InboxLayoutConfig;
use crate::{EnqueueOutboxRequest, OutboxManager, OutboxSyncMeta, TargetKind};

use super::{
    CommitSummary, SweepSummary, VaultOpError, encode_placeholder_preview_webp, now_unix_ms,
    slugify_title,
};

fn compute_deterministic_filename(
    target_kind: TargetKind,
    clean_date: &str,
    slug: &str,
    pdf_sha256: &Sha256Digest,
) -> Result<String, VaultOpError> {
    match target_kind {
        TargetKind::GitInbox => InboxLayoutConfig::default()
            .deterministic_pdf_relpath(clean_date, slug, pdf_sha256)
            .map_err(|e| VaultOpError::InvalidIdentifier(e.to_string())),
        TargetKind::PaperlessNgx => sanitize_git_relpath(&format!(
            "{clean_date}_{slug}_{}.pdf",
            pdf_sha256.short_prefix_8()
        ))
        .map_err(|e| VaultOpError::InvalidIdentifier(e.to_string())),
    }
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

pub struct SaveBatchArgs<'a> {
    pub vault_root: &'a Path,
    pub outbox_root: &'a Path,
    pub k_db: &'a [u8; 32],
    pub k_cas: &'a [u8; 32],
    pub kek_outbox: &'a [u8; 32],
    pub batch_uuid: &'a str,
    pub title: &'a str,
    pub doc_date_iso: &'a str,
    pub target_id: &'a str,
    pub target_kind: TargetKind,
}

struct ExistingBatchRow {
    doc_id: String,
    pdf_sha256: String,
    title: String,
    doc_date: String,
}

fn recover_existing_batch(
    conn: &macrodoc_vault::rusqlite::Connection,
    cas: &CasStore,
    args: &SaveBatchArgs<'_>,
    existing: ExistingBatchRow,
) -> Result<CommitSummary, VaultOpError> {
    let pdf_digest = Sha256Digest::from_hex(&existing.pdf_sha256)
        .map_err(|e| VaultOpError::Unavailable(format!("corrupt pdf_sha256: {e}")))?;
    let existing_slug = slugify_title(&existing.title);
    let deterministic_filename = compute_deterministic_filename(
        args.target_kind,
        &existing.doc_date,
        &existing_slug,
        &pdf_digest,
    )?;
    let plaintext_bytes: i64 = conn
        .query_row(
            "SELECT COALESCE(plaintext_bytes, 0) FROM cas_blobs WHERE sha256 = ?1 LIMIT 1",
            [&existing.pdf_sha256],
            |r| r.get(0),
        )
        .unwrap_or(0);

    let staged_ingress = args.outbox_root.join("staged_ingress");
    let mut mgr = OutboxManager::open(
        args.outbox_root,
        &staged_ingress,
        "com.sealambda.macrodoc.outbox.kek.v1",
        args.kek_outbox,
    )
    .map_err(|e| VaultOpError::Unavailable(format!("open outbox: {e}")))?;

    let existing_job_id: Option<String> = {
        let ob_conn =
            open_sqlcipher_connection(&args.outbox_root.join("outbox.sqlite"), args.kek_outbox)
                .map_err(|e| VaultOpError::Unavailable(format!("open outbox db: {e}")))?;
        ob_conn
            .query_row(
                "SELECT job_id FROM sync_jobs WHERE doc_id = ?1 AND target_id = ?2 LIMIT 1",
                params![existing.doc_id, args.target_id.trim()],
                |r| r.get(0),
            )
            .optional()
            .map_err(|e| VaultOpError::Unavailable(format!("query outbox retry: {e}")))?
    };
    let job_id = if let Some(jid) = existing_job_id {
        jid
    } else {
        let pdf_bytes = cas
            .read_blob(conn, args.k_cas, &pdf_digest)
            .map_err(|e| VaultOpError::Unavailable(format!("CAS read for retry: {e}")))?;
        let canonical_meta_sha256 = Sha256Digest(
            Sha256::digest(
                format!(
                    "{}|{}|{}|{}",
                    existing.doc_id, existing.title, existing.doc_date, args.target_id
                )
                .as_bytes(),
            )
            .into(),
        );
        let existing_tags: Vec<String> = {
            let mut stmt = conn
                .prepare("SELECT tag FROM document_tags WHERE doc_id = ?1 ORDER BY tag ASC")
                .map_err(|e| VaultOpError::Unavailable(format!("query retry tags: {e}")))?;
            stmt.query_map(params![&existing.doc_id], |r| r.get::<_, String>(0))
                .map_err(|e| VaultOpError::Unavailable(format!("map retry tags: {e}")))?
                .collect::<Result<Vec<_>, _>>()
                .map_err(|e| VaultOpError::Unavailable(format!("collect retry tags: {e}")))?
        };
        let sync_meta = OutboxSyncMeta {
            title: existing.title.clone(),
            doc_date: existing.doc_date.clone(),
            tags: existing_tags,
        };
        let job = mgr
            .enqueue_and_preseal(
                args.kek_outbox,
                EnqueueOutboxRequest {
                    doc_id: &existing.doc_id,
                    target_id: args.target_id.trim(),
                    target_kind: args.target_kind,
                    canonical_meta_sha256: &canonical_meta_sha256,
                    deterministic_filename: &deterministic_filename,
                    payload_plaintext: &pdf_bytes,
                    sync_meta: Some(&sync_meta),
                    now_ms: now_unix_ms(),
                },
            )
            .map_err(|e| VaultOpError::Unavailable(format!("outbox enqueue retry: {e}")))?;
        job.job_id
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

fn build_batch_page_records(
    conn: &mut macrodoc_vault::rusqlite::Connection,
    cas: &CasStore,
    k_cas: &[u8; 32],
    doc_id: &str,
    out: &PipelineOutput,
    previews: &[Vec<u8>],
    now_ms: i64,
) -> Result<Vec<NewPageRecord>, VaultOpError> {
    let fallback_preview = if previews.is_empty() {
        Some(encode_placeholder_preview_webp()?)
    } else {
        None
    };
    let num_pages = previews.len().max(out.page_ocr_texts.len()).max(1);
    let mut page_records = Vec::with_capacity(num_pages);
    for idx in 0..num_pages {
        let preview_webp = previews
            .get(idx)
            .or_else(|| previews.first())
            .or(fallback_preview.as_ref())
            .ok_or_else(|| VaultOpError::Unavailable("missing rendered preview".to_owned()))?;
        let preview_commit = cas
            .commit_bytes(
                conn,
                k_cas,
                ArtifactKind::PagePreviewWebp,
                preview_webp,
                now_ms,
            )
            .map_err(|e| VaultOpError::Unavailable(format!("CAS commit preview: {e}")))?;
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
            preview_sha256: Some(preview_commit.sha256.to_hex()),
            ocr_json_sha256: ocr_commit.sha256.to_hex(),
            ocr_plain_text: page_text,
        });
    }
    Ok(page_records)
}

fn collect_extracted_fields_and_barcodes(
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

fn enqueue_batch_pdf_to_outbox(
    args: &SaveBatchArgs<'_>,
    doc_id: &str,
    sync_meta: &OutboxSyncMeta,
    deterministic_filename: &str,
    pdf_bytes: &[u8],
    now_ms: i64,
) -> Result<String, VaultOpError> {
    let staged_ingress = args.outbox_root.join("staged_ingress");
    let mut mgr = OutboxManager::open(
        args.outbox_root,
        &staged_ingress,
        "com.sealambda.macrodoc.outbox.kek.v1",
        args.kek_outbox,
    )
    .map_err(|e| VaultOpError::Unavailable(format!("open outbox: {e}")))?;

    let canonical_meta_sha256 = Sha256Digest(
        Sha256::digest(
            format!(
                "{doc_id}|{}|{}|{}",
                sync_meta.title, sync_meta.doc_date, args.target_id
            )
            .as_bytes(),
        )
        .into(),
    );
    let job = mgr
        .enqueue_and_preseal(
            args.kek_outbox,
            EnqueueOutboxRequest {
                doc_id,
                target_id: args.target_id.trim(),
                target_kind: args.target_kind,
                canonical_meta_sha256: &canonical_meta_sha256,
                deterministic_filename,
                payload_plaintext: pdf_bytes,
                sync_meta: Some(sync_meta),
                now_ms,
            },
        )
        .map_err(|e| VaultOpError::Unavailable(format!("outbox enqueue: {e}")))?;
    Ok(job.job_id)
}

/// Atomically exports the active capture batch straight into encrypted `MDOCSTR2` CAS,
/// indexes full FTS5/fields/barcodes in SQLCipher (idempotent on `documents.batch_uuid`),
/// pre-seals an outbox delivery job under `KEK_outbox`, and invokes `clear_batch`.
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
    let clean_date = normalize_doc_date(args.doc_date_iso)?;
    if args.target_id.trim().is_empty() {
        return Err(VaultOpError::InvalidConfig(
            "target_id must be non-empty".to_owned(),
        ));
    }

    let mut conn = open_vault_db(&args.vault_root.join("db/macrodoc.sqlite"), args.k_db)
        .map_err(|e| VaultOpError::Unavailable(format!("open vault db: {e}")))?;
    let cas = CasStore::new(args.vault_root)
        .map_err(|e| VaultOpError::Unavailable(format!("open CAS store: {e}")))?;

    // Crash-safe idempotency: if `batch_uuid` was already committed in SQLCipher, recover/return
    // without duplicating documents, CAS blobs, or outbox jobs.
    if let Some(existing) = conn
        .query_row(
            "SELECT doc_id, pdf_sha256, title, doc_date FROM documents WHERE batch_uuid = ?1 LIMIT 1",
            [&clean_batch_uuid],
            |r| {
                Ok(ExistingBatchRow {
                    doc_id: r.get(0)?,
                    pdf_sha256: r.get(1)?,
                    title: r.get(2)?,
                    doc_date: r.get(3)?,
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
    let deterministic_filename =
        compute_deterministic_filename(args.target_kind, &clean_date, &slug, &pdf_commit.sha256)?;
    let sync_stem = format!("{clean_date}_{slug}");

    insert_document_aligned(
        &mut conn,
        &NewDocumentRecord {
            doc_id: doc_id.clone(),
            batch_uuid: Some(clean_batch_uuid),
            title: clean_title.clone(),
            slug,
            doc_date: clean_date.clone(),
            correspondent_name: None,
            doc_type_name: None,
            tags: out.tags.clone(),
            asn: None,
            pdf_sha256: pdf_commit.sha256.to_hex(),
            origin: DocumentOrigin::Scan,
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

    let sync_meta = OutboxSyncMeta {
        title: clean_title,
        doc_date: clean_date,
        tags: out.tags,
    };
    let job_id = enqueue_batch_pdf_to_outbox(
        &args,
        &doc_id,
        &sync_meta,
        &deterministic_filename,
        &out.pdf_bytes,
        now_ms,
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
