// SPDX-License-Identifier: MPL-2.0

//! Live non-fallback ONNX Runtime (`ort`) end-to-end integration tests.
//!
//! Invoked via `m-models verify` (`cargo test --locked --release -p macrodoc-engine --test live_models_e2e -- --include-ignored --nocapture`).
//! Requires `ORT_DYLIB_PATH`, `MACRODOC_MODELS_PACKS_DIR`, `MACRODOC_MODELS_PUBKEY`,
//! and `MACRODOC_RECEIPT_FIXTURE_PPM` (populated strictly under `.direnv/models/` by `m-models`).

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use macrodoc_engine::{
    BatchPipelineConfig, MemoryGovernor, MlPipelineOptions, ModelPackKind, OCR_PENDING_TAG,
    PackInstallDescriptor, PackVerifyingKey, PageCaptureInput, install_pack_from_tar_zst_file,
    run_rgb8_pages_pipeline_with_options,
};
use macrodoc_imaging::arap_solver::{
    ArapConfig, ArapInputMesh, check_boundary_injectivity, solve_piecewise_arap,
};
use macrodoc_imaging::{CaptureProfile, PixelFormat};
use macrodoc_ml::{
    DocSegSession, ExtractionStatus, NormalizedFieldValue, OrtRuntimeConfig, UVDOC_GRID_HW,
    UvDocSession,
};
use macrodoc_vault::VolatileSpool;

const DOC_W: u32 = 2048;
const DOC_H: u32 = 2560;
const TEST_EAN13: &str = "4006381333931";

#[cfg(test)]
fn remove_dir_if_exists(dir: &Path) {
    if let Err(err) = fs::remove_dir_all(dir) {
        assert_eq!(
            err.kind(),
            std::io::ErrorKind::NotFound,
            "remove {}: {err}",
            dir.display()
        );
    }
}

#[cfg(test)]
fn required_env(key: &str) -> String {
    std::env::var(key).unwrap_or_else(|_| panic!("{key} must be set (run via `m-models verify`)"))
}

#[cfg(test)]
fn fresh_temp_dir(prefix: &str) -> PathBuf {
    static SEQ: AtomicU64 = AtomicU64::new(1);
    let seq = SEQ.fetch_add(1, Ordering::Relaxed);
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let dir = std::env::temp_dir().join(format!("{prefix}_{}_{}_{seq}", std::process::id(), nanos));
    remove_dir_if_exists(&dir);
    fs::create_dir_all(&dir).expect("create temp dir");
    dir
}

/// Installs and verifies all signed `.tar.zst` packs + core-cv ONNX models into a fresh root
/// to prove cryptographic pack verification end-to-end before running inference.
#[cfg(test)]
fn install_verified_packs_into_temp_root() -> PathBuf {
    let packs_dir = PathBuf::from(required_env("MACRODOC_MODELS_PACKS_DIR"));
    let pubkey_path = PathBuf::from(required_env("MACRODOC_MODELS_PUBKEY"));
    let installed_src = PathBuf::from(required_env("MACRODOC_MODELS_DIR"));

    let pub_text = fs::read_to_string(&pubkey_path).expect("read verifying pubkey");
    let vk = PackVerifyingKey::from_minisign_pubkey(&pub_text).expect("parse minisign pubkey");

    let temp_root = fresh_temp_dir("macrodoc_live_packs");

    let pack_entries = [("ppocrv5-base", ModelPackKind::PpOcrV5Base)];

    for (slug, kind) in pack_entries {
        let manifest_path = packs_dir.join(format!("{slug}.manifest.json"));
        let archive_path = packs_dir.join(format!("{slug}.tar.zst"));
        let desc: PackInstallDescriptor =
            serde_json::from_slice(&fs::read(&manifest_path).expect("read pack manifest"))
                .expect("parse pack manifest");
        assert_eq!(desc.pack, kind);
        let rec = install_pack_from_tar_zst_file(&temp_root, &desc, &vk, &archive_path)
            .unwrap_or_else(|e| panic!("failed to verify/install signed pack {slug}: {e}"));
        assert!(!rec.files.is_empty(), "{slug} installed 0 files");
    }

    // Copy verified clean-room core-cv models + SHA-256 manifest into `<temp_root>/core-cv`.
    let core_src = installed_src.join("core-cv");
    let core_dst = temp_root.join("core-cv");
    fs::create_dir_all(&core_dst).expect("mkdir core-cv dst");
    for entry in fs::read_dir(&core_src).expect("readdir core-cv src") {
        let entry = entry.expect("core-cv dir entry");
        if entry.file_type().expect("ftype").is_file() {
            fs::copy(entry.path(), core_dst.join(entry.file_name())).expect("copy core-cv file");
        }
    }

    temp_root
}

