// SPDX-License-Identifier: MPL-2.0

use std::fs::File;
use std::path::Path;

use macrodoc_vault::hpke_ingress::seal_fd_hpke;
use macrodoc_vault::{
    ArtifactKind, CasStore, DocumentOrigin, HpkeKeypair, RecoveryKey, VAULT_SCHEMA_VERSION,
    VaultSessionKeyring, export_encrypted_backup_from_paths, open_vault_db,
};
use zeroize::Zeroizing;

use crate::image_import::{IMPORT_IMAGE_MAGIC, parse_import_image_blob};
use crate::page_pipeline::PipelineOutput;
use crate::sync_paperless::PaperlessError;
use crate::{OutboxJobState, OutboxManager, TargetKind};

use super::git_delivery::{reject_unsupported_git_transport, sanitize_target_id_segment};
use super::sync::{apply_outbox_delivery_outcome, classify_paperless_error};
use super::target_config::{JobDeliveryOutcome, SyncTargetConfig};
use super::*;

#[test]
fn target_id_sanitization_blocks_path_traversal() {
    assert_eq!(
        sanitize_target_id_segment("../../etc/passwd"),
        "______etc_passwd"
    );
    assert_eq!(sanitize_target_id_segment(".."), "default");
    assert_eq!(sanitize_target_id_segment("prod-git_01"), "prod-git_01");
}

#[test]
fn parse_uuid_16_accepts_only_32_hex_digits() {
    let expected = [
        0x01, 0x23, 0x45, 0x67, 0x89, 0xab, 0xcd, 0xef, 0x00, 0x11, 0x22, 0x33, 0x44, 0x55, 0x66,
        0x77,
    ];
    for valid in [
        "01234567-89ab-cdef-0011-223344556677",
        "0123456789ABCDEF0011223344556677",
    ] {
        assert_eq!(parse_uuid_16(valid).unwrap(), expected);
    }
    for invalid in [
        "+1".repeat(16),
        format!("+{}", "1".repeat(31)),
        "g".repeat(32),
        "1".repeat(31),
        "é".repeat(16),
    ] {
        assert!(parse_uuid_16(&invalid).is_err(), "accepted {invalid:?}");
    }
}

#[test]
fn utc_date_iso_handles_epoch_and_leap_day() {
    assert_eq!(utc_date_iso(0), "1970-01-01");
    assert_eq!(utc_date_iso(1_709_164_800), "2024-02-29");
    assert_eq!(utc_date_iso(1_796_947_200), "2026-12-11");
}

#[test]
fn git_ssh_transport_fails_with_clear_terminal_error() {
    let cfg = SyncTargetConfig {
        transport: "ssh".to_owned(),
        ..SyncTargetConfig::default()
    };
    let outcome = reject_unsupported_git_transport(&cfg)
        .expect("SSH transport must be rejected deterministically");
    assert!(matches!(
        outcome,
        JobDeliveryOutcome::Terminal {
            code: "GIT_UNSUPPORTED_TRANSPORT",
            ..
        }
    ));
}

#[test]
fn sweep_orphans_removes_old_staging_and_outbox_part_files() {
    let tmp =
        std::env::temp_dir().join(format!("macrodoc_ffi_sweep_orphans_{}", std::process::id()));
    std::fs::remove_dir_all(&tmp).ok();
    let vault_root = tmp.join("vault");
    let outbox_root = tmp.join("outbox_spool");
    std::fs::create_dir_all(vault_root.join("staging")).unwrap();
    std::fs::create_dir_all(outbox_root.join("jobs/job1")).unwrap();
    let part_cas = vault_root.join("staging/orphan.part");
    let stale_pdf = vault_root.join("staging/legacy.pdf");
    let part_outbox = outbox_root.join("jobs/job1/payload.sealed.part");
    std::fs::write(&part_cas, b"cas-part").unwrap();
    std::fs::write(&stale_pdf, b"legacy-pdf").unwrap();
    std::fs::write(&part_outbox, b"outbox-part").unwrap();

    let summary = sweep_orphans(&vault_root, &outbox_root, None, 0).unwrap();
    assert_eq!(summary.staging_files_removed, 2);
    assert_eq!(summary.outbox_part_files_removed, 1);
    assert!(!part_cas.exists());
    assert!(!stale_pdf.exists());
    assert!(!part_outbox.exists());
    std::fs::remove_dir_all(&tmp).ok();
}

