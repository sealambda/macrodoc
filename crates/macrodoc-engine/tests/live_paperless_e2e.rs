// SPDX-License-Identifier: MPL-2.0

//! Pixel-to-server Paperless-ngx end-to-end integration tests.
//!
//! Exercises the complete Macrodoc pipeline from a warped, shadowed, barcode-bearing multi-tile
//! document (`2048x2560 @ 400 DPI`, `2x3` tiles) through `run_rgb8_pages_pipeline`, `verapdf --flavour 3u`,
//! `CasStore`, `open_vault_db`, `OutboxManager::enqueue_and_preseal`, `open_sealed_chunk_stream`,
//! `PaperlessClient` upload + reconcile, and `mark_acknowledged_and_shred` + `128 B` `HPKE` receipt drain.

use std::collections::HashMap;
use std::io::Cursor;
use std::path::Path;
use std::process::Command;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use futures_util::StreamExt;
use macrodoc_engine::sync_paperless::{
    PaperlessClient, PaperlessDocumentMeta, PostDocumentMetadata, ReconcileOutcome, pdf_sha256_hex,
};
use macrodoc_engine::{
    BatchPipelineConfig, EnqueueOutboxRequest, MemoryGovernor, NetworkCondition, OCR_PENDING_TAG,
    OutboxJobState, OutboxManager, PHASE3_DIRTY_RSS_CEILING_BYTES, PageCaptureInput, SyncJobRecord,
    TargetKind, run_rgb8_pages_pipeline,
};
use macrodoc_imaging::PdfTextSpan;
use macrodoc_imaging::arap_solver::ArapInputMesh;
use macrodoc_imaging::{CaptureProfile, DocUlid, EnhancementParams, PixelFormat, Sha256Digest};
use macrodoc_ml::{ExtractionStatus, validate_gs1_mod10};
use macrodoc_vault::VaultSessionKeyring;
use macrodoc_vault::{
    ArtifactKind, CasStore, DocumentOrigin, NewDocumentRecord, NewPageRecord, VolatileSpool,
    encode_webp_preview_lossless, insert_document_aligned, open_vault_db,
};
use reqwest::Client;
use sha2::{Digest, Sha256};
use wiremock::matchers::{header, method, path, query_param};
use wiremock::{Mock, MockServer, ResponseTemplate};
use zeroize::Zeroizing;

const DOC_W: u32 = 2048;
const DOC_H: u32 = 2560;
const DOC_DPI: u32 = 400;
const TEST_EAN13: &str = "4006381333931";

fn now_unix_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(1_765_411_200_000)
}

#[inline]
fn warp_dx(u: f32, v: f32, wave_amp_px: f32) -> f32 {
    let dz = wave_amp_px * ((u * std::f32::consts::PI).sin()) * ((v * std::f32::consts::TAU).sin());
    dz * (0.25 - (u - 0.5).abs()).max(0.0)
}

fn synthetic_mesh(rows: usize, cols: usize, w: u32, h: u32, wave_amp_px: f32) -> ArapInputMesh {
    let n = rows * cols;
    let mut world_3d = Vec::with_capacity(n);
    let mut cam_uv_init = Vec::with_capacity(n);
    for r in 0..rows {
        for c in 0..cols {
            let u = c as f32 / (cols - 1) as f32;
            let v = r as f32 / (rows - 1) as f32;
            let dz = wave_amp_px
                * ((u * std::f32::consts::PI).sin())
                * ((v * std::f32::consts::TAU).sin());
            world_3d.push([u, v, dz * 0.01]);
            let px = (u * (w - 1) as f32 + warp_dx(u, v, wave_amp_px)).clamp(0.0, (w - 1) as f32);
            let py = (v * (h - 1) as f32).clamp(0.0, (h - 1) as f32);
            cam_uv_init.push([px, py]);
        }
    }
    ArapInputMesh {
        rows,
        cols,
        world_3d,
        cam_uv_init,
        vertex_weights: vec![1.0; n],
        horiz_crease_prob: vec![0.0; (rows - 1) * cols],
        vert_crease_prob: vec![0.0; rows * (cols - 1)],
        textline_rows: vec![],
    }
}

