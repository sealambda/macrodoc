// SPDX-License-Identifier: MPL-2.0

use std::ffi::CString;
use std::os::fd::AsRawFd;

use crate::frame_plane::{
    macrodoc_vault_store_page_preview_rgba8, macrodoc_vault_stream_pdf_to_fd,
};
use crate::{
    FfiDocumentOrigin, FfiDocumentQueryFilter, FfiMetadataUpdateRequest, FfiSaveBatchSpec,
    FfiSyncTargetKind, FfiSyncTargetRef, MODELS_ROOT_TEST_MUTEX, macrodoc_control_delete_document,
    macrodoc_control_enqueue_document_sync, macrodoc_control_get_document_detail,
    macrodoc_control_list_outbox_jobs, macrodoc_control_list_vault_tags,
    macrodoc_control_lock_vault, macrodoc_control_query_documents, macrodoc_control_save_batch,
    macrodoc_control_suggest_share_filename, macrodoc_control_unlock_vault,
    macrodoc_control_update_document_metadata,
};

use super::{
    TempTestDir, TestFrameEngine, TestHardwareSurface, capture_single_barcode_page,
    copy_mapped_rgba, init_test_vault_and_outbox, make_nv12_frame, read_vault_bytes,
    synthesize_document_nv12,
};

#[expect(
    unsafe_code,
    reason = "Tests exported vault data-plane C ABI functions"
)]
fn stream_vault_pdf_bytes(
    vault_root: &str,
    doc_id: &str,
    out_path: &std::path::Path,
    scrub_mode: u32,
) -> Vec<u8> {
    let f = std::fs::File::create(out_path).unwrap();
    let r = CString::new(vault_root).unwrap();
    let d = CString::new(doc_id).unwrap();
    // SAFETY: NUL-terminated UTF-8 strings and valid open writable FD.
    let rc = unsafe {
        macrodoc_vault_stream_pdf_to_fd(r.as_ptr(), d.as_ptr(), f.as_raw_fd(), scrub_mode)
    };
    assert_eq!(rc, 0);
    std::fs::read(out_path).unwrap()
}

#[expect(
    unsafe_code,
    reason = "Tests exported vault preview data-plane C ABI functions"
)]
fn roundtrip_preview_c_abi(vault_root: &str, doc_id: &str) {
    let r = CString::new(vault_root).unwrap();
    let d = CString::new(doc_id).unwrap();
    let before = read_vault_bytes(vault_root, doc_id, Some(1)).unwrap();

    let rgba = vec![180u8; 32 * 32 * 4];
    // SAFETY: Valid NUL-terminated strings and `rgba` has 32*32*4 readable bytes.
    let store_rc = unsafe {
        macrodoc_vault_store_page_preview_rgba8(r.as_ptr(), d.as_ptr(), 1, rgba.as_ptr(), 32, 32)
    };
    assert_eq!(store_rc, 0);
    let after = read_vault_bytes(vault_root, doc_id, Some(1)).unwrap();
    assert_ne!(before, after, "the stored preview replaces the old one");
}

fn assert_clean_share_and_lock(
    tmp: &TempTestDir,
    vault_root: &str,
    doc_id: &str,
    k_vault: [u8; 32],
) {
    let orig_pdf = stream_vault_pdf_bytes(vault_root, doc_id, &tmp.join("orig.pdf"), 0);
    let clean_pdf = stream_vault_pdf_bytes(vault_root, doc_id, &tmp.join("clean.pdf"), 1);
    assert!(
        orig_pdf
            .windows(b"macrodoc.json".len())
            .any(|w| w == b"macrodoc.json"),
        "original vault PDF must keep macrodoc.json /AF"
    );
    assert!(
        !clean_pdf
            .windows(b"macrodoc.json".len())
            .any(|w| w == b"macrodoc.json"),
        "clean-share PDF must strip macrodoc.json /AF"
    );
    assert!(
        !clean_pdf
            .windows(b"Macrodoc".len())
            .any(|w| w == b"Macrodoc"),
        "clean-share PDF must not leak 'Macrodoc'"
    );
    roundtrip_preview_c_abi(vault_root, doc_id);

    assert_eq!(read_vault_bytes(vault_root, doc_id, None), Ok(orig_pdf));
    macrodoc_control_lock_vault(vault_root.to_owned()).unwrap();
    assert_eq!(read_vault_bytes(vault_root, doc_id, None), Err(-5));
    assert_eq!(read_vault_bytes(vault_root, doc_id, Some(1)), Err(-5));

    macrodoc_control_unlock_vault(
        vault_root.to_owned(),
        "0195a3b0111170008000abcdef019999".to_owned(),
        k_vault.to_vec(),
    )
    .unwrap();
}