#[test]
fn restore_keeps_the_current_vault_when_the_backup_has_another_schema_version() {
    let tmp = std::env::temp_dir().join(format!("macrodoc_restore_version_{}", std::process::id()));
    std::fs::remove_dir_all(&tmp).ok();
    let vault_root = tmp.join("vault");
    let db_path = vault_root.join("db/macrodoc.sqlite");
    let old_db_path = tmp.join("old.sqlite");
    let backup_path = tmp.join("old.mdocbackup");
    let recovery_key = RecoveryKey::from_bytes([0xAB; 32]);
    let vault_uuid_hex = "11".repeat(16);
    let vault_uuid = parse_uuid_16(&vault_uuid_hex).unwrap();
    let k_vault = [0x33; 32];
    let keyring = VaultSessionKeyring::unlock(vault_uuid, Zeroizing::new(k_vault));
    let k_db = keyring.k_db().unwrap();

    open_vault_db(&db_path, k_db).unwrap();
    open_vault_db(&old_db_path, k_db)
        .unwrap()
        .pragma_update(None, "user_version", VAULT_SCHEMA_VERSION - 1)
        .unwrap();
    export_encrypted_backup_from_paths(
        &recovery_key,
        &vault_uuid_hex,
        0,
        &k_vault,
        Some(&old_db_path),
        &[],
        &backup_path,
    )
    .unwrap();

    let restored = restore_recovery_backup(&vault_root, &recovery_key.to_hex(), &backup_path);
    open_vault_db(&db_path, k_db).unwrap();
    let err = restored.err().unwrap().to_string();
    assert!(err.contains("cannot open vault schema version"), "{err}");
    std::fs::remove_dir_all(&tmp).ok();
}

#[test]
fn paperless_429_and_503_honor_retry_after_header_and_clamp_to_24h() {
    let out_429 = classify_paperless_error(PaperlessError::HttpStatus {
        status: 429,
        body: "rate limited".to_owned(),
        retry_after: Some("90".to_owned()),
    });
    assert!(matches!(
        out_429,
        JobDeliveryOutcome::Deferred {
            retry_after_secs: Some(90),
            code: "PAPERLESS_HTTP_TRANSIENT",
            ..
        }
    ));

    let out_clamped = classify_paperless_error(PaperlessError::HttpStatus {
        status: 503,
        body: "maintenance".to_owned(),
        retry_after: Some("999999999".to_owned()),
    });
    assert!(matches!(
        out_clamped,
        JobDeliveryOutcome::Deferred {
            retry_after_secs: Some(86_400),
            code: "PAPERLESS_HTTP_TRANSIENT",
            ..
        }
    ));
}

const KEK_OUTBOX: [u8; 32] = [0x6b; 32];

fn unlocked_keyring() -> VaultSessionKeyring {
    VaultSessionKeyring::unlock([0x11; 16], Zeroizing::new([0x22; 32]))
}

fn save_one_page(root: &Path, batch_uuid: &str, target_id: Option<&str>) -> CommitSummary {
    let keyring = unlocked_keyring();
    let args = SaveBatchArgs {
        vault_root: &root.join("vault"),
        outbox_root: Some(&root.join("outbox")),
        k_db: keyring.k_db().unwrap(),
        k_cas: keyring.k_cas().unwrap(),
        kek_outbox: Some(&KEK_OUTBOX),
        batch_uuid,
        title: batch_uuid,
        doc_date_iso: "2026-12-11",
        sync_target: target_id.map(|id| SaveSyncTarget {
            target_id: id.to_owned(),
            target_kind: TargetKind::PaperlessNgx,
        }),
        origin: DocumentOrigin::Scan,
    };
    let output = PipelineOutput {
        pdf_bytes: format!("%PDF-1.7 {batch_uuid}").into_bytes(),
        spool_handles: Vec::new(),
        processed_tiles: 0,
        min_det_j: 1.0,
        boundary_simple: true,
        jbig2_roundtrip_xor_zero: true,
        decoded_barcodes: Vec::new(),
        extractions: Vec::new(),
        ocr_pending: false,
        tags: Vec::new(),
        page_ocr_texts: Vec::new(),
        page_ocr_tokens: Vec::new(),
        combined_ocr_text: String::new(),
    };
    save_batch(args, |_| Ok((output, Vec::new())), || {}).unwrap()
}