fn draw_rect(rgb: &mut [u8], w: u32, h: u32, rect: [u32; 4], color: [u8; 3]) {
    let [x0, y0, x1, y1] = rect;
    for y in y0..y1.min(h) {
        for x in x0..x1.min(w) {
            let off = ((y * w + x) * 3) as usize;
            rgb[off..off + 3].copy_from_slice(&color);
        }
    }
}

/// Pure-Rust GS1 EAN-13 bar matrix generator (95 modules, exact L/G/R parity tables).
fn encode_ean13_matrix(digits: &str, module_px: usize, height_px: usize) -> Vec<Vec<u8>> {
    assert_eq!(digits.len(), 13, "EAN-13 requires 13 digits");
    assert!(validate_gs1_mod10(digits), "invalid EAN-13 check digit");
    const L_CODES: [u8; 10] = [
        0b0001101, 0b0011001, 0b0010011, 0b0111101, 0b0100011, 0b0110001, 0b0101111, 0b0111011,
        0b0110111, 0b0001011,
    ];
    const PARITY: [&[u8; 6]; 10] = [
        b"LLLLLL", b"LLGLGG", b"LLGGLG", b"LLGGGL", b"LGLLGG", b"LGGLLG", b"LGGGLL", b"LGLGLG",
        b"LGLGGL", b"LGGLGL",
    ];
    let d: Vec<usize> = digits.bytes().map(|b| (b - b'0') as usize).collect();
    let mut modules = Vec::with_capacity(95);
    modules.extend_from_slice(&[true, false, true]); // Left guard 101
    for (i, &dig) in d[1..7].iter().enumerate() {
        let l = L_CODES[dig];
        let use_l = PARITY[d[0]][i] == b'L';
        if use_l {
            for bit in (0..7).rev() {
                modules.push(((l >> bit) & 1) == 1);
            }
        } else {
            // G-code is reverse of bitwise-complemented L-code
            let r = (!l) & 0x7f;
            for bit in 0..7 {
                modules.push(((r >> bit) & 1) == 1);
            }
        }
    }
    modules.extend_from_slice(&[false, true, false, true, false]); // Center guard 01010
    for &dig in &d[7..13] {
        let r = (!L_CODES[dig]) & 0x7f;
        for bit in (0..7).rev() {
            modules.push(((r >> bit) & 1) == 1);
        }
    }
    modules.extend_from_slice(&[true, false, true]); // Right guard 101
    assert_eq!(modules.len(), 95);

    let mut row = Vec::with_capacity(95 * module_px);
    for is_black in modules {
        let v = if is_black { 12u8 } else { 248u8 };
        row.extend(std::iter::repeat_n(v, module_px));
    }
    vec![row; height_px]
}

fn render_barcode_into_page(
    rgb: &mut [u8],
    page_w: u32,
    page_h: u32,
    ox: u32,
    oy: u32,
    matrix: &[Vec<u8>],
) {
    let mh = matrix.len() as u32;
    let mw = matrix.first().map_or(0, Vec::len) as u32;
    draw_rect(
        rgb,
        page_w,
        page_h,
        [
            ox.saturating_sub(48),
            oy.saturating_sub(48),
            (ox + mw + 48).min(page_w),
            (oy + mh + 48).min(page_h),
        ],
        [248, 248, 248],
    );
    for (y, row) in matrix.iter().enumerate() {
        let py = oy + y as u32;
        if py >= page_h {
            break;
        }
        for (x, &v) in row.iter().enumerate() {
            let px = ox + x as u32;
            if px >= page_w {
                break;
            }
            let off = ((py * page_w + px) * 3) as usize;
            rgb[off] = v;
            rgb[off + 1] = v;
            rgb[off + 2] = v;
        }
    }
}