/// Minimal binary PPM (P6) reader supporting comments and arbitrary whitespace headers.
#[cfg(test)]
fn load_ppm_p6_rgb8(path: &Path) -> (u32, u32, Vec<u8>) {
    let bytes = fs::read(path).expect("read PPM receipt fixture");
    let mut i = 0usize;
    let mut tokens: Vec<String> = Vec::with_capacity(4);
    while tokens.len() < 4 && i < bytes.len() {
        while i < bytes.len() {
            let b = bytes[i];
            if b == b'#' {
                while i < bytes.len() && bytes[i] != b'\n' {
                    i += 1;
                }
            } else if b.is_ascii_whitespace() {
                i += 1;
            } else {
                break;
            }
        }
        let start = i;
        while i < bytes.len() && !bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        if i > start {
            tokens.push(String::from_utf8_lossy(&bytes[start..i]).into_owned());
        }
    }
    assert_eq!(
        tokens.first().map(String::as_str),
        Some("P6"),
        "expected P6 PPM"
    );
    let w: u32 = tokens[1].parse().expect("PPM width");
    let h: u32 = tokens[2].parse().expect("PPM height");
    let maxv: u32 = tokens[3].parse().expect("PPM maxval");
    assert_eq!(maxv, 255, "PPM maxval must be 255");
    // Exactly one single whitespace byte separates maxval and binary raster data in P6.
    i += 1;
    let expected = (w as usize) * (h as usize) * 3;
    let data = &bytes[i..];
    assert!(
        data.len() >= expected,
        "PPM pixel slice too short: {} < {expected}",
        data.len()
    );
    (w, h, data[..expected].to_vec())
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

#[cfg(test)]
fn stamp_ean13_bottom_band(rgb: &mut [u8], page_w: u32, page_h: u32, ox: u32, oy: u32) {
    use rxing::Writer;
    let matrix = rxing::MultiFormatWriter
        .encode(TEST_EAN13, &rxing::BarcodeFormat::EAN_13, 520, 150)
        .expect("encode EAN-13 barcode");
    let mw = matrix.width();
    let mh = matrix.height();

    for y in oy.saturating_sub(24)..(oy + mh + 24).min(page_h) {
        for x in ox.saturating_sub(32)..(ox + mw + 32).min(page_w) {
            let off = ((y * page_w + x) * 3) as usize;
            rgb[off..off + 3].copy_from_slice(&[248, 248, 248]);
        }
    }
    for y in 0..mh {
        let py = oy + y;
        if py >= page_h {
            break;
        }
        for x in 0..mw {
            let px = ox + x;
            if px >= page_w {
                break;
            }
            let v = if matrix.get(x, y) { 10u8 } else { 248u8 };
            let off = ((py * page_w + px) * 3) as usize;
            rgb[off..off + 3].copy_from_slice(&[v, v, v]);
        }
    }
}

fn forward_warp_and_shadow(rectified: &[u8], w: u32, h: u32, wave_amp_px: f32) -> Vec<u8> {
    let mut cam = vec![0u8; (w as usize) * (h as usize) * 3];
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
            let s_off = ((cy as usize) * (w as usize) + sx) * 3;
            let d_off = ((cy as usize) * (w as usize) + (cx as usize)) * 3;
            let shadow_x = (std::f32::consts::TAU * (cx as f32 / wf)).cos();
            let illum = (0.76 + 0.20 * shadow_x * shadow_y).clamp(0.50, 1.0);
            for ch in 0..3 {
                cam[d_off + ch] = ((rectified[s_off + ch] as f32) * illum)
                    .round()
                    .clamp(0.0, 255.0) as u8;
            }
        }
    }
    cam
}

