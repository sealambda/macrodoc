// SPDX-License-Identifier: MPL-2.0

use macrodoc_imaging::ExtractionStatus;
use macrodoc_vault::curation::{
    DocumentQueryFilter, FieldReviewAction, MetadataUpdateRequest, delete_document,
    query_documents, review_extracted_field, suggest_clean_share_filename,
    update_document_metadata,
};
use macrodoc_vault::{
    ArtifactKind, CasStore, DocumentOrigin, NewBarcodeRecord, NewDocumentRecord, NewExtractedField,
    NewPageRecord, StorageError, insert_document_aligned, open_vault_db, rusqlite,
};

const OCR_REVIEW_NEEDED_TAG: &str = "macrodoc:ocr-review-needed";

fn seed_sample_receipt(
    conn: &mut rusqlite::Connection,
    cas: &CasStore,
    k_cas: &[u8; 32],
    doc_id: &str,
) -> Result<std::path::PathBuf, StorageError> {
    let pdf = cas.commit_bytes(conn, k_cas, ArtifactKind::ArchivalPdf, b"%PDF-1.7\n", 10)?;
    let ocr = cas.commit_bytes(conn, k_cas, ArtifactKind::OcrTokensJson, b"{}", 10)?;
    insert_document_aligned(
        conn,
        &NewDocumentRecord {
            doc_id: doc_id.to_owned(),
            batch_uuid: Some("b-curate".to_owned()),
            title: "Corner Bakery Receipt".to_owned(),
            slug: "corner-bakery-receipt".to_owned(),
            doc_date: "2026-12-10".to_owned(),
            correspondent_name: None,
            doc_type_name: None,
            tags: vec![OCR_REVIEW_NEEDED_TAG.to_owned(), "food".to_owned()],
            asn: None,
            pdf_sha256: pdf.sha256.to_hex(),
            origin: DocumentOrigin::Scan,
            has_embedded_af: true,
            has_digital_sig: false,
            sync_filename_stem: Some("2026-12-10_corner-bakery-receipt".to_owned()),
            pages: vec![NewPageRecord {
                page_num: 1,
                preview_sha256: None,
                ocr_json_sha256: ocr.sha256.to_hex(),
                ocr_plain_text: "Croissant 4.50 EUR".to_owned(),
            }],
            fields: vec![
                NewExtractedField {
                    field_kind: "total_amount".to_owned(),
                    currency_code: Some("EUR".to_owned()),
                    amount_minor_units: Some(450),
                    decimal_scale: Some(2),
                    norm_date: None,
                    norm_code: None,
                    page_num: 1,
                    ocr_token_start: 1,
                    ocr_token_end: 1,
                    verbatim_ocr_span: "4.50".to_owned(),
                    validator_passed: "UNVERIFIED_KEYWORD_PREFILL".to_owned(),
                    status: ExtractionStatus::CandidatePrefill,
                },
                NewExtractedField {
                    field_kind: "glare_hazard".to_owned(),
                    currency_code: None,
                    amount_minor_units: None,
                    decimal_scale: None,
                    norm_date: None,
                    norm_code: None,
                    page_num: 1,
                    ocr_token_start: -1,
                    ocr_token_end: -1,
                    verbatim_ocr_span: String::new(),
                    validator_passed: "GLARE_OCCLUDED_OVERRIDE_NEEDS_REVIEW".to_owned(),
                    status: ExtractionStatus::NeedsReview,
                },
            ],
            barcodes: vec![NewBarcodeRecord {
                page_num: 1,
                symbology: "EAN_13".to_owned(),
                raw_payload: "4006381333931".to_owned(),
                norm_payload: "4006381333931".to_owned(),
                has_mandatory_checksum: true,
                parity_verified: true,
                raw_bytes: None,
            }],
            now_ms: 1000,
        },
    )?;
    Ok(pdf.blob_path)
}

