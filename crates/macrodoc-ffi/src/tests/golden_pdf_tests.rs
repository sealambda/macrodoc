// SPDX-License-Identifier: MPL-2.0

use std::path::Path;
use std::sync::Arc;

use crate::MODELS_ROOT_TEST_MUTEX;
use crate::frame_plane::{build_arap_mesh_from_quad, resolve_ort_runtime_config, yuv_to_rgb8};

use super::{
    TempTestDir, TestFrameEngine, TestHardwareSurface, make_nv12_frame,
    synthesize_golden_barcode_nv12,
};

#[test]
fn shipped_c_abi_golden_multi_tile_barcode_and_non_inverted_polarity() {
    let _guard = MODELS_ROOT_TEST_MUTEX.lock().unwrap();
    let tmp = TempTestDir::new("macrodoc_ffi_golden");
    let spool_dir = tmp.join("spool");
    std::fs::create_dir_all(&spool_dir).unwrap();

    let (w, h) = (1280u32, 1280u32);
    let ean13 = "4006381333931";
    let (y_plane, uv_plane) = synthesize_golden_barcode_nv12(w, h, ean13);
    let surf = TestHardwareSurface::new_nv12(w, h, &y_plane, &uv_plane);
    let frame = make_nv12_frame(surf.as_ptr(), w, h, 1_000_000);
    let quad = [0.04f32, 0.04, 0.96, 0.04, 0.04, 0.96, 0.96, 0.96];

    let pdf_bytes = {
        let eng = TestFrameEngine::new(&spool_dir);
        let (rc, page_id) = eng.submit_still(1, &frame);
        assert_eq!(rc, 0);
        assert_eq!(eng.redewarp(page_id, Some(&quad), 0), 0);
        let bytes = eng.export_pdf_bytes(&tmp.join("golden_shipped.pdf"), "Shipped Golden Barcode");
        assert_eq!(eng.clear_batch(1), 0);
        bytes
    };

    assert!(pdf_bytes.starts_with(b"%PDF-"));
    assert!(
        pdf_bytes
            .windows(b"/JBIG2Decode".len())
            .any(|w| w == b"/JBIG2Decode"),
        "shipped golden PDF must use Segment Type 39 JBIG2Decode mask"
    );
    assert!(
        pdf_bytes
            .windows(b"ToUnicode".len())
            .any(|w| w == b"ToUnicode"),
        "shipped golden PDF must contain ToUnicode text layer"
    );

    let parsed = hayro_syntax::Pdf::new(Arc::new(pdf_bytes)).unwrap();
    let pixmaps = hayro::render_pdf(
        &parsed,
        400.0 / 72.0,
        hayro::hayro_interpret::InterpreterSettings::default(),
        &hayro::RenderSettings::default(),
        None,
    )
    .unwrap();
    assert_eq!(pixmaps.len(), 1);
    let rgba = pixmaps[0].data_as_u8_slice();
    assert!(
        rgba[0] > 210 && rgba[1] > 210 && rgba[2] > 210,
        "paper corner must be light (non-inverted polarity), got {:?}",
        &rgba[..4]
    );
    let total_px = rgba.len() / 4;
    let dark_count = rgba
        .as_chunks::<4>()
        .0
        .iter()
        .filter(|px| px[0] < 64 && px[1] < 64 && px[2] < 64)
        .count();
    assert!(
        dark_count > 0 && dark_count < total_px / 4,
        "ink coverage must be sparse foreground, got {dark_count}/{total_px}"
    );

    let luma: Vec<u8> = rgba
        .as_chunks::<4>()
        .0
        .iter()
        .map(|px| ((px[0] as u32 * 54 + px[1] as u32 * 183 + px[2] as u32 * 19) >> 8) as u8)
        .collect();
    let bc = macrodoc_ml::decode_barcodes_with_consensus(
        &luma,
        pixmaps[0].width() as usize,
        pixmaps[0].height() as usize,
        None,
    )
    .expect("EAN-13 must decode from shipped hayro-rendered PDF");
    assert_eq!(bc.raw_payload, ean13);

    let leftover_spool_files = std::fs::read_dir(&spool_dir)
        .unwrap()
        .filter_map(Result::ok)
        .filter(|e| {
            let s = e.file_name();
            let s = s.to_string_lossy();
            s.ends_with(".spool") || s.ends_with(".mdocstr2")
        })
        .count();
    assert_eq!(
        leftover_spool_files, 0,
        "clear_batch + destroy must leave zero spool files"
    );
}