#[test]
fn backup_holds_only_used_blobs_and_fails_when_one_is_missing() {
    let tmp = std::env::temp_dir().join(format!("macrodoc_backup_blobs_{}", std::process::id()));
    std::fs::remove_dir_all(&tmp).ok();
    let saved = save_one_page(&tmp, "batch-a", None);
    let vault_root = tmp.join("vault");
    let keyring = unlocked_keyring();
    let cas = CasStore::new(&vault_root).unwrap();
    let mut conn = open_vault_db(
        &vault_root.join("db/macrodoc.sqlite"),
        keyring.k_db().unwrap(),
    )
    .unwrap();
    let k_cas = keyring.k_cas().unwrap();
    cas.commit_bytes(&mut conn, k_cas, ArtifactKind::ArchivalPdf, b"unused", 1)
        .unwrap();
    drop(conn);

    let recovery_hex = RecoveryKey::generate().unwrap().to_hex();
    let backup = tmp.join("vault.mdocbackup");
    export_recovery_backup(&vault_root, &keyring, &recovery_hex, &backup).unwrap();
    let (meta, _) = restore_recovery_backup(&tmp.join("new"), &recovery_hex, &backup).unwrap();
    assert_eq!(meta.cas_blob_count, 2, "the PDF and its OCR tokens");

    std::fs::remove_file(cas.blob_path_for_hex(&saved.pdf_sha256)).unwrap();
    export_recovery_backup(&vault_root, &keyring, &recovery_hex, &backup).unwrap_err();
    std::fs::remove_dir_all(&tmp).ok();
}

fn image_blob(width: u32, height: u32) -> Vec<u8> {
    let mut blob = IMPORT_IMAGE_MAGIC.to_vec();
    blob.extend_from_slice(&width.to_le_bytes());
    blob.extend_from_slice(&height.to_le_bytes());
    blob.resize(16 + (width * height * 3) as usize, 0xf0);
    blob
}

#[test]
fn image_blob_parser_checks_magic_size_and_length() {
    let blob = image_blob(16, 20);
    let (width, height, rgb8) = parse_import_image_blob(&blob).unwrap();
    assert_eq!((width, height, rgb8.len()), (16, 20, 960));

    parse_import_image_blob(&blob[..blob.len() - 1]).unwrap_err();
    parse_import_image_blob(&blob[..15]).unwrap_err();
    parse_import_image_blob(&image_blob(15, 20)).unwrap_err();
    let mut wrong_magic = blob.clone();
    wrong_magic[7] = b'2';
    parse_import_image_blob(&wrong_magic).unwrap_err();
    let mut too_many_pixels = blob;
    too_many_pixels[8..12].copy_from_slice(&8192u32.to_le_bytes());
    too_many_pixels[12..16].copy_from_slice(&8192u32.to_le_bytes());
    parse_import_image_blob(&too_many_pixels).unwrap_err();
}