fn forward_warp_and_shadow(rectified: &[u8], w: u32, h: u32, wave_amp_px: f32) -> Vec<u8> {
    let mut cam = vec![0u8; (w * h * 3) as usize];
    let wf = (w - 1) as f32;
    let hf = (h - 1) as f32;

    for cy in 0..h {
        let v = (cy as f32) / hf;
        let shadow_y = (std::f32::consts::PI * v).sin();
        for cx in 0..w {
            let mut u = (cx as f32) / wf;
            for _ in 0..3 {
                u = ((cx as f32 - warp_dx(u, v, wave_amp_px)) / wf).clamp(0.0, 1.0);
            }
            let sx = (u * wf).round().clamp(0.0, wf) as usize;
            let sy = cy as usize;
            let s_off = (sy * (w as usize) + sx) * 3;
            let d_off = ((cy as usize) * (w as usize) + (cx as usize)) * 3;

            let shadow_x = (std::f32::consts::TAU * (cx as f32 / wf)).cos();
            let illum = (0.72 + 0.24 * shadow_x * shadow_y).clamp(0.45, 1.0);
            for ch in 0..3 {
                let v_scaled = ((rectified[s_off + ch] as f32) * illum)
                    .round()
                    .clamp(0.0, 255.0);
                cam[d_off + ch] = v_scaled as u8;
            }
        }
    }
    cam
}

fn make_warped_shadowed_barcode_fixture(ean13: &str) -> (Vec<u8>, ArapInputMesh) {
    let mut rectified = vec![0u8; (DOC_W * DOC_H * 3) as usize];
    for px in rectified.as_chunks_mut::<3>().0 {
        px.copy_from_slice(&[242u8, 240, 236]);
    }

    // Ink strokes spanning both tile columns and all 3 tile rows of the 2048x2560 @ 400 DPI canvas.
    for line in 0..14u32 {
        let y0 = 140 + line * 160;
        if y0 + 28 < DOC_H {
            draw_rect(
                &mut rectified,
                DOC_W,
                DOC_H,
                [140, y0, DOC_W - 140, y0 + 24],
                [18, 20, 22],
            );
        }
    }
    // Colored stamp regions verifying MRC foreground/background separation.
    draw_rect(
        &mut rectified,
        DOC_W,
        DOC_H,
        [200, 1780, 740, 1940],
        [20, 50, 195],
    );
    draw_rect(
        &mut rectified,
        DOC_W,
        DOC_H,
        [820, 1780, 1380, 1940],
        [190, 25, 25],
    );

    let ean13_matrix = encode_ean13_matrix(ean13, 8, 240);
    render_barcode_into_page(&mut rectified, DOC_W, DOC_H, 240, 620, &ean13_matrix);

    let wave = 24.0f32;
    let warped_camera_rgb = forward_warp_and_shadow(&rectified, DOC_W, DOC_H, wave);
    (
        warped_camera_rgb,
        synthetic_mesh(25, 19, DOC_W, DOC_H, wave),
    )
}

#[cfg(test)]
fn remove_dir_if_exists(dir: &Path) {
    if let Err(err) = std::fs::remove_dir_all(dir) {
        assert_eq!(
            err.kind(),
            std::io::ErrorKind::NotFound,
            "remove {}: {err}",
            dir.display()
        );
    }
}

#[cfg(test)]
fn assert_verapdf_3u_compliant(work_dir: &Path, pdf_bytes: &[u8]) {
    let pdf_path = work_dir.join("pipeline_out.pdf");
    std::fs::write(&pdf_path, pdf_bytes).expect("write pipeline PDF/A-3u for veraPDF");

    let out = Command::new("verapdf")
        .args(["--flavour", "3u"])
        .arg(&pdf_path)
        .output()
        .expect("verapdf binary must be available on PATH inside nix develop");
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        out.status.success(),
        "verapdf --flavour 3u exited non-zero ({}):\nstdout:\n{stdout}\nstderr:\n{stderr}",
        out.status
    );
    assert!(
        stdout.contains("<validationReport")
            && stdout.contains("isCompliant=\"true\"")
            && !stdout.contains("isCompliant=\"false\""),
        "verapdf did not report isCompliant=\"true\":\n{stdout}"
    );
    assert!(
        stdout.contains("failedRules=\"0\"") && stdout.contains("failedChecks=\"0\""),
        "verapdf reported failed rules/checks:\n{stdout}"
    );
}

