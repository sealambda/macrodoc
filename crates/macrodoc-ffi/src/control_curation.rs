// SPDX-License-Identifier: MPL-2.0

//! Control-plane handlers for local-first document gallery queries, tag listing,
//! document detail & metadata curation, field review confirmation, real secure delete,
//! explicit on-demand outbox sync enqueueing, and legacy placeholder job cleanup.

use std::time::{SystemTime, UNIX_EPOCH};

use macrodoc_engine::vault_ops::{
    SaveSyncTarget, cancel_document_sync_jobs,
    cancel_legacy_placeholder_outbox_jobs as engine_cancel_legacy_jobs,
    enqueue_document_sync as engine_enqueue_document_sync,
};
use macrodoc_engine::{OutboxJobState, TargetKind};
use macrodoc_imaging::ExtractionStatus;
use macrodoc_vault::curation::{
    BarcodeView, DeleteDocumentOutcome, DocumentDetail, DocumentListItem, DocumentQueryFilter,
    DocumentQueryPage, ExtractedFieldView, FieldReviewAction, MetadataUpdateRequest,
    delete_document as vault_delete_document, get_document_detail as vault_get_document_detail,
    list_all_tags as vault_list_all_tags, query_documents as vault_query_documents,
    review_extracted_field as vault_review_extracted_field, suggest_clean_share_filename,
    update_document_metadata as vault_update_document_metadata,
};
use macrodoc_vault::{
    CasStore, DocumentOrigin, FieldReviewState, open_vault_db, volatile_zeroize_and_verify,
};

use crate::control_outbox::outbox_keys;
use crate::control_vault::{copy_unlocked_db_cas_keys, copy_unlocked_db_key};
use crate::{
    FfiBarcodeView, FfiControlError, FfiDeleteDocumentOutcome, FfiDocumentDetail,
    FfiDocumentListItem, FfiDocumentOrigin, FfiDocumentQueryFilter, FfiDocumentQueryPage,
    FfiExtractedFieldView, FfiExtractionStatus, FfiFieldReviewAction, FfiFieldReviewState,
    FfiMetadataUpdateRequest, FfiSyncJobState, FfiSyncJobSummary, FfiSyncTargetKind,
    FfiSyncTargetRef, lock_unpoisoned, normalize_root_path,
};

fn now_unix_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(1_765_411_200_000)
}

pub(crate) fn map_origin_to_domain(o: FfiDocumentOrigin) -> DocumentOrigin {
    match o {
        FfiDocumentOrigin::Scan => DocumentOrigin::Scan,
        FfiDocumentOrigin::ImportPdf => DocumentOrigin::ImportPdf,
        FfiDocumentOrigin::ImportImage => DocumentOrigin::ImportImage,
    }
}

fn map_origin_to_ffi(o: DocumentOrigin) -> FfiDocumentOrigin {
    match o {
        DocumentOrigin::Scan => FfiDocumentOrigin::Scan,
        DocumentOrigin::ImportPdf => FfiDocumentOrigin::ImportPdf,
        DocumentOrigin::ImportImage => FfiDocumentOrigin::ImportImage,
    }
}

fn map_status_to_ffi(s: ExtractionStatus) -> FfiExtractionStatus {
    match s {
        ExtractionStatus::Verified => FfiExtractionStatus::Verified,
        ExtractionStatus::CandidatePrefill => FfiExtractionStatus::CandidatePrefill,
        ExtractionStatus::NeedsReview => FfiExtractionStatus::NeedsReview,
    }
}

fn map_review_state_to_ffi(s: FieldReviewState) -> FfiFieldReviewState {
    match s {
        FieldReviewState::Machine => FfiFieldReviewState::Machine,
        FieldReviewState::UserConfirmed => FfiFieldReviewState::UserConfirmed,
        FieldReviewState::UserEdited => FfiFieldReviewState::UserEdited,
        FieldReviewState::UserDismissed => FfiFieldReviewState::UserDismissed,
    }
}

fn map_list_item(i: DocumentListItem) -> FfiDocumentListItem {
    FfiDocumentListItem {
        doc_rowid: i.doc_rowid,
        doc_id: i.doc_id,
        title: i.title,
        doc_date: i.doc_date,
        page_count: i.page_count,
        origin: map_origin_to_ffi(i.origin),
        has_embedded_af: i.has_embedded_af,
        has_digital_sig: i.has_digital_sig,
        local_pdf_resident: i.local_pdf_resident,
        has_page1_preview: i.has_page1_preview,
        needs_review: i.needs_review,
        ocr_pending: i.ocr_pending,
        tags: i.tags,
        primary_total_display: i.primary_total_display,
        snippet: i.snippet,
        rrf_score: i.rrf_score,
    }
}

