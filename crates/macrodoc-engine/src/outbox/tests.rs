// SPDX-License-Identifier: MPL-2.0

use super::*;
use futures_util::StreamExt;
use macrodoc_vault::VaultSessionKeyring;
use zeroize::Zeroizing;

#[tokio::test]
async fn locked_vault_afu_outbox_streams_and_shreds_without_hpke_receipts() {
    let dir = std::env::temp_dir().join(format!("macrodoc_outbox_test_{}", std::process::id()));
    std::fs::remove_dir_all(&dir).ok();
    let spool_dir = dir.join("outbox_spool");
    let ingress_dir = dir.join("staged_ingress");

    let kek_outbox = [0x41u8; 32];

    // 1. Unlocked vault enqueues & pre-seals payload.sealed
    let mut vault_ring = VaultSessionKeyring::unlock([0x01u8; 16], Zeroizing::new([0x77u8; 32]));
    let mut outbox =
        OutboxManager::open(&spool_dir, &ingress_dir, "kek_outbox", &kek_outbox).unwrap();
    let payload = vec![0x5Au8; 150_000];
    let meta_sha = Sha256Digest([0x22u8; 32]);
    let meta = OutboxSyncMeta {
        title: "Acme Receipt".to_owned(),
        doc_date: "2026-12-11".to_owned(),
        tags: vec!["macrodoc:ocr-pending".to_owned()],
    };
    let job = outbox
        .enqueue_and_preseal(
            &kek_outbox,
            EnqueueOutboxRequest {
                doc_id: "01JDOC00000000000000000001",
                target_id: "paperless-home",
                target_kind: TargetKind::PaperlessNgx,
                canonical_meta_sha256: &meta_sha,
                deterministic_filename: "2026-12-11_acme_5a5a5a5a.pdf",
                payload_plaintext: &payload,
                sync_meta: Some(&meta),
                now_ms: 1_765_411_200_000,
            },
        )
        .unwrap();
    assert_eq!(job.state, OutboxJobState::ReadyForSync);
    assert_eq!(
        outbox
            .open_sealed_job_meta(&kek_outbox, &job.job_id, 1_765_411_200_500)
            .unwrap(),
        Some(meta)
    );

    // 2. Screen locks -> K_vault zeroed (AFU KEK_outbox still works!)
    assert!(vault_ring.on_screen_lock());

    assert!(
        NetworkCondition {
            connected: true,
            unmetered: false,
            under_vpn_tun0: true
        }
        .allows_payload(job.payload_bytes)
    );
    assert!(
        !NetworkCondition {
            connected: true,
            unmetered: false,
            under_vpn_tun0: true
        }
        .allows_payload(6 * 1024 * 1024)
    );

    // 3. Stream 64 KiB chunks while K_vault is zeroed
    outbox
        .transition_state(
            &job.job_id,
            OutboxJobState::Uploading,
            None,
            None,
            1_765_411_201_000,
            0,
        )
        .unwrap();
    let mut chunk_stream = outbox
        .open_sealed_chunk_stream(&kek_outbox, &job.job_id, 1_765_411_201_000)
        .unwrap();
    let mut collected = Vec::new();
    while let Some(chunk) = chunk_stream.next().await {
        collected.extend_from_slice(&chunk.unwrap());
    }
    assert_eq!(collected, payload);

    // Simulate crash with bytes_sent_on_wire > 0 -> must recover to upload_uncertain
    outbox
        .record_wire_bytes_sent(&job.job_id, 4096, 1_765_411_202_000)
        .unwrap();
    drop(outbox);

    let mut outbox =
        OutboxManager::open(&spool_dir, &ingress_dir, "kek_outbox", &kek_outbox).unwrap();
    let recovered = outbox.get_job(&job.job_id).unwrap();
    assert_eq!(recovered.state, OutboxJobState::UploadUncertain);

    // 4. Remote ACK -> shred K_job + unlink payload.sealed + record state in outbox.sqlite
    outbox
        .mark_acknowledged_and_shred(&job.job_id, "doc:418", 1_765_411_205_000)
        .unwrap();
    assert!(!spool_dir.join(&job.sealed_spool_relpath).exists());
    let done = outbox.get_job(&job.job_id).unwrap();
    assert_eq!(done.state, OutboxJobState::Succeeded);
    assert_eq!(done.remote_object_ref.as_deref(), Some("doc:418"));
    assert_eq!(
        outbox
            .open_sealed_job_meta(&kek_outbox, &job.job_id, 1_765_411_206_000)
            .unwrap(),
        None
    );

    // Retry-After (including 24h upper clamp) & full-jitter backoff checks
    assert_eq!(parse_retry_after_secs("45", 1000), Some(45));
    assert_eq!(parse_retry_after_secs("999999999", 1000), Some(86_400));
    assert_eq!(
        parse_retry_after_secs("Thu, 11 Dec 2026 00:01:00 GMT", 1_796_947_200),
        Some(60)
    );
    assert!(compute_full_jitter_backoff_secs(3, Some(120)) >= 120);
    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn expired_72h_afu_payload_shreds_and_allows_re_enqueue() {
    let dir = std::env::temp_dir().join(format!("macrodoc_outbox_ttl_test_{}", std::process::id()));
    std::fs::remove_dir_all(&dir).ok();
    let spool_dir = dir.join("outbox_spool");
    let ingress_dir = dir.join("staged_ingress");
    let kek_outbox = [0x41u8; 32];
    let mut outbox =
        OutboxManager::open(&spool_dir, &ingress_dir, "kek_outbox", &kek_outbox).unwrap();

    // Regression test: 72h TTL expiry shreds payload and allows re-enqueue under same key.
    let ttl_meta_sha = Sha256Digest([0x77u8; 32]);
    let exp_job = outbox
        .enqueue_and_preseal(
            &kek_outbox,
            EnqueueOutboxRequest {
                doc_id: "doc_ttl",
                target_id: "paperless_home",
                target_kind: TargetKind::PaperlessNgx,
                deterministic_filename: "macrodoc_ttl.pdf",
                canonical_meta_sha256: &ttl_meta_sha,
                payload_plaintext: b"expired-test-pdf",
                sync_meta: None,
                now_ms: 1_000_000,
            },
        )
        .unwrap();
    assert!(spool_dir.join(&exp_job.sealed_spool_relpath).exists());
    let after_ttl = 1_000_000 + OUTBOX_PAYLOAD_TTL_MS + 10_000;
    let next_after = outbox
        .next_eligible_job(
            NetworkCondition {
                connected: true,
                unmetered: true,
                under_vpn_tun0: false,
            },
            after_ttl,
        )
        .unwrap();
    assert!(next_after.is_none());
    assert!(!spool_dir.join(&exp_job.sealed_spool_relpath).exists());
    let re_job = outbox
        .enqueue_and_preseal(
            &kek_outbox,
            EnqueueOutboxRequest {
                doc_id: "doc_ttl",
                target_id: "paperless_home",
                target_kind: TargetKind::PaperlessNgx,
                deterministic_filename: "macrodoc_ttl.pdf",
                canonical_meta_sha256: &ttl_meta_sha,
                payload_plaintext: b"expired-test-pdf",
                sync_meta: None,
                now_ms: after_ttl,
            },
        )
        .unwrap();
    assert_ne!(re_job.job_id, exp_job.job_id);
    assert_eq!(re_job.state, OutboxJobState::ReadyForSync);

    std::fs::remove_dir_all(&dir).ok();
}