#[test]
fn local_first_gallery_clean_share_lock_and_frozen_sync_stem() {
    let _guard = MODELS_ROOT_TEST_MUTEX.lock().unwrap();
    let tmp = TempTestDir::new("macrodoc_ffi_m2_vault_dp");
    let k_vault = [0x44u8; 32];
    let env = init_test_vault_and_outbox(
        tmp.path(),
        "0195a3b0111170008000abcdef019999",
        k_vault,
        [0x45u8; 32],
    );

    let (eng, _surf) = capture_single_barcode_page(&tmp.join("spool"));
    let committed = macrodoc_control_save_batch(
        eng.raw_handle(),
        env.vault_root_str.clone(),
        None,
        FfiSaveBatchSpec {
            batch_uuid: "batch-local-only-01".to_owned(),
            title: "Original Bakery".to_owned(),
            doc_date_iso: "2026-12-10".to_owned(),
            sync_target: None,
            locale_currency: Some("EUR".to_owned()),
            locale_hint_dmy: Some(true),
            origin: Some(FfiDocumentOrigin::Scan),
        },
    )
    .unwrap();
    drop(eng);
    assert!(committed.job_id.is_none());
    assert!(
        macrodoc_control_list_outbox_jobs(env.outbox_root_str.clone())
            .unwrap()
            .is_empty()
    );

    // Gallery query, tags, detail, metadata edit (sync_filename_stem stays frozen!).
    let gallery = macrodoc_control_query_documents(
        env.vault_root_str.clone(),
        FfiDocumentQueryFilter {
            limit: 20,
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(gallery.items.len(), 1);
    assert!(gallery.items[0].has_page1_preview);

    let updated = macrodoc_control_update_document_metadata(
        env.vault_root_str.clone(),
        committed.doc_id.clone(),
        FfiMetadataUpdateRequest {
            title: Some("Renamed Bakery".to_owned()),
            doc_date: Some("2026-12-12".to_owned()),
            tags: Some(vec!["receipts".to_owned()]),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(updated.title, "Renamed Bakery");
    assert_eq!(
        updated.sync_filename_stem.as_deref(),
        Some("2026-12-10_original-bakery")
    );
    assert!(
        macrodoc_control_list_vault_tags(env.vault_root_str.clone())
            .unwrap()
            .contains(&"receipts".to_owned())
    );
    assert_eq!(
        macrodoc_control_suggest_share_filename(updated.title.clone(), updated.doc_date.clone()),
        "2026-12-12_Renamed-Bakery.pdf"
    );

    // Enqueue sync later -> uses frozen stem (`2026-12-10_original-bakery`), not renamed date/title!
    let job = macrodoc_control_enqueue_document_sync(
        env.vault_root_str.clone(),
        env.outbox_root_str.clone(),
        committed.doc_id.clone(),
        FfiSyncTargetRef {
            target_id: "paperless-home".to_owned(),
            target_kind: FfiSyncTargetKind::PaperlessNgx,
        },
    )
    .unwrap();
    assert!(
        job.deterministic_filename
            .starts_with("2026-12-10_original-bakery_"),
        "expected frozen sync stem, got {}",
        job.deterministic_filename
    );

    assert_clean_share_and_lock(&tmp, &env.vault_root_str, &committed.doc_id, k_vault);
    let del =
        macrodoc_control_delete_document(env.vault_root_str.clone(), committed.doc_id.clone())
            .unwrap();
    assert!(del.deleted);
    assert!(
        macrodoc_control_get_document_detail(env.vault_root_str, committed.doc_id)
            .unwrap()
            .is_none()
    );
}

#[test]
fn hold_to_compare_and_imported_rgba8_ingest_work_pixel_aligned() {
    let tmp = TempTestDir::new("macrodoc_ffi_compare_img");
    let (w, h) = (640u32, 480u32);
    let (y_plane, uv_plane) = synthesize_document_nv12(w, h);
    let surf = TestHardwareSurface::new_nv12(w, h, &y_plane, &uv_plane);
    let eng = TestFrameEngine::new(tmp.path());

    let frame = make_nv12_frame(surf.as_ptr(), w, h, 6_000_000);
    let (rc, page_id) = eng.submit_still(1, &frame);
    assert_eq!(rc, 0);

    let (rc_b, ptr_b, wb, hb) = eng.map_compare(page_id, true);
    assert_eq!(rc_b, 0);
    let before = copy_mapped_rgba(ptr_b, (wb * hb * 4) as usize);
    let (rc_a, ptr_a, wa, ha) = eng.map_compare(page_id, false);
    assert_eq!(rc_a, 0);
    assert_eq!((wb, hb), (wa, ha));
    let after = copy_mapped_rgba(ptr_a, (wa * ha * 4) as usize);
    assert_ne!(
        before, after,
        "Before (unnormalized) and After (enhanced) must differ"
    );
    assert_eq!(eng.release_compare(page_id), 0);

    // Imported EXIF-stripped RGBA8 image flows into batch review & Hold-to-Compare.
    let mut img = vec![235u8; 320 * 240 * 4];
    for row in 40..200 {
        for col in 60..260 {
            let off = (row * 320 + col) * 4;
            if (row % 20) < 6 {
                img[off] = 24;
                img[off + 1] = 24;
                img[off + 2] = 24;
            }
            img[off + 3] = 255;
        }
    }
    let (rc_imp, imp_page) = eng.ingest_imported_rgba8(2, &img, 320, 240);
    assert_eq!(rc_imp, 0);
    assert!(imp_page > page_id);
    let (rc_ib, _p, iw, ih) = eng.map_compare(imp_page, true);
    assert_eq!(rc_ib, 0);
    assert!(iw > 0 && ih > 0);
    assert_eq!(eng.release_compare(imp_page), 0);
}