fn map_field_view(f: ExtractedFieldView) -> FfiExtractedFieldView {
    FfiExtractedFieldView {
        field_id: f.field_id,
        field_kind: f.field_kind,
        status: map_status_to_ffi(f.status),
        review_state: map_review_state_to_ffi(f.review_state),
        verbatim_ocr_span: f.verbatim_ocr_span,
        user_override_value: f.user_override_value,
        currency_code: f.currency_code,
        amount_minor_units: f.amount_minor_units,
        decimal_scale: f.decimal_scale,
        norm_date: f.norm_date,
        norm_code: f.norm_code,
        page_num: f.page_num,
        validator_passed: f.validator_passed,
        reviewed_at_ms: f.reviewed_at_ms,
    }
}

fn map_barcode_view(b: BarcodeView) -> FfiBarcodeView {
    FfiBarcodeView {
        barcode_id: b.barcode_id,
        page_num: b.page_num,
        symbology: b.symbology,
        raw_payload: b.raw_payload,
        has_raw_bytes: b.has_raw_bytes,
        has_mandatory_checksum: b.has_mandatory_checksum,
        parity_verified: b.parity_verified,
    }
}

fn map_detail(d: DocumentDetail) -> FfiDocumentDetail {
    FfiDocumentDetail {
        doc_id: d.doc_id,
        title: d.title,
        slug: d.slug,
        doc_date: d.doc_date,
        correspondent_name: d.correspondent_name,
        doc_type_name: d.doc_type_name,
        page_count: d.page_count,
        origin: map_origin_to_ffi(d.origin),
        has_embedded_af: d.has_embedded_af,
        has_digital_sig: d.has_digital_sig,
        local_pdf_resident: d.local_pdf_resident,
        pdf_bytes_len: d.pdf_bytes_len,
        sync_filename_stem: d.sync_filename_stem,
        created_at_ms: d.created_at_ms,
        updated_at_ms: d.updated_at_ms,
        tags: d.tags,
        needs_review: d.needs_review,
        ocr_pending: d.ocr_pending,
        fields: d.fields.into_iter().map(map_field_view).collect(),
        barcodes: d.barcodes.into_iter().map(map_barcode_view).collect(),
        page_preview_available: d.page_preview_available,
    }
}

fn map_storage_err(err: macrodoc_vault::StorageError) -> FfiControlError {
    match err {
        macrodoc_vault::StorageError::InvalidInput(msg) => FfiControlError::InvalidConfig(msg),
        other => FfiControlError::Unavailable(other.to_string()),
    }
}

pub(crate) fn query_documents(
    vault_root: String,
    filter: FfiDocumentQueryFilter,
) -> Result<FfiDocumentQueryPage, FfiControlError> {
    let root = normalize_root_path(&vault_root)?;
    let mut k_db = copy_unlocked_db_key(&root).ok_or(FfiControlError::VaultLocked)?;
    let conn_res = open_vault_db(&root.join("db/macrodoc.sqlite"), &k_db);
    let _ = volatile_zeroize_and_verify(&mut k_db);
    let conn = conn_res.map_err(map_storage_err)?;

    let domain_filter = DocumentQueryFilter {
        query: filter.query,
        needs_review_only: filter.needs_review_only,
        has_barcode_only: filter.has_barcode_only,
        tag: filter.tag,
        origin: filter.origin.map(map_origin_to_domain),
        date_from: filter.date_from,
        date_to: filter.date_to,
        min_amount_minor: filter.min_amount_minor,
        max_amount_minor: filter.max_amount_minor,
        currency: filter.currency,
        reference_date_iso: filter.reference_date_iso,
        cursor_doc_date: filter.cursor_doc_date,
        cursor_doc_rowid: filter.cursor_doc_rowid,
        limit: filter.limit as usize,
    };
    let page: DocumentQueryPage =
        vault_query_documents(&conn, &domain_filter).map_err(map_storage_err)?;
    Ok(FfiDocumentQueryPage {
        items: page.items.into_iter().map(map_list_item).collect(),
        next_cursor_doc_date: page.next_cursor_doc_date,
        next_cursor_doc_rowid: page.next_cursor_doc_rowid,
        has_more: page.has_more,
    })
}

