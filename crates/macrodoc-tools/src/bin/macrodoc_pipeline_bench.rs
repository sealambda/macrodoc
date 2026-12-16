// SPDX-License-Identifier: MPL-2.0

//! Multi-tile (`>= 400 DPI`, `>= 2048 px` width) `C1`–`C8` end-to-end synthetic pipeline benchmark runner.
//!
//! Generates genuinely warped, shadowed, barcode-bearing multi-tile documents across categories
//! `C1`–`C8`, executes them through `run_rgb8_pages_pipeline` (`1088x1088` 4-slot tile pool,
//! `512x384` morphological closing + box illumination envelope, `VolatileSpool` 256-row bands,
//! `Segment Type 39` `PDF/A-2b`, post-dewarp `rxing` barcode consensus, and dynamic `ort` OCR /
//! explicit `macrodoc:ocr-pending` fallback), and writes `<out>/pdfs/*.pdf` + `<out>/report.json`.

#![forbid(unsafe_code)]

use std::path::{Path, PathBuf};
use std::process::ExitCode;

use serde::{Deserialize, Serialize};

use macrodoc_engine::{
    BatchPipelineConfig, MemoryGovernor, OCR_PENDING_TAG, PHASE3_DIRTY_RSS_CEILING_BYTES,
    PageCaptureInput, run_rgb8_pages_pipeline,
};
use macrodoc_imaging::arap_solver::ArapInputMesh;
use macrodoc_imaging::{CaptureProfile, EnhancementParams, PixelFormat};
use macrodoc_ml::{ExtractionStatus, validate_gs1_mod10};
use macrodoc_vault::VolatileSpool;

const BENCH_DOC_W: u32 = 2048;
const BENCH_DOC_H: u32 = 2560;
const BENCH_DPI: u32 = 400;

#[derive(Debug, Serialize, Deserialize)]
struct CategoryBenchResult {
    category: String,
    profile: String,
    ocr_mode: String,
    pdf_path: String,
    pdf_bytes: usize,
    width_px: u32,
    height_px: u32,
    dpi: u32,
    min_det_j: f32,
    boundary_simple: bool,
    jbig2_xor_zero: bool,
    barcode_decoded: bool,
    barcode_payload: Option<String>,
    critical_digits_verified: usize,
    critical_digits_hallucinated: usize,
    estimated_dirty_rss_bytes: usize,
}

