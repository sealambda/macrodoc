// SPDX-License-Identifier: MPL-2.0

use std::ffi::CString;
use std::os::fd::AsRawFd;

use crate::frame_plane::{macrodoc_vault_stream_pdf_to_fd, read_while_unlocked};
use crate::{
    FfiControlError, FfiDocumentQueryFilter, FfiSaveBatchSpec, FfiSyncJobState, FfiSyncTargetKind,
    FfiSyncTargetRef, MODELS_ROOT_TEST_MUTEX, macrodoc_control_create_paperless_tag_approved,
    macrodoc_control_delete_document, macrodoc_control_drain_hpke_ingress,
    macrodoc_control_drain_hpke_ingress_dir, macrodoc_control_export_recovery_backup,
    macrodoc_control_flush_outbox, macrodoc_control_ingress_public_key,
    macrodoc_control_list_outbox_jobs, macrodoc_control_lock_vault,
    macrodoc_control_preview_git_inbox_relpath, macrodoc_control_query_documents,
    macrodoc_control_restore_recovery_backup, macrodoc_control_save_batch,
    macrodoc_control_sweep_orphans, macrodoc_control_sync_capabilities,
};

#[expect(
    unsafe_code,
    reason = "Test helper invokes exported C ABI macrodoc_vault_stream_pdf_to_fd"
)]
fn stream_vault_pdf_to_path(
    vault_root: &str,
    doc_id: &str,
    out_path: &std::path::Path,
    scrub: u32,
) -> usize {
    let f = std::fs::File::create(out_path).unwrap();
    let root_c = CString::new(vault_root).unwrap();
    let id_c = CString::new(doc_id).unwrap();
    // SAFETY: `root_c` and `id_c` are NUL-terminated UTF-8 and `f` is a writable open FD.
    let rc = unsafe {
        macrodoc_vault_stream_pdf_to_fd(root_c.as_ptr(), id_c.as_ptr(), f.as_raw_fd(), scrub)
    };
    assert_eq!(rc, 0, "macrodoc_vault_stream_pdf_to_fd failed with {rc}");
    std::fs::metadata(out_path).unwrap().len() as usize
}

use super::{
    TempTestDir, TestVaultEnv, capture_single_barcode_page, init_test_vault_and_outbox,
    read_vault_bytes,
};

fn exercise_paperless_mock_flush(
    vault_root_str: &str,
    outbox_root_str: &str,
    deterministic_filename: &str,
) {
    use wiremock::matchers::{method, path, query_param};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    let rt = tokio::runtime::Runtime::new().unwrap();
    rt.block_on(async {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/api/"))
            .respond_with(
                ResponseTemplate::new(200)
                    .insert_header("X-Api-Version", "10")
                    .insert_header("X-Version", "2.19.0")
                    .set_body_json(serde_json::json!({})),
            )
            .mount(&server)
            .await;
        Mock::given(method("POST"))
            .and(path("/api/documents/post_document/"))
            .respond_with(ResponseTemplate::new(200).set_body_string("\"task-ffi-1\""))
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/api/tasks/"))
            .and(query_param("task_id", "task-ffi-1"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "count": 1,
                "results": [{
                    "id": 701,
                    "task_id": "task-ffi-1",
                    "task_file_name": deterministic_filename,
                    "task_type": "consume_file",
                    "status": "success",
                    "result_data": {"document_id": 901, "duplicate_of": null, "error_message": null},
                    "related_document_ids": [901]
                }]
            })))
            .mount(&server)
            .await;
        Mock::given(method("POST"))
            .and(path("/api/tasks/acknowledge/"))
            .respond_with(
                ResponseTemplate::new(200).set_body_json(serde_json::json!({"result": 1})),
            )
            .mount(&server)
            .await;
        Mock::given(method("POST"))
            .and(path("/api/tags/"))
            .respond_with(
                ResponseTemplate::new(201)
                    .set_body_json(serde_json::json!({"id": 77, "name": "tax-approved"})),
            )
            .mount(&server)
            .await;

        let target_json = serde_json::json!([{
            "target_id": "paperless-home",
            "kind": "paperless_ngx",
            "base_url": server.uri(),
            "auth_token": "tok-test",
            "allow_loopback_for_test": true,
            "allow_insecure_http_for_test": true
        }])
        .to_string();

        let offline_res = macrodoc_control_flush_outbox(
            vault_root_str.to_owned(),
            outbox_root_str.to_owned(),
            target_json.clone(),
            false,
            true,
            false,
        )
        .unwrap();
        assert_eq!(
            offline_res.attempted_count, 0,
            "offline flush must not dispatch"
        );

        let flush_res = macrodoc_control_flush_outbox(
            vault_root_str.to_owned(),
            outbox_root_str.to_owned(),
            target_json.clone(),
            true,
            true,
            false,
        )
        .unwrap();
        assert_eq!(flush_res.succeeded_count, 1);

        let tag_id =
            macrodoc_control_create_paperless_tag_approved(target_json, "tax-approved".to_owned())
                .unwrap();
        assert_eq!(tag_id, 77);
    });
}