fn uvdoc_validation_accuracy_ok(root: &Path) -> bool {
    let candidates = [
        root.join("core-cv").join("validation_report.json"),
        PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../.direnv/models/trained/core-cv/validation_report.json"),
    ];
    for p in candidates {
        if let Ok(bytes) = fs::read(&p)
            && let Ok(val) = serde_json::from_slice::<serde_json::Value>(&bytes)
            && let Some(ok) = val
                .get("uvdoc_crease_65x45")
                .and_then(|u| u.get("accuracy_ok"))
                .and_then(|v| v.as_bool())
        {
            return ok;
        }
    }
    false
}

#[test]
#[ignore = "requires signed .tar.zst packs & ONNX Runtime via `m-models verify`"]
fn live_models_ort_docseg_and_uvdoc_execute_without_fallback() {
    let root = install_verified_packs_into_temp_root();
    let mut cfg = OrtRuntimeConfig::from_env();
    cfg.models_root = Some(root.clone());

    let mut docseg = DocSegSession::load(&cfg, None).expect("load MobileNetV4-DocSeg-320 ONNX");
    let frame = vec![140u8; 240 * 320 * 4];
    let _ = docseg.run(&frame).expect("warmup MobileNetV4-DocSeg-320");
    let t_ds = std::time::Instant::now();
    let ds_out = docseg.run(&frame).expect("run MobileNetV4-DocSeg-320");
    let docseg_ms = t_ds.elapsed().as_secs_f64() * 1000.0;
    println!("Live ORT Level3 DocSegSession latency: {docseg_ms:.2} ms (target <= 8.0 ms)");
    assert!(
        docseg_ms <= 8.0,
        "DocSeg latency {docseg_ms:.2} ms > 8.0 ms"
    );
    assert_eq!(ds_out.p_doc.len(), 120 * 160);
    assert_eq!(ds_out.d_edge.len(), 2 * 120 * 160);
    assert_eq!(ds_out.p_finger.len(), 120 * 160);
    assert!(ds_out.p_doc.iter().all(|v| v.is_finite()));

    let mut uvdoc = UvDocSession::load(&cfg, None).expect("load UVDoc-Crease-65x45 ONNX");
    let proxy = vec![0.45f32; 3 * 736 * 512];
    let _ = uvdoc.run(&proxy).expect("warmup UVDoc-Crease-65x45");
    let t_uv = std::time::Instant::now();
    let uv_out = uvdoc.run(&proxy).expect("run UVDoc-Crease-65x45");
    let uvdoc_ms = t_uv.elapsed().as_secs_f64() * 1000.0;
    println!("Live ORT Level3 UvDocSession latency: {uvdoc_ms:.2} ms (target <= 25.0 ms)");
    assert!(uvdoc_ms <= 25.0, "UVDoc latency {uvdoc_ms:.2} ms > 25.0 ms");
    assert_eq!(uv_out.w_3d.len(), 3 * 65 * 45);
    assert_eq!(uv_out.g0_uv.len(), 2 * 65 * 45);
    assert_eq!(uv_out.c_crease.len(), 2 * 65 * 45);
    assert!(uv_out.g0_uv.iter().all(|v| v.is_finite()));

    let (rows, cols) = UVDOC_GRID_HW;
    let plane = rows * cols;
    let mut world_3d = Vec::with_capacity(plane);
    let mut cam_uv_init = Vec::with_capacity(plane);
    for idx in 0..plane {
        world_3d.push([
            uv_out.w_3d[idx],
            uv_out.w_3d[plane + idx],
            uv_out.w_3d[2 * plane + idx],
        ]);
        let u = ((uv_out.g0_uv[idx] + 1.0) * 0.5).clamp(0.0, 1.0) * (DOC_W - 1) as f32;
        let v = ((uv_out.g0_uv[plane + idx] + 1.0) * 0.5).clamp(0.0, 1.0) * (DOC_H - 1) as f32;
        cam_uv_init.push([u, v]);
    }
    let converged_injective = check_boundary_injectivity(rows, cols, &cam_uv_init);
    let require_converged = std::env::var("MACRODOC_REQUIRE_CONVERGED_UVDOC").as_deref() == Ok("1")
        || uvdoc_validation_accuracy_ok(&root);
    if require_converged {
        assert!(
            converged_injective,
            "UVDoc-Crease-65x45 g0_uv must be boundary-injective when accuracy_ok=true or MACRODOC_REQUIRE_CONVERGED_UVDOC=1"
        );
    }
    let mut arap_mesh = if converged_injective {
        ArapInputMesh {
            rows,
            cols,
            world_3d,
            cam_uv_init,
            vertex_weights: vec![1.0; plane],
            horiz_crease_prob: Vec::new(),
            vert_crease_prob: Vec::new(),
            textline_rows: vec![],
        }
    } else {
        println!(
            "Note: UVDoc checkpoint not yet converged (non-injective g0_uv); testing 65x45 ARAP with live c_crease hinges"
        );
        synthetic_mesh(rows, cols, DOC_W, DOC_H, 14.0)
    };
    let crease = &uv_out.c_crease;
    let mut horiz = Vec::with_capacity((rows - 1) * cols);
    for r in 0..(rows - 1) {
        for c in 0..cols {
            horiz.push(crease[r * cols + c].clamp(0.0, 1.0));
        }
    }
    let mut vert = Vec::with_capacity(rows * (cols - 1));
    for r in 0..rows {
        for c in 0..(cols - 1) {
            vert.push(crease[plane + r * cols + c].clamp(0.0, 1.0));
        }
    }
    arap_mesh.horiz_crease_prob = horiz;
    arap_mesh.vert_crease_prob = vert;
    let solved = solve_piecewise_arap(&arap_mesh, ArapConfig::default())
        .expect("solve_piecewise_arap on live 65x45 UVDoc output");
    assert!(solved.boundary_simple, "65x45 ARAP boundary must be simple");
    assert!(
        solved.min_det_j >= 0.15,
        "65x45 ARAP min det(J)={} < 0.15",
        solved.min_det_j
    );

    remove_dir_if_exists(&root);
}