pub(crate) fn list_vault_tags(vault_root: String) -> Result<Vec<String>, FfiControlError> {
    let root = normalize_root_path(&vault_root)?;
    let mut k_db = copy_unlocked_db_key(&root).ok_or(FfiControlError::VaultLocked)?;
    let conn_res = open_vault_db(&root.join("db/macrodoc.sqlite"), &k_db);
    let _ = volatile_zeroize_and_verify(&mut k_db);
    let conn = conn_res.map_err(map_storage_err)?;
    vault_list_all_tags(&conn).map_err(map_storage_err)
}

pub(crate) fn get_document_detail(
    vault_root: String,
    doc_id: String,
) -> Result<Option<FfiDocumentDetail>, FfiControlError> {
    let root = normalize_root_path(&vault_root)?;
    let mut k_db = copy_unlocked_db_key(&root).ok_or(FfiControlError::VaultLocked)?;
    let conn_res = open_vault_db(&root.join("db/macrodoc.sqlite"), &k_db);
    let _ = volatile_zeroize_and_verify(&mut k_db);
    let conn = conn_res.map_err(map_storage_err)?;
    Ok(vault_get_document_detail(&conn, &doc_id)
        .map_err(map_storage_err)?
        .map(map_detail))
}

pub(crate) fn update_document_metadata(
    vault_root: String,
    doc_id: String,
    update: FfiMetadataUpdateRequest,
) -> Result<FfiDocumentDetail, FfiControlError> {
    let root = normalize_root_path(&vault_root)?;
    let mut k_db = copy_unlocked_db_key(&root).ok_or(FfiControlError::VaultLocked)?;
    let conn_res = open_vault_db(&root.join("db/macrodoc.sqlite"), &k_db);
    let _ = volatile_zeroize_and_verify(&mut k_db);
    let mut conn = conn_res.map_err(map_storage_err)?;
    let detail = vault_update_document_metadata(
        &mut conn,
        &doc_id,
        &MetadataUpdateRequest {
            title: update.title,
            doc_date: update.doc_date,
            correspondent_name: update.correspondent_name,
            doc_type_name: update.doc_type_name,
            tags: update.tags,
        },
        now_unix_ms(),
    )
    .map_err(map_storage_err)?;
    Ok(map_detail(detail))
}

pub(crate) fn review_extracted_field(
    vault_root: String,
    doc_id: String,
    field_id: i64,
    action: FfiFieldReviewAction,
) -> Result<FfiDocumentDetail, FfiControlError> {
    let root = normalize_root_path(&vault_root)?;
    let mut k_db = copy_unlocked_db_key(&root).ok_or(FfiControlError::VaultLocked)?;
    let conn_res = open_vault_db(&root.join("db/macrodoc.sqlite"), &k_db);
    let _ = volatile_zeroize_and_verify(&mut k_db);
    let mut conn = conn_res.map_err(map_storage_err)?;
    let domain_action = match action {
        FfiFieldReviewAction::Confirm => FieldReviewAction::Confirm,
        FfiFieldReviewAction::Edit { value } => FieldReviewAction::Edit { value },
        FfiFieldReviewAction::Dismiss => FieldReviewAction::Dismiss,
    };
    let detail =
        vault_review_extracted_field(&mut conn, &doc_id, field_id, &domain_action, now_unix_ms())
            .map_err(map_storage_err)?;
    Ok(map_detail(detail))
}

fn cancel_sync_jobs_in_open_outboxes(doc_id: &str) -> Result<(), FfiControlError> {
    for (outbox_root, kek_outbox) in lock_unpoisoned(outbox_keys()).iter() {
        cancel_document_sync_jobs(outbox_root, kek_outbox.as_bytes(), doc_id)?;
    }
    Ok(())
}

pub(crate) fn delete_document(
    vault_root: String,
    doc_id: String,
) -> Result<FfiDeleteDocumentOutcome, FfiControlError> {
    let root = normalize_root_path(&vault_root)?;
    let mut k_db = copy_unlocked_db_key(&root).ok_or(FfiControlError::VaultLocked)?;
    let conn_res = open_vault_db(&root.join("db/macrodoc.sqlite"), &k_db);
    let _ = volatile_zeroize_and_verify(&mut k_db);
    let mut conn = conn_res.map_err(map_storage_err)?;
    let cas = CasStore::new(&root).map_err(map_storage_err)?;
    // Jobs go first: if this fails, the document is still there and the user can delete it again.
    cancel_sync_jobs_in_open_outboxes(&doc_id)?;
    let out: DeleteDocumentOutcome =
        vault_delete_document(&mut conn, &cas, &doc_id, now_unix_ms()).map_err(map_storage_err)?;
    Ok(FfiDeleteDocumentOutcome {
        deleted: out.deleted,
        tombstoned_blobs: out.tombstoned_blobs as u32,
        reclaimed_bytes: out.reclaimed_bytes,
    })
}

