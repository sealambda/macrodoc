// SPDX-License-Identifier: MPL-2.0

//! Pixel-to-server Git Smart HTTP + Git LFS Batch v1 E2E tests.
//!
//! Exercises the complete Macrodoc pipeline from a warped, shadowed, barcode-bearing multi-tile
//! document (`2048x2560 @ 400 DPI`, `2x3` tiles) through `run_rgb8_pages_pipeline`, `verapdf --flavour 3u`,
//! `CasStore`, `open_vault_db`, `OutboxManager::enqueue_and_preseal`, `open_sealed_chunk_stream`,
//! Smart HTTP `Packfile v2` (`inbox/YYYY/MM/`), `upload_object_lfs_batch_v1`,
//! `build_rebased_inbox_commit`, `git fsck --full --strict`,
//! and `mark_acknowledged_and_shred` + `128 B` `HPKE` receipt drain.

use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::process::{Command, Stdio};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use futures_util::StreamExt;
use macrodoc_engine::sync_git::{
    CommitAuthorMeta, DEFAULT_PACK_CIRCUIT_BREAKER_BYTES, GitPackObjType, GitProtocolVersion,
    InboxLayoutConfig, PendingGitFile, ReceivePackStatus, build_commit_packfile_v2,
    build_rebased_inbox_commit, encode_receive_pack_push_request, encode_upload_pack_fetch_request,
    encode_v2_ls_refs_request, extract_pack_from_upload_pack_response,
    parse_commit_tree_and_parents, parse_inbound_pack_discarding_blobs,
    parse_receive_pack_discovery, parse_receive_pack_status, parse_upload_pack_discovery,
    parse_v2_ls_refs_response, smart_http_get_refs, smart_http_post_pack_service,
    try_compute_git_object_id, upload_object_lfs_batch_v1,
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
use wiremock::matchers::{method, path};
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
    modules.extend_from_slice(&[true, false, true]);
    for (i, &dig) in d[1..7].iter().enumerate() {
        let l = L_CODES[dig];
        if PARITY[d[0]][i] == b'L' {
            for bit in (0..7).rev() {
                modules.push(((l >> bit) & 1) == 1);
            }
        } else {
            let r = (!l) & 0x7f;
            for bit in 0..7 {
                modules.push(((r >> bit) & 1) == 1);
            }
        }
    }
    modules.extend_from_slice(&[false, true, false, true, false]);
    for &dig in &d[7..13] {
        let r = (!L_CODES[dig]) & 0x7f;
        for bit in (0..7).rev() {
            modules.push(((r >> bit) & 1) == 1);
        }
    }
    modules.extend_from_slice(&[true, false, true]);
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
            slug: "git-e2e-scan".to_owned(),
            doc_date: doc_date.to_owned(),
            correspondent_name: None,
            doc_type_name: None,
            tags: vec![OCR_PENDING_TAG.to_owned()],
            asn: None,
            pdf_sha256: pdf_commit.sha256.to_hex(),
            origin: DocumentOrigin::Scan,
            has_embedded_af: true,
            has_digital_sig: false,
            sync_filename_stem: Some(format!("{doc_date}_git-e2e-scan")),
            extracted_kv_text: String::new(),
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

    let mut keyring = VaultSessionKeyring::unlock([0x32u8; 16], Zeroizing::new([0x88u8; 32]));
    let doc_id =
        commit_document_to_vault(&vault_root, &keyring, title, doc_date, pdf_bytes, now_ms);

    let kek_outbox = [0x53u8; 32];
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
                target_kind: TargetKind::GitInbox,
                canonical_meta_sha256: &canonical_meta_sha256,
                deterministic_filename,
                payload_plaintext: pdf_bytes,
                now_ms,
            },
        )
        .expect("OutboxManager::enqueue_and_preseal");
    assert_eq!(job.state, OutboxJobState::ReadyForSync);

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
fn git_fsck_strict(repo_dir: &Path) {
    let out = Command::new("git")
        .arg("-C")
        .arg(repo_dir)
        .args(["fsck", "--full", "--strict"])
        .output()
        .expect("run git fsck");
    assert!(
        out.status.success(),
        "git fsck --full --strict failed:\nstdout: {}\nstderr: {}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
}

#[cfg(test)]
async fn push_file_over_smart_http(
    http: &Client,
    repo_url: &str,
    relpath: &str,
    content: &[u8],
    use_v2: bool,
) -> gix_hash::ObjectId {
    let branch_ref = "refs/heads/main";
    let adv_upload = smart_http_get_refs(http, repo_url, "git-upload-pack", None, use_v2)
        .await
        .expect("upload-pack info/refs");
    let mut disc = parse_upload_pack_discovery(&adv_upload, branch_ref).unwrap();
    if use_v2 && disc.capabilities.protocol == GitProtocolVersion::V2 {
        let ls_req = encode_v2_ls_refs_request(branch_ref).unwrap();
        let ls_resp =
            smart_http_post_pack_service(http, repo_url, "git-upload-pack", ls_req, None, true)
                .await
                .expect("v2 ls-refs");
        disc.branch_oid = parse_v2_ls_refs_response(&ls_resp, branch_ref).unwrap();
        disc.unborn_repo = disc.branch_oid.is_none();
    }

    let hash_kind = disc.capabilities.hash_kind;
    let mut trees_map = HashMap::new();
    let mut base_tree_oid = None;
    if let Some(head_oid) = disc.branch_oid {
        let fetch_req =
            encode_upload_pack_fetch_request(&disc.capabilities, &[head_oid], None, false).unwrap();
        let fetch_resp = smart_http_post_pack_service(
            http,
            repo_url,
            "git-upload-pack",
            fetch_req,
            None,
            use_v2,
        )
        .await
        .expect("fetch trees");
        let pack = extract_pack_from_upload_pack_response(&fetch_resp).unwrap();
        let parsed = parse_inbound_pack_discarding_blobs(
            &pack,
            hash_kind,
            &HashSet::new(),
            DEFAULT_PACK_CIRCUIT_BREAKER_BYTES,
        )
        .unwrap();
        if let Some(raw_commit) = parsed.commits.get(&head_oid) {
            let (t_oid, _) = parse_commit_tree_and_parents(hash_kind, raw_commit).unwrap();
            base_tree_oid = Some(t_oid);
        }
        trees_map = parsed.trees;
    }

    let blob_oid = try_compute_git_object_id(hash_kind, GitPackObjType::Blob, content).unwrap();
    let ts = now_unix_ms() / 1000;
    let built = build_rebased_inbox_commit(
        hash_kind,
        base_tree_oid,
        disc.branch_oid,
        &trees_map,
        &[PendingGitFile {
            relpath: relpath.to_owned(),
            blob_oid,
            executable: false,
        }],
        &CommitAuthorMeta {
            author_name: "Macrodoc Live Device",
            author_email: "macrodoc@example.invalid",
            timestamp_secs: ts,
            message: "macrodoc: live E2E inbox scan",
        },
    )
    .unwrap();
    let pack = build_commit_packfile_v2(hash_kind, &[content], &built).unwrap();

    let adv_recv = smart_http_get_refs(http, repo_url, "git-receive-pack", None, false)
        .await
        .expect("receive-pack info/refs");
    let (recv_caps, _) = parse_receive_pack_discovery(&adv_recv, branch_ref).unwrap();
    let push_req = encode_receive_pack_push_request(
        &recv_caps,
        disc.branch_oid,
        built.commit_oid,
        branch_ref,
        &pack,
    )
    .unwrap();
    let push_resp =
        smart_http_post_pack_service(http, repo_url, "git-receive-pack", push_req, None, false)
            .await
            .expect("receive-pack push");
    assert_eq!(
        parse_receive_pack_status(&push_resp, branch_ref).unwrap(),
        ReceivePackStatus::Ok
    );
    built.commit_oid
}

#[cfg(test)]
fn run_git_stateless_rpc(repo_dir: &Path, subcmd: &str, stdin_bytes: Option<&[u8]>) -> Vec<u8> {
    let mut cmd = Command::new("git");
    cmd.arg(subcmd).arg("--stateless-rpc");
    if stdin_bytes.is_none() {
        cmd.arg("--advertise-refs");
    }
    cmd.arg(repo_dir);
    cmd.env("GIT_PROTOCOL", "version=2");
    cmd.stdin(if stdin_bytes.is_some() {
        Stdio::piped()
    } else {
        Stdio::null()
    });
    cmd.stdout(Stdio::piped());
    cmd.stderr(Stdio::piped());
    let mut child = cmd.spawn().expect("spawn git");
    if let Some(bytes) = stdin_bytes {
        use std::io::Write;
        child.stdin.as_mut().unwrap().write_all(bytes).unwrap();
    }
    let out = child.wait_with_output().unwrap();
    assert!(
        out.status.success(),
        "git {subcmd} failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    out.stdout
}

#[tokio::test]
async fn pixel_to_verapdf_cas_outbox_and_bare_git_lfs_e2e() {
    let work_dir =
        std::env::temp_dir().join(format!("macrodoc_git_pixel_bare_{}", std::process::id()));
    remove_dir_if_exists(&work_dir);
    std::fs::create_dir_all(&work_dir).unwrap();

    let title = "Macrodoc Pixel-to-Git Bare E2E";
    let pdf_bytes = run_pixel_to_verified_pdfa_3u(&work_dir, title, "Macrodoc Git Pixel #1");
    let digest = Sha256Digest(Sha256::digest(&pdf_bytes).into());
    let layout = InboxLayoutConfig::default();
    let rel_pdf = layout
        .deterministic_pdf_relpath("2026-12-11", "pixel-git-bare", &digest)
        .unwrap();
    assert!(rel_pdf.starts_with("inbox/2026/12/"));

    let mut bundle = commit_cas_and_preseal_outbox(
        &work_dir,
        title,
        "2026-12-11",
        "git-bare-mock",
        &rel_pdf,
        &pdf_bytes,
    )
    .await;

    // 1. LFS Batch v1 upload via mock server
    let lfs_server = MockServer::start().await;
    let obj_server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/objects/batch"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "objects": [{
                "oid": digest.to_hex(),
                "size": bundle.streamed_pdf.len(),
                "actions": {
                    "upload": {
                        "href": format!("{}/put/{}", obj_server.uri(), digest.to_hex()),
                        "header": {}
                    }
                }
            }]
        })))
        .mount(&lfs_server)
        .await;
    Mock::given(method("PUT"))
        .and(path(format!("/put/{}", digest.to_hex())))
        .respond_with(ResponseTemplate::new(200))
        .expect(1)
        .mount(&obj_server)
        .await;

    let http = macrodoc_engine::transport_tls::build_loopback_http_client(None).unwrap();
    let lfs_ptr =
        upload_object_lfs_batch_v1(&http, Some(&lfs_server.uri()), None, &bundle.streamed_pdf)
            .await
            .expect("upload_object_lfs_batch_v1");
    assert!(String::from_utf8_lossy(&lfs_ptr).contains(&format!("oid sha256:{}", digest.to_hex())));

    // 2. Push rebased Packfile v2 commit into bare repo `inbox/2026/12/...`
    let repo_dir = work_dir.join("remote.git");
    let init = Command::new("git")
        .args(["init", "--bare", "--initial-branch=main"])
        .arg(&repo_dir)
        .output()
        .unwrap();
    assert!(init.status.success());

    let adv_upload = run_git_stateless_rpc(&repo_dir, "upload-pack", None);
    let mut disc = parse_upload_pack_discovery(&adv_upload, "refs/heads/main").unwrap();
    if disc.capabilities.protocol == GitProtocolVersion::V2 {
        let ls_req = encode_v2_ls_refs_request("refs/heads/main").unwrap();
        let ls_resp = run_git_stateless_rpc(&repo_dir, "upload-pack", Some(&ls_req));
        disc.branch_oid = parse_v2_ls_refs_response(&ls_resp, "refs/heads/main").unwrap();
    }
    let blob_oid = try_compute_git_object_id(
        disc.capabilities.hash_kind,
        GitPackObjType::Blob,
        &bundle.streamed_pdf,
    )
    .unwrap();
    let built = build_rebased_inbox_commit(
        disc.capabilities.hash_kind,
        None,
        disc.branch_oid,
        &HashMap::new(),
        &[PendingGitFile {
            relpath: rel_pdf.clone(),
            blob_oid,
            executable: false,
        }],
        &CommitAuthorMeta {
            author_name: "Macrodoc Device",
            author_email: "macrodoc@example.invalid",
            timestamp_secs: now_unix_ms() / 1000,
            message: "macrodoc: bare pixel-to-git scan",
        },
    )
    .unwrap();
    let pack = build_commit_packfile_v2(
        disc.capabilities.hash_kind,
        &[bundle.streamed_pdf.as_slice()],
        &built,
    )
    .unwrap();
    let adv_recv = run_git_stateless_rpc(&repo_dir, "receive-pack", None);
    let (recv_caps, _) = parse_receive_pack_discovery(&adv_recv, "refs/heads/main").unwrap();
    let push_req = encode_receive_pack_push_request(
        &recv_caps,
        disc.branch_oid,
        built.commit_oid,
        "refs/heads/main",
        &pack,
    )
    .unwrap();
    let push_resp = run_git_stateless_rpc(&repo_dir, "receive-pack", Some(&push_req));
    assert_eq!(
        parse_receive_pack_status(&push_resp, "refs/heads/main").unwrap(),
        ReceivePackStatus::Ok
    );
    git_fsck_strict(&repo_dir);

    let remote_ref = format!("git:{}", &built.commit_oid.to_hex().to_string()[..32]);
    bundle
        .mgr
        .mark_acknowledged_and_shred(&bundle.job.job_id, &remote_ref, now_unix_ms())
        .expect("mark_acknowledged_and_shred");
    let done = bundle.mgr.get_job(&bundle.job.job_id).unwrap();
    assert_eq!(done.state, OutboxJobState::Succeeded);
    assert_eq!(done.remote_object_ref.as_deref(), Some(remote_ref.as_str()));

    remove_dir_if_exists(&work_dir);
}