#[cfg(test)]
fn run_pixel_to_verified_pdfa_3u(work_dir: &Path, title: &str, span_label: &str) -> Vec<u8> {
    let spool_dir = work_dir.join("imaging_spool");
    remove_dir_if_exists(&spool_dir);
    let spool = VolatileSpool::new(&spool_dir, 128 * 1024 * 1024).expect("create VolatileSpool");
    let mut gov = MemoryGovernor::default();

    let (raw_rgb, mesh) = make_warped_shadowed_barcode_fixture(TEST_EAN13);
    let cfg = BatchPipelineConfig {
        title: title.to_owned(),
        profile: CaptureProfile::ProfileAMrc,
        dpi: DOC_DPI,
        enhancement: EnhancementParams {
            profile: CaptureProfile::ProfileAMrc,
            dpi: DOC_DPI,
            ..EnhancementParams::default()
        },
        ..BatchPipelineConfig::default()
    };
    let page = PageCaptureInput {
        raw_rgb8: &raw_rgb,
        width: DOC_W,
        height: DOC_H,
        doc_dims: None,
        format: PixelFormat::Nv12FullRange,
        mesh,
        text_spans: vec![PdfTextSpan {
            text: span_label.to_owned(),
            bbox_norm: [0.08, 0.05, 0.85, 0.08],
        }],
        glare_occluded: false,
    };

    let mut out =
        run_rgb8_pages_pipeline(&spool, &mut gov, &cfg, &[page]).expect("run_rgb8_pages_pipeline");
    assert!(
        out.jbig2_roundtrip_xor_zero,
        "JBIG2 decoded ^ input must be 0"
    );
    assert!(out.boundary_simple, "ARAP mesh boundary must be simple");
    assert!(out.min_det_j >= 0.15, "min_det_j={} < 0.15", out.min_det_j);
    assert!(
        gov.estimated_dirty_rss_bytes() <= PHASE3_DIRTY_RSS_CEILING_BYTES,
        "dirty RSS {} exceeded ceiling {}",
        gov.estimated_dirty_rss_bytes(),
        PHASE3_DIRTY_RSS_CEILING_BYTES
    );
    assert!(out.pdf_bytes.starts_with(b"%PDF-"));

    let bc = out
        .decoded_barcodes
        .pop()
        .flatten()
        .expect("post-dewarp rxing barcode consensus must decode EAN-13");
    assert_eq!(bc.raw_payload, TEST_EAN13);
    assert!(bc.parity_verified);
    assert!(bc.has_mandatory_checksum || bc.scanline_agreement_count >= 3);
    assert!(
        out.extractions
            .iter()
            .any(|e| e.field == "barcode_gtin" && e.status == ExtractionStatus::Verified),
        "expected Verified barcode_gtin extraction"
    );

    assert_verapdf_3u_compliant(work_dir, &out.pdf_bytes);
    remove_dir_if_exists(&spool_dir);
    out.pdf_bytes
}

struct SealedOutboxBundle {
    outbox_root: std::path::PathBuf,
    mgr: OutboxManager,
    job: SyncJobRecord,
    streamed_pdf: Vec<u8>,
}