#[test]
fn drain_goes_on_after_a_failed_import_and_quarantines_bad_images() {
    let tmp = std::env::temp_dir().join(format!("macrodoc_drain_{}", std::process::id()));
    std::fs::remove_dir_all(&tmp).ok();
    let (vault_root, outbox_root) = (tmp.join("vault"), tmp.join("outbox"));
    std::fs::create_dir_all(vault_root.join("db")).unwrap();
    let seed = [0x33; 32];
    let public_key = HpkeKeypair::from_seed_ikm(&seed).public_key_bytes();
    let seal = |root: &Path, blob: &[u8]| {
        let sealed_path = root.join("staged_ingress/import_img_1.hpke");
        std::fs::create_dir_all(sealed_path.parent().unwrap()).unwrap();
        let plain = tmp.join("plain");
        std::fs::write(&plain, blob).unwrap();
        let mut sealed = File::create(&sealed_path).unwrap();
        seal_fd_hpke(&mut File::open(&plain).unwrap(), &public_key, &mut sealed).unwrap();
        sealed_path
    };
    // The drain reads the vault directory first, so the good image fails before the bad one.
    let good = seal(&vault_root, &image_blob(64, 80));
    let bad = seal(&outbox_root, &image_blob(64, 80)[..99]);
    let spool_blocker = vault_root.join("staging");
    std::fs::write(&spool_blocker, b"").unwrap();

    let keyring = unlocked_keyring();
    let (k_db, k_cas) = (keyring.k_db().unwrap(), keyring.k_cas().unwrap());
    let drain = || drain_hpke_ingress(&vault_root, &outbox_root, k_db, k_cas, &seed);
    drain().unwrap_err();
    assert!(good.exists());
    assert!(!bad.exists() && bad.with_extension("hpke.quarantined").exists());

    std::fs::remove_file(&spool_blocker).unwrap();
    assert_eq!(drain().unwrap(), 1);
    assert!(!good.exists());
    std::fs::remove_dir_all(&tmp).ok();
}

#[test]
fn job_cancel_shreds_only_the_jobs_it_targets() {
    let tmp = std::env::temp_dir().join(format!("macrodoc_job_cancel_{}", std::process::id()));
    std::fs::remove_dir_all(&tmp).ok();
    let outbox_root = tmp.join("outbox");
    let deleted = save_one_page(&tmp, "deleted", Some("home"));
    let kept = save_one_page(&tmp, "kept", Some("home"));
    let legacy = save_one_page(&tmp, "legacy", Some("paperless-default"));
    let job = |saved: &CommitSummary| {
        let mgr = OutboxManager::open_readonly(&outbox_root, &outbox_root, "", &KEK_OUTBOX);
        let record = mgr.unwrap().get_job(saved.job_id.as_ref().unwrap());
        let record = record.unwrap();
        let sealed = outbox_root.join(&record.sealed_spool_relpath);
        (record.state, sealed.exists())
    };

    let cancelled = cancel_document_sync_jobs(&outbox_root, &KEK_OUTBOX, &deleted.doc_id);
    assert_eq!(cancelled.unwrap(), 1);
    assert_eq!(job(&deleted), (OutboxJobState::Cancelled, false));
    assert_eq!(job(&legacy), (OutboxJobState::ReadyForSync, true));

    let mut mgr = OutboxManager::open(&outbox_root, &outbox_root, "", &KEK_OUTBOX).unwrap();
    let record = mgr.get_job(deleted.job_id.as_ref().unwrap()).unwrap();
    let mut summary = FlushSummary {
        attempted_count: 1,
        succeeded_count: 0,
        deferred_count: 0,
        failed_count: 0,
    };
    let uploaded = JobDeliveryOutcome::Succeeded {
        remote_ref: "doc:1".to_owned(),
    };
    apply_outbox_delivery_outcome(&mut mgr, &record, uploaded, &mut summary).unwrap();
    assert_eq!(summary.succeeded_count, 0);
    assert_eq!(job(&deleted).0, OutboxJobState::Cancelled);
    drop(mgr);

    let cancelled = cancel_legacy_placeholder_outbox_jobs(&outbox_root, &KEK_OUTBOX);
    assert_eq!(cancelled.unwrap(), 1);
    assert_eq!(job(&legacy), (OutboxJobState::Cancelled, false));
    assert_eq!(job(&kept), (OutboxJobState::ReadyForSync, true));
    std::fs::remove_dir_all(&tmp).ok();
}