#[test]
fn gallery_curation_field_review_and_secure_delete_roundtrip() {
    let dir = std::env::temp_dir().join(format!("macrodoc_curation_{}", std::process::id()));
    std::fs::remove_dir_all(&dir).ok();
    let cas = CasStore::new(&dir).unwrap();
    let mut conn = open_vault_db(&dir.join("db/macrodoc.sqlite"), &[0x77u8; 32]).unwrap();
    let k_cas = [0x88u8; 32];
    let doc_id = "01JCURATE00000000000000001".to_owned();
    let pdf_blob_path = seed_sample_receipt(&mut conn, &cas, &k_cas, &doc_id).unwrap();

    let page = query_documents(
        &conn,
        &DocumentQueryFilter {
            needs_review_only: true,
            min_amount_minor: Some(400),
            currency: Some("eur".to_owned()),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(page.items.len(), 1);
    assert_eq!(
        page.items[0].primary_total_display.as_deref(),
        Some("EUR 4.50")
    );
    assert!(page.items[0].needs_review);
    assert!(!page.items[0].has_page1_preview);

    // Update metadata without touching frozen sync_filename_stem.
    let updated = update_document_metadata(
        &mut conn,
        &doc_id,
        &MetadataUpdateRequest {
            title: Some("Boulangerie Paris".to_owned()),
            doc_date: Some("2026-12-11".to_owned()),
            tags: Some(vec![OCR_REVIEW_NEEDED_TAG.to_owned(), "travel".to_owned()]),
            ..Default::default()
        },
        2000,
    )
    .unwrap();
    assert_eq!(updated.title, "Boulangerie Paris");
    assert_eq!(
        updated.sync_filename_stem.as_deref(),
        Some("2026-12-10_corner-bakery-receipt")
    );
    assert_eq!(
        suggest_clean_share_filename(&updated.title, &updated.doc_date),
        "2026-12-11_Boulangerie-Paris.pdf"
    );

    // Dismiss glare hazard -> clears macrodoc:ocr-review-needed tag automatically.
    let hazard_id = updated
        .fields
        .iter()
        .find(|f| f.field_kind == "glare_hazard")
        .unwrap()
        .field_id;
    let reviewed = review_extracted_field(
        &mut conn,
        &doc_id,
        hazard_id,
        &FieldReviewAction::Dismiss,
        3000,
    )
    .unwrap();
    assert!(!reviewed.needs_review);
    assert!(!reviewed.tags.iter().any(|t| t == OCR_REVIEW_NEEDED_TAG));

    // An edited total replaces the amount behind the display and the filter; "Confirm" keeps it.
    let total_id = updated
        .fields
        .iter()
        .find(|f| f.field_kind == "total_amount")
        .unwrap()
        .field_id;
    let edit = FieldReviewAction::Edit {
        value: "1.234,50 €".to_owned(),
    };
    for action in [edit, FieldReviewAction::Confirm] {
        review_extracted_field(&mut conn, &doc_id, total_id, &action, 3500).unwrap();
        let filter = DocumentQueryFilter {
            min_amount_minor: Some(100_000),
            ..Default::default()
        };
        let page = query_documents(&conn, &filter).unwrap();
        assert_eq!(
            page.items[0].primary_total_display.as_deref(),
            Some("EUR 1234.50")
        );
    }

    let bad_date = MetadataUpdateRequest {
        doc_date: Some("2026-99-99".to_owned()),
        ..Default::default()
    };
    update_document_metadata(&mut conn, &doc_id, &bad_date, 3600).unwrap_err();

    // Delete document -> tombstones CAS blobs, removes files on disk, wipes FTS hits.
    let del = delete_document(&mut conn, &cas, &doc_id, 4000).unwrap();
    assert!(del.deleted);
    assert_eq!(del.tombstoned_blobs, 2);
    assert!(!pdf_blob_path.exists());
    let after = query_documents(
        &conn,
        &DocumentQueryFilter {
            query: "Boulangerie".to_owned(),
            ..Default::default()
        },
    )
    .unwrap();
    assert!(after.items.is_empty());

    std::fs::remove_dir_all(&dir).ok();
}