#[cfg(test)]
fn commit_document_to_vault(
    vault_root: &Path,
    keyring: &VaultSessionKeyring,
    title: &str,
    doc_date: &str,
    pdf_bytes: &[u8],
    now_ms: i64,
) -> String {
    let k_db = *keyring.k_db().expect("k_db");
    let k_cas = *keyring.k_cas().expect("k_cas");

    let mut conn =
        open_vault_db(&vault_root.join("db/macrodoc.sqlite"), &k_db).expect("open_vault_db");
    let cas = CasStore::new(vault_root).expect("CasStore::new");
    let pdf_commit = cas
        .commit_bytes(
            &mut conn,
            &k_cas,
            ArtifactKind::ArchivalPdf,
            pdf_bytes,
            now_ms,
        )
        .expect("CAS commit archival PDF");
    let preview_webp =
        encode_webp_preview_lossless(&[245u8; 16 * 16 * 3], 16, 16).expect("encode preview WebP");
    let preview_commit = cas
        .commit_bytes(
            &mut conn,
            &k_cas,
            ArtifactKind::PagePreviewWebp,
            &preview_webp,
            now_ms,
        )
        .expect("CAS commit preview WebP");
    let ocr_commit = cas
        .commit_bytes(
            &mut conn,
            &k_cas,
            ArtifactKind::OcrTokensJson,
            b"{\"ocr_pending\":true}",
            now_ms,
        )
        .expect("CAS commit OCR JSON");

    let doc_id = DocUlid::new().to_string();
    insert_document_aligned(
        &mut conn,
        &NewDocumentRecord {
            doc_id: doc_id.clone(),
            batch_uuid: None,
            title: title.to_owned(),
            slug: "paperless-e2e-scan".to_owned(),
            doc_date: doc_date.to_owned(),
            correspondent_name: None,
            doc_type_name: None,
            tags: vec![OCR_PENDING_TAG.to_owned()],
            asn: None,
            pdf_sha256: pdf_commit.sha256.to_hex(),
            origin: DocumentOrigin::Scan,
            has_embedded_af: true,
            has_digital_sig: false,
            sync_filename_stem: Some(format!("{doc_date}_paperless-e2e-scan")),
            pages: vec![NewPageRecord {
                page_num: 1,
                preview_sha256: Some(preview_commit.sha256.to_hex()),
                ocr_json_sha256: ocr_commit.sha256.to_hex(),
                ocr_plain_text: String::new(),
            }],
            fields: vec![],
            barcodes: vec![],
            now_ms,
        },
    )
    .expect("insert_document_aligned");
    doc_id
}

#[cfg(test)]
async fn commit_cas_and_preseal_outbox(
    work_dir: &Path,
    title: &str,
    doc_date: &str,
    target_id: &str,
    deterministic_filename: &str,
    pdf_bytes: &[u8],
) -> SealedOutboxBundle {
    let vault_root = work_dir.join("vault");
    let outbox_root = work_dir.join("outbox_spool");
    let staged_ingress = outbox_root.join("staged_ingress");
    let now_ms = now_unix_ms();

    let mut keyring = VaultSessionKeyring::unlock([0x31u8; 16], Zeroizing::new([0x77u8; 32]));
    let doc_id =
        commit_document_to_vault(&vault_root, &keyring, title, doc_date, pdf_bytes, now_ms);

    let kek_outbox = [0x42u8; 32];
    let mut mgr = OutboxManager::open(
        &outbox_root,
        &staged_ingress,
        "com.sealambda.macrodoc.outbox.kek.v1",
        &kek_outbox,
    )
    .expect("OutboxManager::open");

    let canonical_meta_sha256 = Sha256Digest(
        Sha256::digest(format!("{doc_id}|{title}|{doc_date}|{target_id}").as_bytes()).into(),
    );
    let job = mgr
        .enqueue_and_preseal(
            &kek_outbox,
            EnqueueOutboxRequest {
                doc_id: &doc_id,
                target_id,
                target_kind: TargetKind::PaperlessNgx,
                canonical_meta_sha256: &canonical_meta_sha256,
                deterministic_filename,
                payload_plaintext: pdf_bytes,
                sync_meta: None,
                now_ms,
            },
        )
        .expect("OutboxManager::enqueue_and_preseal");
    assert_eq!(job.state, OutboxJobState::ReadyForSync);

    // Lock vault (`K_vault` zeroed) while AFU `KEK_outbox` streams encrypted `payload.sealed`!
    assert!(keyring.on_screen_lock());
    let eligible = mgr
        .next_eligible_job(
            NetworkCondition {
                connected: true,
                unmetered: true,
                under_vpn_tun0: false,
            },
            now_ms,
        )
        .expect("next_eligible_job")
        .expect("expected eligible outbox job");
    assert_eq!(eligible.job_id, job.job_id);

    mgr.transition_state(
        &job.job_id,
        OutboxJobState::Uploading,
        None,
        None,
        now_ms,
        0,
    )
    .expect("transition Uploading");

    let mut chunk_stream = mgr
        .open_sealed_chunk_stream(&kek_outbox, &job.job_id, now_ms)
        .expect("open_sealed_chunk_stream");
    let mut streamed_pdf = Vec::with_capacity(pdf_bytes.len());
    while let Some(chunk) = chunk_stream.next().await {
        streamed_pdf.extend_from_slice(&chunk.expect("decrypt chunk"));
    }
    assert_eq!(streamed_pdf.as_slice(), pdf_bytes);
    mgr.record_wire_bytes_sent(&job.job_id, streamed_pdf.len() as u64, now_ms)
        .expect("record_wire_bytes_sent");

    SealedOutboxBundle {
        outbox_root,
        mgr,
        job,
        streamed_pdf,
    }
}