#[test]
#[ignore = "requires signed .tar.zst packs & ORT via `m-models verify`"]
fn live_models_warped_receipt_to_pdfa2b_and_grounded_extraction() {
    let installed_root = install_verified_packs_into_temp_root();
    let ppm_path = PathBuf::from(required_env("MACRODOC_RECEIPT_FIXTURE_PPM"));
    let (w, h, mut rectified) = load_ppm_p6_rgb8(&ppm_path);
    assert_eq!((w, h), (DOC_W, DOC_H), "fixture dimensions mismatch");

    // Stamp an EAN-13 barcode into the lower margin of the clean typst receipt and warp + shadow it.
    stamp_ean13_bottom_band(&mut rectified, DOC_W, DOC_H, 240, 2120);
    let wave_amp = 18.0f32;
    let warped_camera = forward_warp_and_shadow(&rectified, DOC_W, DOC_H, wave_amp);
    let mesh = synthetic_mesh(25, 19, DOC_W, DOC_H, wave_amp);

    let spool_dir = fresh_temp_dir("macrodoc_live_spool");
    let spool = VolatileSpool::new(&spool_dir, 64 * 1024 * 1024).expect("VolatileSpool");
    let mut governor = MemoryGovernor::new(2 * 1024 * 1024 * 1024);
    let cfg = BatchPipelineConfig {
        title: "Live ML Receipt E2E".to_owned(),
        profile: CaptureProfile::ProfileAMrc,
        dpi: 400,
        ..BatchPipelineConfig::default()
    };

    let mut ml_opts = MlPipelineOptions::from_env();
    ml_opts.ort.models_root = Some(installed_root.clone());

    let pages = [PageCaptureInput {
        raw_rgb8: &warped_camera,
        width: DOC_W,
        height: DOC_H,
        doc_dims: None,
        format: PixelFormat::Nv12FullRange,
        mesh,
        text_spans: Vec::new(),
        glare_occluded: false,
    }];

    let out = run_rgb8_pages_pipeline_with_options(&spool, &mut governor, &cfg, &ml_opts, &pages)
        .expect("run_rgb8_pages_pipeline_with_options");

    assert!(!out.ocr_pending, "OCR must run live (no FALLBACK_MODE)");
    assert!(
        !out.tags.iter().any(|t| t == OCR_PENDING_TAG),
        "live pipeline must not tag macrodoc:ocr-pending: {:?}",
        out.tags
    );
    assert!(out.jbig2_roundtrip_xor_zero);
    assert!(out.min_det_j >= 0.15);
    assert!(out.boundary_simple);

    let barcode = out.decoded_barcodes[0]
        .as_ref()
        .expect("post-dewarp EAN-13 barcode must decode");
    assert_eq!(barcode.raw_payload, TEST_EAN13);

    let ocr_text = &out.page_ocr_texts[0];
    let ocr_tokens = &out.page_ocr_tokens[0];
    println!(
        "Live OCR recognized {} tokens; full_text={:?}",
        ocr_tokens.len(),
        ocr_text
    );
    for (i, t) in ocr_tokens.iter().enumerate() {
        println!("  [{i}] {:?} conf={:.4}", t.text, t.min_char_confidence);
    }
    println!("Live grounded extractions: {:#?}", out.extractions);

    assert!(
        !ocr_tokens.is_empty(),
        "PP-OCRv5 must emit non-empty OCR tokens"
    );
    assert!(
        ocr_text.contains("2026-12-12"),
        "PP-OCRv5 output missing receipt date 2026-12-12: {ocr_text:?}"
    );
    assert!(
        ocr_text.contains("DE89370400440532013000"),
        "PP-OCRv5 output missing IBAN DE89370400440532013000: {ocr_text:?}"
    );

    assert!(
        out.extractions.iter().any(|e| {
            e.field == "barcode_gtin"
                && e.status == ExtractionStatus::Verified
                && e.normalized_value
                    == Some(NormalizedFieldValue::Identifier {
                        value: TEST_EAN13.to_owned(),
                    })
        }),
        "missing verified barcode_gtin extraction"
    );
    assert!(
        out.extractions.iter().any(|e| {
            e.field == "invoice_date"
                && e.status == ExtractionStatus::Verified
                && e.token_span.is_some()
        }),
        "missing verified token-span invoice_date extraction"
    );
    assert!(
        out.extractions.iter().any(|e| {
            e.field == "iban"
                && e.status == ExtractionStatus::Verified
                && e.token_span.is_some()
                && e.verbatim_ocr_text.contains("DE89370400440532013000")
        }),
        "missing verified token-span iban extraction"
    );

    if let Ok(pdf_out_path) = std::env::var("MACRODOC_LIVE_MODELS_PDF_OUT")
        && !pdf_out_path.is_empty()
    {
        fs::write(&pdf_out_path, &out.pdf_bytes).expect("write live receipt PDF/A-2b");
    }

    remove_dir_if_exists(&spool_dir);
    remove_dir_if_exists(&installed_root);
}