pub(crate) fn enqueue_document_sync(
    vault_root: String,
    outbox_root: String,
    doc_id: String,
    target: FfiSyncTargetRef,
) -> Result<FfiSyncJobSummary, FfiControlError> {
    let v_root = normalize_root_path(&vault_root)?;
    let o_root = normalize_root_path(&outbox_root)?;
    let (mut k_db, mut k_cas) =
        copy_unlocked_db_cas_keys(&v_root).ok_or(FfiControlError::VaultLocked)?;
    let mut kek_outbox = {
        let keys = lock_unpoisoned(outbox_keys());
        let Some(mlocked) = keys.get(&o_root) else {
            let _ = volatile_zeroize_and_verify(&mut k_db);
            let _ = volatile_zeroize_and_verify(&mut k_cas);
            return Err(FfiControlError::Unavailable(
                "outbox key not registered; call macrodoc_control_open_outbox first".to_owned(),
            ));
        };
        *mlocked.as_bytes()
    };
    let domain_target = SaveSyncTarget {
        target_id: target.target_id,
        target_kind: match target.target_kind {
            FfiSyncTargetKind::PaperlessNgx => TargetKind::PaperlessNgx,
            FfiSyncTargetKind::GitInbox => TargetKind::GitInbox,
        },
    };
    let res = engine_enqueue_document_sync(
        &v_root,
        &o_root,
        &k_db,
        &k_cas,
        &kek_outbox,
        &doc_id,
        &domain_target,
    );
    let _ = volatile_zeroize_and_verify(&mut k_db);
    let _ = volatile_zeroize_and_verify(&mut k_cas);
    let _ = volatile_zeroize_and_verify(&mut kek_outbox);
    let job = res.map_err(FfiControlError::from)?;
    let target_kind = match job.target_kind {
        TargetKind::PaperlessNgx => FfiSyncTargetKind::PaperlessNgx,
        TargetKind::GitInbox => FfiSyncTargetKind::GitInbox,
    };
    let state = match job.state {
        OutboxJobState::Queued => FfiSyncJobState::Queued,
        OutboxJobState::ReadyForSync => FfiSyncJobState::ReadyForSync,
        OutboxJobState::Uploading => FfiSyncJobState::Uploading,
        OutboxJobState::UploadUncertain => FfiSyncJobState::UploadUncertain,
        OutboxJobState::AwaitingRemoteAck => FfiSyncJobState::AwaitingRemoteAck,
        OutboxJobState::PatchingPostConsume => FfiSyncJobState::PatchingPostConsume,
        OutboxJobState::RetryableWait => FfiSyncJobState::RetryableWait,
        OutboxJobState::TerminalActionRequired => FfiSyncJobState::TerminalActionRequired,
        OutboxJobState::Succeeded => FfiSyncJobState::Succeeded,
        OutboxJobState::Cancelled => FfiSyncJobState::Cancelled,
    };
    Ok(FfiSyncJobSummary {
        job_id: job.job_id,
        doc_id: job.doc_id,
        target_id: job.target_id,
        target_kind,
        state,
        deterministic_filename: job.deterministic_filename,
        attempt_count: job.attempt_count,
        last_error: job.last_error_detail.or(job.last_error_code),
    })
}

pub(crate) fn suggest_share_filename(title: String, doc_date: String) -> String {
    suggest_clean_share_filename(&title, &doc_date)
}

pub(crate) fn cancel_legacy_placeholder_outbox_jobs(
    outbox_root: String,
) -> Result<u32, FfiControlError> {
    let o_root = normalize_root_path(&outbox_root)?;
    let mut kek_outbox = {
        let keys = lock_unpoisoned(outbox_keys());
        let Some(mlocked) = keys.get(&o_root) else {
            return Err(FfiControlError::Unavailable(
                "outbox key not registered; call macrodoc_control_open_outbox first".to_owned(),
            ));
        };
        *mlocked.as_bytes()
    };
    let res = engine_cancel_legacy_jobs(&o_root, &kek_outbox).map_err(FfiControlError::from);
    let _ = volatile_zeroize_and_verify(&mut kek_outbox);
    res
}