#[cfg(test)]
async fn start_mock_paperless_server(deterministic_filename: &str) -> MockServer {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/api/"))
        .and(header("Accept", "application/json; version=10"))
        .respond_with(
            ResponseTemplate::new(200)
                .insert_header("X-Api-Version", "10")
                .insert_header("X-Version", "2.19.0")
                .set_body_json(serde_json::json!({})),
        )
        .mount(&server)
        .await;
    for ep in [
        "/api/tags/",
        "/api/correspondents/",
        "/api/document_types/",
        "/api/storage_paths/",
        "/api/custom_fields/",
    ] {
        Mock::given(method("GET"))
            .and(path(ep))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "count": 0, "next": null, "results": []
            })))
            .mount(&server)
            .await;
    }
    Mock::given(method("POST"))
        .and(path("/api/tags/"))
        .respond_with(ResponseTemplate::new(201).set_body_json(serde_json::json!({
            "id": 42,
            "name": OCR_PENDING_TAG
        })))
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/api/documents/post_document/"))
        .respond_with(ResponseTemplate::new(200).set_body_string("\"mock-task-uuid-1\""))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/api/tasks/"))
        .and(query_param("task_id", "mock-task-uuid-1"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "count": 1,
            "results": [{
                "id": 901,
                "task_id": "mock-task-uuid-1",
                "task_file_name": deterministic_filename,
                "task_type": "consume_file",
                "status": "success",
                "result_data": {"document_id": 777, "duplicate_of": null, "error_message": null},
                "related_document_ids": [777]
            }]
        })))
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/api/tasks/acknowledge/"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({"result": 1})))
        .expect(1)
        .mount(&server)
        .await;
    server
}

#[cfg(test)]
fn assert_outbox_acknowledged_and_shredded(bundle: &mut SealedOutboxBundle, remote_ref: &str) {
    bundle
        .mgr
        .mark_acknowledged_and_shred(&bundle.job.job_id, remote_ref, now_unix_ms())
        .expect("mark_acknowledged_and_shred");
    assert!(
        !bundle
            .outbox_root
            .join(&bundle.job.sealed_spool_relpath)
            .exists(),
        "sealed payload must be unlinked after ACK"
    );
    let done = bundle.mgr.get_job(&bundle.job.job_id).unwrap();
    assert_eq!(done.state, OutboxJobState::Succeeded);
    assert_eq!(done.remote_object_ref.as_deref(), Some(remote_ref));
}