#[derive(Debug, Serialize, Deserialize)]
struct PipelineBenchReport {
    mode: String,
    corpus_version: String,
    ocr_mode: String,
    category_count: usize,
    all_jbig2_xor_zero: bool,
    critical_digit_precision_pct: f64,
    barcode_parity_ok_count: usize,
    max_dirty_rss_bytes: usize,
    dirty_rss_ceiling_bytes: usize,
    results: Vec<CategoryBenchResult>,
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

fn encode_barcode_matrix(
    fmt: rxing::BarcodeFormat,
    payload: &str,
    target_w: i32,
    target_h: i32,
) -> Result<Vec<Vec<u8>>, String> {
    use rxing::Writer;
    let matrix = rxing::MultiFormatWriter
        .encode(payload, &fmt, target_w, target_h)
        .map_err(|e| format!("encode benchmark barcode: {e}"))?;
    let mw = matrix.width() as usize;
    let mh = matrix.height() as usize;
    let mut rows = Vec::with_capacity(mh);
    for y in 0..mh {
        let mut r = Vec::with_capacity(mw);
        for x in 0..mw {
            r.push(if matrix.get(x as u32, y as u32) {
                12u8
            } else {
                248u8
            });
        }
        rows.push(r);
    }
    Ok(rows)
}

fn render_barcode_into_page(
    rgb: &mut [u8],
    page_w: u32,
    page_h: u32,
    ox: u32,
    oy: u32,
    matrix: &[Vec<u8>],
) {
    // Paint a generous white quiet-zone pad around the barcode for reliable post-dewarp rxing decode.
    let mh = matrix.len() as u32;
    let mw = matrix.first().map_or(0, Vec::len) as u32;
    draw_rect(
        rgb,
        page_w,
        page_h,
        [
            ox.saturating_sub(32),
            oy.saturating_sub(32),
            (ox + mw + 32).min(page_w),
            (oy + mh + 32).min(page_h),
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

/// Forward-warps the rectified canonical document into camera space matching `synthetic_mesh`
/// and applies a spatially varying illumination/shadow field.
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

fn make_multi_tile_warped_document(
    cat: &str,
    w: u32,
    h: u32,
    qr_matrix: &[Vec<u8>],
    ean13_matrix: &[Vec<u8>],
) -> (Vec<u8>, ArapInputMesh, CaptureProfile, bool) {
    let base_paper = if cat == "C5_LowContrast_WhiteOnWhite" {
        [244u8, 244, 242]
    } else {
        [242u8, 240, 236]
    };
    let mut rectified = vec![0u8; (w * h * 3) as usize];
    for px in rectified.as_chunks_mut::<3>().0 {
        px.copy_from_slice(&base_paper);
    }

    let profile = if cat == "C8_Forensic_Color_Stamps" {
        CaptureProfile::ProfileBForensic
    } else {
        CaptureProfile::ProfileAMrc
    };

    // Multi-tile ink text strokes spanning both tile columns and all 3 tile rows.
    for line in 0..14u32 {
        let y0 = 140 + line * 160;
        if y0 + 28 < h {
            draw_rect(
                &mut rectified,
                w,
                h,
                [140, y0, w - 140, y0 + 24],
                [18, 20, 22],
            );
        }
    }

    if cat == "C8_Forensic_Color_Stamps" || cat == "C6_Mixed_Color_Receipts" {
        draw_rect(&mut rectified, w, h, [200, 1780, 740, 1940], [20, 50, 195]);
        draw_rect(&mut rectified, w, h, [820, 1780, 1380, 1940], [190, 25, 25]);
    }

    let expect_barcode = matches!(cat, "C2_Thermal_Receipts" | "C7_MultiSymbology_Barcodes");
    if cat == "C2_Thermal_Receipts" {
        render_barcode_into_page(&mut rectified, w, h, 240, 620, ean13_matrix);
    } else if cat == "C7_MultiSymbology_Barcodes" {
        render_barcode_into_page(&mut rectified, w, h, 300, 560, qr_matrix);
    }

    let wave = match cat {
        "C1_Perspective_Folded" => 36.0,
        "C3_Crumpled_Sheets" => 48.0,
        "C4_Curved_Book_Margin_Thumb" => 40.0,
        "C2_Thermal_Receipts" | "C7_MultiSymbology_Barcodes" => 24.0,
        _ => 12.0,
    };

    let warped_camera_rgb = forward_warp_and_shadow(&rectified, w, h, wave);
    (
        warped_camera_rgb,
        synthetic_mesh(25, 19, w, h, wave),
        profile,
        expect_barcode,
    )
}

fn evaluate_pipeline_extractions(
    out: &macrodoc_engine::PipelineOutput,
    expect_barcode: bool,
) -> Result<(usize, usize), String> {
    let mut verified = 0usize;
    let mut hallucinated = 0usize;

    for ext in &out.extractions {
        match ext.status {
            ExtractionStatus::Verified => {
                if ext.normalized_value.is_some() {
                    verified += 1;
                } else {
                    hallucinated += 1;
                }
            }
            ExtractionStatus::NeedsReview => {
                // Any unverified extraction carrying a non-null normalized_value is a hallucination defect.
                if ext.normalized_value.is_some() {
                    hallucinated += 1;
                }
            }
            ExtractionStatus::CandidatePrefill => {}
        }
    }

    if expect_barcode {
        assert!(
            verified >= 1,
            "barcode-bearing document must produce >= 1 grounded Verified extraction"
        );
    }

    // Verify GS1 Mod-10 negative invariant: flipping any check digit of decoded GTIN fails validation.
    for b in out.decoded_barcodes.iter().flatten() {
        if b.symbology == "EAN_13" && b.raw_payload.len() == 13 {
            assert!(validate_gs1_mod10(&b.raw_payload));
            let mut corrupted = b.raw_payload.clone().into_bytes();
            corrupted[12] = if corrupted[12] == b'0' { b'1' } else { b'0' };
            let corrupted_str =
                String::from_utf8(corrupted).map_err(|e| format!("non-utf8 barcode: {e}"))?;
            assert!(
                !validate_gs1_mod10(&corrupted_str),
                "corrupted GS1 check digit unexpectedly passed"
            );
        }
    }

    Ok((verified, hallucinated))
}

fn remove_dir_if_exists(dir: &Path) -> Result<(), String> {
    match std::fs::remove_dir_all(dir) {
        Ok(()) => Ok(()),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(err) => Err(format!("remove {}: {err}", dir.display())),
    }
}

fn parse_out_dir() -> PathBuf {
    let mut args = std::env::args().skip(1);
    while let Some(a) = args.next() {
        if a == "--out"
            && let Some(p) = args.next()
        {
            return PathBuf::from(p);
        }
    }
    PathBuf::from("target/pipeline-bench")
}

fn run_category_bench(
    cat: &str,
    pdf_dir: &Path,
    spool: &VolatileSpool,
    gov: &mut MemoryGovernor,
    qr_matrix: &[Vec<u8>],
    ean13_matrix: &[Vec<u8>],
) -> Result<CategoryBenchResult, String> {
    let (rgb, mesh, profile, expect_barcode) =
        make_multi_tile_warped_document(cat, BENCH_DOC_W, BENCH_DOC_H, qr_matrix, ean13_matrix);
    let cfg = BatchPipelineConfig {
        title: format!("Macrodoc {cat}"),
        profile,
        dpi: BENCH_DPI,
        enhancement: EnhancementParams {
            profile,
            dpi: BENCH_DPI,
            ..EnhancementParams::default()
        },
        ..BatchPipelineConfig::default()
    };
    let page = PageCaptureInput {
        raw_rgb8: &rgb,
        width: BENCH_DOC_W,
        height: BENCH_DOC_H,
        doc_dims: None,
        format: PixelFormat::Nv12FullRange,
        mesh,
        text_spans: Vec::new(),
        glare_occluded: false,
    };
    let mut out = run_rgb8_pages_pipeline(spool, gov, &cfg, &[page])
        .map_err(|e| format!("pipeline run for {cat}: {e}"))?;

    let ocr_mode = if out.ocr_pending {
        assert!(
            out.tags.iter().any(|t| t == OCR_PENDING_TAG),
            "ocr_pending pipeline output missing {OCR_PENDING_TAG} tag"
        );
        "ocr_pending".to_owned()
    } else {
        "ort_ppocrv5".to_owned()
    };

    // Strict post-dewarp barcode consensus directly on dewarped rendered pixels (zero unwarped fallback).
    let decoded_barcode = out.decoded_barcodes.pop().flatten();
    let barcode_decoded = decoded_barcode.is_some();
    if expect_barcode {
        assert!(
            barcode_decoded,
            "post-dewarp rxing barcode decode failed on {cat}"
        );
    }

    let pdf_path = pdf_dir.join(format!("{cat}.pdf"));
    std::fs::write(&pdf_path, &out.pdf_bytes)
        .map_err(|e| format!("write {}: {e}", pdf_path.display()))?;

    let (v, h_err) = evaluate_pipeline_extractions(&out, expect_barcode)?;
    let rss = gov.estimated_dirty_rss_bytes();

    Ok(CategoryBenchResult {
        category: cat.to_owned(),
        profile: format!("{profile:?}"),
        ocr_mode,
        pdf_path: pdf_path.display().to_string(),
        pdf_bytes: out.pdf_bytes.len(),
        width_px: BENCH_DOC_W,
        height_px: BENCH_DOC_H,
        dpi: BENCH_DPI,
        min_det_j: out.min_det_j,
        boundary_simple: out.boundary_simple,
        jbig2_xor_zero: out.jbig2_roundtrip_xor_zero,
        barcode_decoded,
        barcode_payload: decoded_barcode.map(|b| b.raw_payload),
        critical_digits_verified: v,
        critical_digits_hallucinated: h_err,
        estimated_dirty_rss_bytes: rss,
    })
}

fn run_bench(out_dir: &Path) -> Result<(), String> {
    let pdf_dir = out_dir.join("pdfs");
    let spool_dir = out_dir.join("spool");
    remove_dir_if_exists(&spool_dir)?;
    std::fs::create_dir_all(&pdf_dir).map_err(|e| format!("create {}: {e}", pdf_dir.display()))?;

    let spool = VolatileSpool::new(&spool_dir, 128 * 1024 * 1024)
        .map_err(|e| format!("create spool: {e}"))?;
    let mut gov = MemoryGovernor::default();

    let qr_matrix = encode_barcode_matrix(
        rxing::BarcodeFormat::QR_CODE,
        "https://macrodoc.org/doc/C7-MULTI-2026",
        400,
        400,
    )?;
    let ean13_matrix =
        encode_barcode_matrix(rxing::BarcodeFormat::EAN_13, "4006381333931", 720, 240)?;

    let categories = [
        "C1_Perspective_Folded",
        "C2_Thermal_Receipts",
        "C3_Crumpled_Sheets",
        "C4_Curved_Book_Margin_Thumb",
        "C5_LowContrast_WhiteOnWhite",
        "C6_Mixed_Color_Receipts",
        "C7_MultiSymbology_Barcodes",
        "C8_Forensic_Color_Stamps",
    ];

    let mut results = Vec::with_capacity(categories.len());
    let mut total_verified = 0usize;
    let mut total_hallucinated = 0usize;
    let mut all_xor_zero = true;
    let mut barcode_ok = 0usize;
    let mut max_rss = 0usize;
    let mut observed_ocr_mode = "ocr_pending".to_owned();

    for cat in categories {
        let res = run_category_bench(cat, &pdf_dir, &spool, &mut gov, &qr_matrix, &ean13_matrix)?;
        observed_ocr_mode = res.ocr_mode.clone();
        total_verified += res.critical_digits_verified;
        total_hallucinated += res.critical_digits_hallucinated;
        all_xor_zero &= res.jbig2_xor_zero;
        if res.barcode_decoded {
            barcode_ok += 1;
        }
        max_rss = max_rss.max(res.estimated_dirty_rss_bytes);
        results.push(res);
    }

    remove_dir_if_exists(&spool_dir)?;

    let precision = if total_verified + total_hallucinated == 0 {
        100.0
    } else {
        (total_verified as f64) * 100.0 / ((total_verified + total_hallucinated) as f64)
    };
    let report = PipelineBenchReport {
        mode: "synthetic".to_owned(),
        corpus_version: "phase1-c1-c8-multitile-v2".to_owned(),
        ocr_mode: observed_ocr_mode,
        category_count: results.len(),
        all_jbig2_xor_zero: all_xor_zero,
        critical_digit_precision_pct: precision,
        barcode_parity_ok_count: barcode_ok,
        max_dirty_rss_bytes: max_rss,
        dirty_rss_ceiling_bytes: PHASE3_DIRTY_RSS_CEILING_BYTES,
        results,
    };

    let report_path = out_dir.join("report.json");
    let json =
        serde_json::to_string_pretty(&report).map_err(|e| format!("serialize report: {e}"))?;
    std::fs::write(&report_path, json)
        .map_err(|e| format!("write {}: {e}", report_path.display()))?;
    println!(
        "Multi-tile C1-C8 ({}x{} @ {} DPI, ocr_mode={}) complete: {} categories, JBIG2 XOR==0={}, barcodes={}, digit precision={:.2}%, max_rss={} MiB, report={}",
        BENCH_DOC_W,
        BENCH_DOC_H,
        BENCH_DPI,
        report.ocr_mode,
        report.category_count,
        report.all_jbig2_xor_zero,
        report.barcode_parity_ok_count,
        report.critical_digit_precision_pct,
        report.max_dirty_rss_bytes / (1024 * 1024),
        report_path.display()
    );
    Ok(())
}

fn main() -> ExitCode {
    let out_dir = parse_out_dir();
    match run_bench(&out_dir) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("ERROR: {e}");
            ExitCode::from(1)
        }
    }
}