fn exercise_recovery_backup_roundtrip(
    tmp: &TempTestDir,
    env: &TestVaultEnv,
    k_vault_raw: [u8; 32],
) {
    let rec_hex = "ab".repeat(32);
    let backup_path = tmp.join("vault.mdocbackup");
    macrodoc_control_export_recovery_backup(
        env.vault_root_str.clone(),
        rec_hex.clone(),
        backup_path.to_string_lossy().into_owned(),
    )
    .unwrap();
    assert!(backup_path.is_file());

    macrodoc_control_lock_vault(env.vault_root_str.clone()).unwrap();
    std::fs::remove_dir_all(env.vault_root.join("db")).ok();
    std::fs::remove_dir_all(env.vault_root.join("cas")).ok();

    assert!(
        macrodoc_control_restore_recovery_backup(
            env.vault_root_str.clone(),
            "cd".repeat(32),
            backup_path.to_string_lossy().into_owned(),
        )
        .is_err()
    );
    let restored = macrodoc_control_restore_recovery_backup(
        env.vault_root_str.clone(),
        rec_hex,
        backup_path.to_string_lossy().into_owned(),
    )
    .unwrap();
    assert!(restored.has_vault_db);
    assert!(restored.cas_blob_count >= 3);
    assert_eq!(restored.k_vault_bytes, k_vault_raw.to_vec());

    let post_hits = macrodoc_control_query_documents(
        env.vault_root_str.clone(),
        FfiDocumentQueryFilter {
            query: "Acme".to_owned(),
            limit: 10,
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(post_hits.items.len(), 1);
}

#[test]
fn exercises_wired_phase1_control_plane_commit_flush_hpke_and_recovery_backup() {
    let _guard = MODELS_ROOT_TEST_MUTEX.lock().unwrap();
    let tmp = TempTestDir::new("macrodoc_ffi_phase1_control");
    std::fs::create_dir_all(tmp.join("vault/staged_ingress")).unwrap();
    std::fs::create_dir_all(tmp.join("models")).unwrap();

    let k_vault_raw = [0x33u8; 32];
    let env = init_test_vault_and_outbox(
        tmp.path(),
        "0195a3b0111170008000abcdef012345",
        k_vault_raw,
        [0x42u8; 32],
    );
    let pk_ingress: [u8; 32] = macrodoc_control_ingress_public_key(env.vault_root_str.clone())
        .unwrap()
        .try_into()
        .unwrap();

    let (eng, _surf) = capture_single_barcode_page(&tmp.join("capture_spool"));
    assert!(matches!(
        macrodoc_control_save_batch(
            eng.raw_handle(),
            env.vault_root_str.clone(),
            Some(env.outbox_root_str.clone()),
            FfiSaveBatchSpec {
                batch_uuid: "../evil".to_owned(),
                title: "Evil".to_owned(),
                doc_date_iso: "2026-12-11".to_owned(),
                sync_target: Some(FfiSyncTargetRef {
                    target_id: "paperless-home".to_owned(),
                    target_kind: FfiSyncTargetKind::PaperlessNgx,
                }),
                locale_currency: Some("USD".to_owned()),
                locale_hint_dmy: None,
                origin: None,
            },
        ),
        Err(FfiControlError::InvalidIdentifier(_))
    ));

    let spec = FfiSaveBatchSpec {
        batch_uuid: "batch-uuid-01TEST".to_owned(),
        title: "Acme Hardware Receipt".to_owned(),
        doc_date_iso: "2026-12-11".to_owned(),
        sync_target: Some(FfiSyncTargetRef {
            target_id: "paperless-home".to_owned(),
            target_kind: FfiSyncTargetKind::PaperlessNgx,
        }),
        locale_currency: Some("USD".to_owned()),
        locale_hint_dmy: None,
        origin: None,
    };
    let committed = macrodoc_control_save_batch(
        eng.raw_handle(),
        env.vault_root_str.clone(),
        Some(env.outbox_root_str.clone()),
        spec.clone(),
    )
    .unwrap();
    assert!(committed.staging_wiped);
    let retried = macrodoc_control_save_batch(
        eng.raw_handle(),
        env.vault_root_str.clone(),
        Some(env.outbox_root_str.clone()),
        spec,
    )
    .unwrap();
    assert_eq!(retried.doc_id, committed.doc_id);
    assert_eq!(retried.job_id, committed.job_id);
    assert_eq!(retried.pdf_sha256, committed.pdf_sha256);
    drop(eng);

    let hits = macrodoc_control_query_documents(
        env.vault_root_str.clone(),
        FfiDocumentQueryFilter {
            query: "Acme".to_owned(),
            limit: 10,
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(hits.items.len(), 1);
    assert_eq!(hits.items[0].doc_id, committed.doc_id);

    exercise_paperless_mock_flush(
        &env.vault_root_str,
        &env.outbox_root_str,
        committed.deterministic_filename.as_deref().unwrap(),
    );

    let sample_pdf = stream_vault_pdf_to_path(
        &env.vault_root_str,
        &committed.doc_id,
        &tmp.join("export_check.pdf"),
        0,
    );
    assert!(sample_pdf > 0);
    let import_hpke = env.outbox_root.join("staged_ingress/import_01TEST.hpke");
    std::fs::create_dir_all(import_hpke.parent().unwrap()).unwrap();
    let mut src_f = std::fs::File::open(tmp.join("export_check.pdf")).unwrap();
    let mut dst_f = std::fs::File::create(&import_hpke).unwrap();
    macrodoc_vault::seal_fd_hpke(&mut src_f, &pk_ingress, &mut dst_f).unwrap();
    assert_eq!(
        macrodoc_control_drain_hpke_ingress(
            env.vault_root_str.clone(),
            env.outbox_root_str.clone(),
        )
        .unwrap(),
        1
    );

    exercise_recovery_backup_roundtrip(&tmp, &env, k_vault_raw);

    let caps_v219 = macrodoc_control_sync_capabilities(Some("2.19.0".to_owned()));
    assert_eq!(caps_v219.paperless_max_api_version, 10);
    assert!(caps_v219.paperless_inline_custom_fields_supported);
    let git_path = macrodoc_control_preview_git_inbox_relpath(
        "2026-12-11".to_owned(),
        "Acme Hardware".to_owned(),
        "aa".repeat(32),
        false,
    )
    .unwrap();
    assert_eq!(
        git_path,
        "inbox/2026/12/2026-12-11_acme-hardware_aaaaaaaa.pdf"
    );
}

fn read_verified_preview_and_pdf(env: &TestVaultEnv, doc_id: &str) -> Vec<u8> {
    use macrodoc_imaging::Sha256Digest;
    use macrodoc_vault::{CasStore, decode_webp_preview, open_vault_db};

    let conn = open_vault_db(&env.vault_root.join("db/macrodoc.sqlite"), &env.k_db).unwrap();
    let prev_hex: String = conn
        .query_row(
            "SELECT preview_sha256 FROM document_pages WHERE doc_id = ?1 LIMIT 1",
            [doc_id],
            |r| r.get(0),
        )
        .unwrap();
    let pdf_hex: String = conn
        .query_row(
            "SELECT pdf_sha256 FROM documents WHERE doc_id = ?1 LIMIT 1",
            [doc_id],
            |r| r.get(0),
        )
        .unwrap();
    let cas = CasStore::new(&env.vault_root).unwrap();
    let webp = cas
        .read_blob(
            &conn,
            &env.k_cas,
            &Sha256Digest::from_hex(&prev_hex).unwrap(),
        )
        .unwrap();
    let (pw, ph, pixels, has_alpha) = decode_webp_preview(&webp).unwrap();
    assert!(!has_alpha);
    assert!(
        pw > 16 && ph > 16,
        "expected real hayro preview, got {pw}x{ph}"
    );
    assert!(pixels.windows(3).any(|px| px[0] < 180));
    cas.read_blob(
        &conn,
        &env.k_cas,
        &Sha256Digest::from_hex(&pdf_hex).unwrap(),
    )
    .unwrap()
}

#[test]
fn lock_during_a_vault_read_withholds_the_bytes() {
    let tmp = TempTestDir::new("macrodoc_ffi_lock_during_read");
    let env = init_test_vault_and_outbox(
        tmp.path(),
        "0195a3b0111170008000abcdef012347",
        [0x57u8; 32],
        [0x67u8; 32],
    );
    let read = |lock: bool| {
        read_while_unlocked(&env.vault_root_str, |_, _, _| {
            if lock {
                macrodoc_control_lock_vault(env.vault_root_str.clone()).unwrap();
            }
            Ok("plaintext")
        })
    };
    assert_eq!(read(false), Ok("plaintext"));
    assert_eq!(read(true), Err(-5));
    assert_eq!(read_vault_bytes(&env.vault_root_str, "doc", None), Err(-5));
}

#[test]
fn drain_hpke_ingress_dir_export_vault_pdf_and_sweep_orphans() {
    let tmp = TempTestDir::new("macrodoc_ffi_ingress_exp");
    let container_root = tmp.join("container");
    let app_group_ingress = tmp.join("app_group_shared/staged_ingress");
    std::fs::create_dir_all(container_root.join("vault/staging")).unwrap();
    std::fs::create_dir_all(container_root.join("staged_ingress")).unwrap();
    std::fs::create_dir_all(&app_group_ingress).unwrap();

    let env = init_test_vault_and_outbox(
        &container_root,
        "0195a3b0111170008000abcdef012346",
        [0x55u8; 32],
        [0x66u8; 32],
    );

    let _guard = MODELS_ROOT_TEST_MUTEX.lock().unwrap();
    let (eng, _surf) = capture_single_barcode_page(&tmp.join("capture_spool"));
    let committed = macrodoc_control_save_batch(
        eng.raw_handle(),
        env.vault_root_str.clone(),
        Some(env.outbox_root_str.clone()),
        FfiSaveBatchSpec {
            batch_uuid: "batch-prev-uuid".to_owned(),
            title: "Preview Check".to_owned(),
            doc_date_iso: "2026-12-12".to_owned(),
            sync_target: Some(FfiSyncTargetRef {
                target_id: "preview-target".to_owned(),
                target_kind: FfiSyncTargetKind::PaperlessNgx,
            }),
            locale_currency: None,
            locale_hint_dmy: None,
            origin: None,
        },
    )
    .unwrap();
    drop(eng);

    let sample_pdf = read_verified_preview_and_pdf(&env, &committed.doc_id);
    let exported_path = tmp.join("exported_from_vault.pdf");
    let n_bytes =
        stream_vault_pdf_to_path(&env.vault_root_str, &committed.doc_id, &exported_path, 0);
    assert_eq!(n_bytes, sample_pdf.len());
    assert_eq!(std::fs::read(&exported_path).unwrap(), sample_pdf);
    let read = |page| read_vault_bytes(&env.vault_root_str, &committed.doc_id, page);
    assert_eq!(read(None).unwrap(), sample_pdf);
    assert!(read(Some(1)).unwrap().starts_with(b"RIFF"));
    assert_eq!(read(Some(2)), Err(-3));

    std::fs::write(env.vault_root.join("staging/orphan_chk.part"), b"partial").unwrap();
    let sweep =
        macrodoc_control_sweep_orphans(env.vault_root_str.clone(), env.outbox_root_str.clone(), 0)
            .unwrap();
    assert_eq!(sweep.staging_files_removed, 1);

    let pk: [u8; 32] = macrodoc_control_ingress_public_key(env.vault_root_str.clone())
        .unwrap()
        .try_into()
        .unwrap();
    let src_pdf = tmp.join("src_import.pdf");
    std::fs::write(&src_pdf, &sample_pdf).unwrap();
    for dest in [
        container_root.join("staged_ingress/import_01PARENT.hpke"),
        app_group_ingress.join("import_01APPGROUP.hpke"),
    ] {
        let mut sf = std::fs::File::open(&src_pdf).unwrap();
        let mut df = std::fs::File::create(&dest).unwrap();
        macrodoc_vault::seal_fd_hpke(&mut sf, &pk, &mut df).unwrap();
    }

    assert_eq!(
        macrodoc_control_drain_hpke_ingress(
            env.vault_root_str.clone(),
            env.outbox_root_str.clone(),
        )
        .unwrap(),
        1
    );
    assert_eq!(
        macrodoc_control_drain_hpke_ingress_dir(
            env.vault_root_str.clone(),
            env.outbox_root_str.clone(),
            app_group_ingress.to_string_lossy().into_owned(),
        )
        .unwrap(),
        1
    );

    let sync_jobs = || macrodoc_control_list_outbox_jobs(env.outbox_root_str.clone()).unwrap();
    assert_eq!(sync_jobs()[0].state, FfiSyncJobState::ReadyForSync);
    let deleted = macrodoc_control_delete_document(env.vault_root_str.clone(), committed.doc_id);
    assert!(deleted.unwrap().deleted);
    assert_eq!(sync_jobs()[0].state, FfiSyncJobState::Cancelled);
}

#[test]
fn save_batch_populates_ocr_pending_or_text_without_global_cache() {
    use macrodoc_vault::open_vault_db;

    let _guard = MODELS_ROOT_TEST_MUTEX.lock().unwrap();
    let tmp = TempTestDir::new("macrodoc_ffi_ocr_handoff");
    let env = init_test_vault_and_outbox(
        tmp.path(),
        "0195a3b0111170008000abcdef012348",
        [0x74u8; 32],
        [0x75u8; 32],
    );

    let (eng, _surf) = capture_single_barcode_page(&tmp.join("spool"));
    let committed = macrodoc_control_save_batch(
        eng.raw_handle(),
        env.vault_root_str,
        None,
        FfiSaveBatchSpec {
            batch_uuid: "batch-ocr-uuid".to_owned(),
            title: "Untitled Scan".to_owned(),
            doc_date_iso: "2026-12-12".to_owned(),
            sync_target: None,
            locale_currency: Some("EUR".to_owned()),
            locale_hint_dmy: Some(true),
            origin: None,
        },
    )
    .unwrap();
    assert!(
        committed.job_id.is_none(),
        "local-first save must not enqueue an outbox job"
    );
    drop(eng);

    let conn = open_vault_db(&env.vault_root.join("db/macrodoc.sqlite"), &env.k_db).unwrap();
    let (has_pending_tag, bc_count): (i64, i64) = conn
        .query_row(
            "SELECT
                EXISTS(SELECT 1 FROM document_tags t WHERE t.doc_id = d.doc_id AND t.tag = ?2),
                (SELECT count(*) FROM document_barcodes b WHERE b.doc_id = d.doc_id)
             FROM documents d WHERE d.doc_id = ?1",
            macrodoc_vault::rusqlite::params![&committed.doc_id, macrodoc_engine::OCR_PENDING_TAG],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .unwrap();
    assert!(has_pending_tag != 0 || bc_count >= 1);
    assert!(bc_count >= 1, "decoded EAN-13 barcode must be indexed");
}