#[tokio::test]
async fn pixel_to_verapdf_cas_outbox_and_paperless_wiremock_e2e() {
    let work_dir =
        std::env::temp_dir().join(format!("macrodoc_pl_pixel_mock_{}", std::process::id()));
    remove_dir_if_exists(&work_dir);
    std::fs::create_dir_all(&work_dir).unwrap();

    let title = "Macrodoc Pixel-to-Paperless Mock E2E";
    let pdf_bytes = run_pixel_to_verified_pdfa_3u(&work_dir, title, "Macrodoc Pixel Mock #1");
    let sha_hex = pdf_sha256_hex(&pdf_bytes);
    let deterministic_filename = format!("2026-12-11_pixel-mock_{}.pdf", &sha_hex[..8]);

    let mut bundle = commit_cas_and_preseal_outbox(
        &work_dir,
        title,
        "2026-12-11",
        "paperless-mock",
        &deterministic_filename,
        &pdf_bytes,
    )
    .await;

    let server = start_mock_paperless_server(&deterministic_filename).await;

    let http = macrodoc_engine::transport_tls::build_loopback_http_client(None).unwrap();
    let mut client = PaperlessClient::new(
        http,
        server.uri(),
        Zeroizing::new("mock-token".to_owned()),
        HashMap::new(),
    );
    let caps = client.negotiate_capabilities().await.unwrap();
    assert_eq!(caps.api_version, 10);
    let _mirror = client.mirror_taxonomy().await.unwrap();
    assert!(matches!(
        client
            .create_tag_if_allowed("unapproved-ai-tag", false)
            .await,
        Err(macrodoc_engine::sync_paperless::PaperlessError::TagCreationForbidden(_))
    ));
    let pending_tag = client
        .create_tag_if_allowed(OCR_PENDING_TAG, false)
        .await
        .unwrap();
    assert_eq!(pending_tag.id, 42);

    let pdf_len = bundle.streamed_pdf.len() as u64;
    let task_uuid = client
        .post_document_chunked(
            Cursor::new(std::mem::take(&mut bundle.streamed_pdf)),
            pdf_len,
            &PostDocumentMetadata {
                title: title.to_owned(),
                deterministic_filename: deterministic_filename.clone(),
                created_iso_date: "2026-12-11".to_owned(),
                correspondent_id: None,
                document_type_id: None,
                storage_path_id: None,
                archive_serial_number: None,
                tag_ids: vec![pending_tag.id],
                custom_fields: vec![],
            },
        )
        .await
        .unwrap();
    let outcome = client
        .reconcile_task(&task_uuid, &sha_hex, &[])
        .await
        .unwrap();
    assert_eq!(
        outcome,
        ReconcileOutcome::Succeeded {
            task_pk_id: 901,
            document_id: 777
        }
    );

    assert_outbox_acknowledged_and_shredded(&mut bundle, "doc:777");
    remove_dir_if_exists(&work_dir);
}

#[cfg(test)]
async fn poll_paperless_task_succeeded(
    client: &PaperlessClient,
    task_uuid: &str,
    sha_hex: &str,
) -> i64 {
    for _ in 0..45 {
        match client
            .reconcile_task(task_uuid, sha_hex, &[])
            .await
            .expect("reconcile_task")
        {
            ReconcileOutcome::Pending => tokio::time::sleep(Duration::from_secs(2)).await,
            ReconcileOutcome::Succeeded {
                task_pk_id: _,
                document_id,
            } => return document_id,
            other => panic!("unexpected reconcile outcome: {other:?}"),
        }
    }
    panic!("Paperless consumer task timed out");
}

struct ExpectedPaperlessDoc<'a> {
    doc_id: i64,
    sha_hex: &'a str,
    title: &'a str,
    pending_tag_id: i64,
}

#[cfg(test)]
async fn assert_live_paperless_document(
    http: &Client,
    base_url: &str,
    token: &str,
    api_version: u8,
    expected: &ExpectedPaperlessDoc<'_>,
) {
    let doc_resp = http
        .get(format!(
            "{}/api/documents/{}/",
            base_url.trim_end_matches('/'),
            expected.doc_id
        ))
        .header("Authorization", format!("Token {token}"))
        .header("Accept", format!("application/json; version={api_version}"))
        .send()
        .await
        .expect("fetch consumed document");
    assert!(doc_resp.status().is_success());
    let doc_json: serde_json::Value = doc_resp.json().await.unwrap();
    let doc_meta: PaperlessDocumentMeta = serde_json::from_value(doc_json.clone()).unwrap();
    assert_eq!(doc_meta.id, expected.doc_id);
    assert!(doc_meta.deleted_at.is_none());
    assert!(
        doc_meta.matches_checksum(expected.sha_hex),
        "Paperless stored checksum mismatch (checksum={:?}, versions={:?})",
        doc_meta.checksum,
        doc_meta.versions
    );
    assert_eq!(
        doc_json.get("title").and_then(|v| v.as_str()),
        Some(expected.title),
        "Paperless document title mismatch: {doc_json}"
    );
    let remote_tags = doc_json
        .get("tags")
        .and_then(|v| v.as_array())
        .expect("tags array on Paperless document");
    assert!(
        remote_tags
            .iter()
            .any(|v| v.as_i64() == Some(expected.pending_tag_id)),
        "Paperless document missing tag {}: {doc_json}",
        expected.pending_tag_id
    );
}