fn build_bench_parity_pdf(
    spool_dir: &Path,
    w: u32,
    h: u32,
    y_plane: &[u8],
    uv_plane: &[u8],
    fixed_ts: i64,
) -> Vec<u8> {
    let mut rgb8 = vec![0u8; (w * h * 3) as usize];
    for r in 0..h as usize {
        for c in 0..w as usize {
            let yv = y_plane[r * w as usize + c];
            let uv_off = (r / 2) * w as usize + (c & !1);
            let rgb = yuv_to_rgb8(yv, uv_plane[uv_off], uv_plane[uv_off + 1], false);
            let dst = (r * w as usize + c) * 3;
            rgb8[dst..dst + 3].copy_from_slice(&rgb);
        }
    }
    let quad_norm = [[0.04, 0.04], [0.96, 0.04], [0.04, 0.96], [0.96, 0.96]];
    let (sx_max, sy_max) = ((w - 1) as f32, (h - 1) as f32);
    let corners_px = quad_norm.map(|[u, v]| [u * sx_max, v * sy_max]);
    let (_aspect, [doc_w, doc_h]) = macrodoc_imaging::arap_solver::estimate_page_aspect_and_dims(
        corners_px, w, h, 3100.0, None,
    );
    let mut mesh = build_arap_mesh_from_quad(17, 13, doc_w, doc_h, w, h, quad_norm);
    let (last_r, last_c) = (mesh.rows - 1, mesh.cols - 1);
    for &(r, c) in &[(0, 0), (0, last_c), (last_r, 0), (last_r, last_c)] {
        mesh.vertex_weights[r * mesh.cols + c] = 8.0;
    }

    let spool = macrodoc_vault::VolatileSpool::new(spool_dir, 128 * 1024 * 1024).unwrap();
    let mut gov = macrodoc_engine::MemoryGovernor::default();
    let cfg = macrodoc_engine::page_pipeline::BatchPipelineConfig {
        title: "Parity Doc".to_owned(),
        profile: macrodoc_imaging::CaptureProfile::ProfileAMrc,
        dpi: 400,
        enhancement: macrodoc_imaging::EnhancementParams {
            profile: macrodoc_imaging::CaptureProfile::ProfileAMrc,
            dpi: 400,
            ..macrodoc_imaging::EnhancementParams::default()
        },
        timestamp_utc_secs: Some(fixed_ts),
    };
    let ml_opts = macrodoc_engine::page_pipeline::MlPipelineOptions {
        ort: resolve_ort_runtime_config(),
        ..macrodoc_engine::page_pipeline::MlPipelineOptions::from_env()
    };
    let page = macrodoc_engine::page_pipeline::PageCaptureInput {
        raw_rgb8: &rgb8,
        width: w,
        height: h,
        doc_dims: Some([doc_w, doc_h]),
        format: macrodoc_imaging::PixelFormat::Nv12FullRange,
        mesh,
        text_spans: Vec::new(),
        glare_occluded: false,
    };
    macrodoc_engine::page_pipeline::run_rgb8_pages_pipeline_with_options(
        &spool,
        &mut gov,
        &cfg,
        &ml_opts,
        &[page],
    )
    .unwrap()
    .pdf_bytes
}

#[test]
fn c_abi_and_bench_pipeline_emit_byte_identical_pdf() {
    let _guard = MODELS_ROOT_TEST_MUTEX.lock().unwrap();
    let tmp = TempTestDir::new("macrodoc_ffi_pdf_parity");
    let c_spool_dir = tmp.join("c_spool");
    let b_spool_dir = tmp.join("b_spool");
    std::fs::create_dir_all(&c_spool_dir).unwrap();
    std::fs::create_dir_all(&b_spool_dir).unwrap();

    let (w, h) = (1280u32, 1280u32);
    let (y_plane, uv_plane) = synthesize_golden_barcode_nv12(w, h, "4006381333931");
    let surf = TestHardwareSurface::new_nv12(w, h, &y_plane, &uv_plane);
    let quad = [0.04f32, 0.04, 0.96, 0.04, 0.04, 0.96, 0.96, 0.96];
    let fixed_ts = 1_765_411_200i64;

    let c_abi_pdf = {
        let eng = TestFrameEngine::new(&c_spool_dir);
        eng.set_pdf_timestamp_override(Some(fixed_ts));
        let frame = make_nv12_frame(surf.as_ptr(), w, h, 2_000_000);
        let (rc, page_id) = eng.submit_still(1, &frame);
        assert_eq!(rc, 0);
        assert_eq!(eng.redewarp(page_id, Some(&quad), 0), 0);
        let bytes = eng.export_pdf_bytes(&tmp.join("c_abi.pdf"), "Parity Doc");
        assert_eq!(eng.clear_batch(1), 0);
        bytes
    };

    let bench_pdf = build_bench_parity_pdf(&b_spool_dir, w, h, &y_plane, &uv_plane, fixed_ts);
    assert_eq!(
        c_abi_pdf, bench_pdf,
        "shipped C ABI PDF and bench/library API PDF must be byte-identical"
    );
}
