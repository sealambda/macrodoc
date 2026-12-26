// SPDX-License-Identifier: MPL-2.0

use macrodoc_vault::{
    RecoveryKey, VAULT_SCHEMA_VERSION, VaultSessionKeyring, export_encrypted_backup_from_paths,
    open_vault_db,
};
use zeroize::Zeroizing;

use crate::sync_paperless::PaperlessError;

use super::git_delivery::{reject_unsupported_git_transport, sanitize_target_id_segment};
use super::sync::classify_paperless_error;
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