#[tokio::test]
#[ignore = "Requires running m-services Paperless-ngx container stack (source .direnv/services/env.sh)"]
async fn live_paperless_upload_reconcile_and_verify() {
    let base_url =
        std::env::var("MACRODOC_LIVE_PAPERLESS_URL").expect("MACRODOC_LIVE_PAPERLESS_URL");
    let user = std::env::var("MACRODOC_LIVE_PAPERLESS_USER").expect("MACRODOC_LIVE_PAPERLESS_USER");
    let pass = std::env::var("MACRODOC_LIVE_PAPERLESS_PASS").expect("MACRODOC_LIVE_PAPERLESS_PASS");

    let work_dir =
        std::env::temp_dir().join(format!("macrodoc_pl_live_e2e_{}", std::process::id()));
    remove_dir_if_exists(&work_dir);
    std::fs::create_dir_all(&work_dir).unwrap();

    let uniq = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_secs();
    let title = format!("Macrodoc Live Pixel E2E {uniq}");
    let pdf_bytes =
        run_pixel_to_verified_pdfa_3u(&work_dir, &title, &format!("Macrodoc Live Pixel #{uniq}"));
    let sha_hex = pdf_sha256_hex(&pdf_bytes);
    let deterministic_filename = format!("2026-12-11_live-scan-{uniq}_{}.pdf", &sha_hex[..8]);

    let mut bundle = commit_cas_and_preseal_outbox(
        &work_dir,
        &title,
        "2026-12-11",
        "paperless-live",
        &deterministic_filename,
        &pdf_bytes,
    )
    .await;

    let http =
        macrodoc_engine::transport_tls::build_loopback_http_client(Some(Duration::from_secs(30)))
            .unwrap();

    let token =
        PaperlessClient::bootstrap_token(&http, &base_url, &user, Zeroizing::new(pass), None)
            .await
            .expect("bootstrap API token from live Paperless-ngx");

    let mut client = PaperlessClient::new(http.clone(), &base_url, token.clone(), HashMap::new());
    let caps = client
        .negotiate_capabilities()
        .await
        .expect("negotiate capabilities");
    assert!(caps.api_version >= 6);

    let mirror = client.mirror_taxonomy().await.expect("mirror taxonomy");
    let pending_tag_id = if let Some(existing) = mirror
        .tags
        .iter()
        .find(|t| t.name.eq_ignore_ascii_case(OCR_PENDING_TAG))
    {
        existing.id
    } else {
        client
            .create_tag_if_allowed(OCR_PENDING_TAG, true)
            .await
            .expect("create macrodoc:ocr-pending tag on live Paperless-ngx")
            .id
    };

    let pdf_len = bundle.streamed_pdf.len() as u64;
    let task_uuid = client
        .post_document_chunked(
            Cursor::new(std::mem::take(&mut bundle.streamed_pdf)),
            pdf_len,
            &PostDocumentMetadata {
                title: title.clone(),
                deterministic_filename: deterministic_filename.clone(),
                created_iso_date: "2026-12-11".to_owned(),
                correspondent_id: None,
                document_type_id: None,
                storage_path_id: None,
                archive_serial_number: None,
                tag_ids: vec![pending_tag_id],
                custom_fields: vec![],
            },
        )
        .await
        .expect("post_document_chunked");

    let doc_id = poll_paperless_task_succeeded(&client, &task_uuid, &sha_hex).await;
    assert_live_paperless_document(
        &http,
        &base_url,
        token.as_str(),
        caps.api_version,
        &ExpectedPaperlessDoc {
            doc_id,
            sha_hex: &sha_hex,
            title: &title,
            pending_tag_id,
        },
    )
    .await;

    // Shred K_job + record ACK directly in outbox.sqlite
    assert_outbox_acknowledged_and_shredded(&mut bundle, &format!("doc:{doc_id}"));
    remove_dir_if_exists(&work_dir);
}