#[tokio::test]
#[ignore = "Requires running m-services Git HTTP+LFS stack (source .direnv/services/env.sh)"]
async fn live_git_smart_http_and_lfs_roundtrip() {
    let http_sha1_url =
        std::env::var("MACRODOC_LIVE_GIT_HTTP_URL").expect("MACRODOC_LIVE_GIT_HTTP_URL");
    let http_sha256_url = std::env::var("MACRODOC_LIVE_GIT_HTTP_SHA256_URL")
        .expect("MACRODOC_LIVE_GIT_HTTP_SHA256_URL");
    let lfs_url = std::env::var("MACRODOC_LIVE_GIT_LFS_URL").expect("MACRODOC_LIVE_GIT_LFS_URL");
    let repo_path =
        std::env::var("MACRODOC_LIVE_GIT_REPO_PATH").expect("MACRODOC_LIVE_GIT_REPO_PATH");

    let work_dir =
        std::env::temp_dir().join(format!("macrodoc_git_live_e2e_{}", std::process::id()));
    remove_dir_if_exists(&work_dir);
    std::fs::create_dir_all(&work_dir).unwrap();

    let uniq = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_secs();
    let title = format!("Macrodoc Live Git Pixel E2E {uniq}");
    let pdf_bytes = run_pixel_to_verified_pdfa_3u(
        &work_dir,
        &title,
        &format!("Macrodoc Live Git Pixel #{uniq}"),
    );
    let digest = Sha256Digest(Sha256::digest(&pdf_bytes).into());
    let layout = InboxLayoutConfig::default();
    let rel_pdf = layout
        .deterministic_pdf_relpath("2026-12-11", &format!("live-scan-{uniq}"), &digest)
        .unwrap();
    assert!(rel_pdf.starts_with("inbox/2026/12/"));

    let mut bundle = commit_cas_and_preseal_outbox(
        &work_dir,
        &title,
        "2026-12-11",
        "git-live",
        &rel_pdf,
        &pdf_bytes,
    )
    .await;

    let http =
        macrodoc_engine::transport_tls::build_loopback_http_client(Some(Duration::from_secs(20)))
            .unwrap();

    // 1. Smart HTTP Packfile v2 push to SHA-1 (Protocol v2) and SHA-256 (Protocol v1)
    let commit_sha1 =
        push_file_over_smart_http(&http, &http_sha1_url, &rel_pdf, &bundle.streamed_pdf, true)
            .await;
    let _commit_sha256 = push_file_over_smart_http(
        &http,
        &http_sha256_url,
        &rel_pdf,
        &bundle.streamed_pdf,
        false,
    )
    .await;

    // 2. Git LFS Batch v1 upload + download verification + pointer commit
    let lfs_ptr = upload_object_lfs_batch_v1(&http, Some(&lfs_url), None, &bundle.streamed_pdf)
        .await
        .expect("upload via LFS Batch v1");
    let lfs_ptr_str = String::from_utf8(lfs_ptr.clone()).unwrap();
    assert!(lfs_ptr_str.contains(&format!("oid sha256:{}", digest.to_hex())));

    let http_base = lfs_url.split("/inbox-sha1.git").next().expect("base url");
    let downloaded = http
        .get(format!("{http_base}/lfs-objects/{}", digest.to_hex()))
        .send()
        .await
        .expect("download LFS object")
        .bytes()
        .await
        .unwrap();
    assert_eq!(downloaded.as_ref(), bundle.streamed_pdf.as_slice());

    let rel_lfs_ptr = layout
        .deterministic_pdf_relpath("2026-12-11", &format!("live-lfs-{uniq}"), &digest)
        .unwrap();
    let commit_with_lfs =
        push_file_over_smart_http(&http, &http_sha1_url, &rel_lfs_ptr, &lfs_ptr, true).await;
    assert_ne!(commit_sha1, commit_with_lfs);

    // Verify remote bare repository integrity + presence of all pushed inbox/YYYY/MM/ files
    git_fsck_strict(Path::new(&repo_path));
    let ls = Command::new("git")
        .arg("-C")
        .arg(&repo_path)
        .args(["ls-tree", "-r", "--name-only", "refs/heads/main"])
        .output()
        .unwrap();
    let tree_listing = String::from_utf8_lossy(&ls.stdout);
    assert!(tree_listing.contains(&rel_pdf), "missing {rel_pdf}");
    assert!(tree_listing.contains(&rel_lfs_ptr), "missing {rel_lfs_ptr}");

    // 3. Shred K_job + record completion directly in outbox.sqlite
    let remote_ref = format!("git:{}", &commit_with_lfs.to_hex().to_string()[..32]);
    bundle
        .mgr
        .mark_acknowledged_and_shred(&bundle.job.job_id, &remote_ref, now_unix_ms())
        .expect("mark_acknowledged_and_shred");
    assert!(
        !bundle
            .outbox_root
            .join(&bundle.job.sealed_spool_relpath)
            .exists()
    );
    let done = bundle.mgr.get_job(&bundle.job.job_id).unwrap();
    assert_eq!(done.state, OutboxJobState::Succeeded);
    assert_eq!(done.remote_object_ref.as_deref(), Some(remote_ref.as_str()));

    remove_dir_if_exists(&work_dir);
}
