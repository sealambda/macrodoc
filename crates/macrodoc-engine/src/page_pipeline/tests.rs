// SPDX-License-Identifier: MPL-2.0

use macrodoc_ml::decode_barcodes_with_consensus;

use super::*;
use crate::PHASE3_DIRTY_RSS_CEILING_BYTES;

fn make_mesh(rows: usize, cols: usize, w: u32, h: u32) -> ArapInputMesh {
    let n = rows * cols;
    let mut world_3d = Vec::with_capacity(n);
    let mut cam_uv_init = Vec::with_capacity(n);
    for r in 0..rows {
        for c in 0..cols {
            let u = c as f32 / (cols - 1) as f32;
            let v = r as f32 / (rows - 1) as f32;
            world_3d.push([u, v, 0.0]);
            cam_uv_init.push([u * (w - 1) as f32, v * (h - 1) as f32]);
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

#[test]
fn page_dims_shrink_both_sides_by_one_factor() {
    assert_eq!(fit_page_dims(640, 480), [640, 480]);
    assert_eq!(fit_page_dims(3000, 4000), [2480, 3307]);
    assert_eq!(fit_page_dims(4000, 3000), [3307, 2480]);
    assert_eq!(fit_page_dims(1754, 7016), [877, 3508]);
}

#[test]
fn end_to_end_multi_tile_cpu_pipeline_and_xor_zero() {
    let dir = std::env::temp_dir().join(format!("macrodoc_eng_test_{}", std::process::id()));
    std::fs::remove_dir_all(&dir).ok();
    let spool = VolatileSpool::new(&dir, 32 * 1024 * 1024).unwrap();
    let mut gov = MemoryGovernor::default();

    // Multi-tile 1280x1280 synthetic document -> triggers >= 4 CPU tiles cleanly.
    let (w, h) = (1280u32, 1280u32);
    let mut rgb = vec![235u8; (w * h * 3) as usize];
    for y in 200..400 {
        for x in 120..500 {
            if (x + y) % 7 < 2 {
                let off = ((y * w + x) * 3) as usize;
                rgb[off] = 15;
                rgb[off + 1] = 15;
                rgb[off + 2] = 18;
            }
        }
    }

    let cfg = BatchPipelineConfig {
        title: "Macrodoc Pipeline Test".to_owned(),
        profile: CaptureProfile::ProfileAMrc,
        dpi: 300,
        enhancement: EnhancementParams::default(),
        ..BatchPipelineConfig::default()
    };
    let page = PageCaptureInput {
        raw_rgb8: &rgb,
        width: w,
        height: h,
        doc_dims: None,
        format: PixelFormat::Nv12FullRange,
        mesh: make_mesh(17, 13, w, h),
        text_spans: vec![PdfTextSpan {
            text: "Total $42.00".to_owned(),
            bbox_norm: [0.1, 0.2, 0.4, 0.25],
        }],
        glare_occluded: false,
    };

    let res = run_rgb8_pages_pipeline(&spool, &mut gov, &cfg, &[page]).unwrap();
    assert!(res.jbig2_roundtrip_xor_zero);
    assert!(res.boundary_simple);
    assert!(res.min_det_j >= 0.15);
    assert!(res.processed_tiles >= 4);
    assert!(gov.estimated_dirty_rss_bytes() <= PHASE3_DIRTY_RSS_CEILING_BYTES);
    assert!(res.pdf_bytes.starts_with(b"%PDF-"));
    assert!(res.ocr_pending);
    assert!(res.tags.contains(&OCR_PENDING_TAG.to_owned()));

    let parsed = hayro_syntax::Pdf::new(Arc::new(res.pdf_bytes)).unwrap();
    let pix = hayro::render_pdf(
        &parsed,
        1.0,
        hayro::hayro_interpret::InterpreterSettings::default(),
        &hayro::RenderSettings::default(),
        None,
    )
    .unwrap();
    assert_eq!(pix.len(), 1);
    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn streaming_pipeline_decodes_post_dewarp_ean13_and_populates_grounded_extractions() {
    use rxing::Writer;

    let dir = std::env::temp_dir().join(format!("macrodoc_eng_bc_{}", std::process::id()));
    std::fs::remove_dir_all(&dir).ok();
    let spool = VolatileSpool::new(&dir, 32 * 1024 * 1024).unwrap();
    let mut gov = MemoryGovernor::default();

    let (w, h) = (1280u32, 1280u32);
    let mut rgb = vec![245u8; (w * h * 3) as usize];
    let matrix = rxing::MultiFormatWriter
        .encode("4006381333931", &rxing::BarcodeFormat::EAN_13, 640, 220)
        .unwrap();
    for y in 0..matrix.height() as usize {
        for x in 0..matrix.width() as usize {
            if matrix.get(x as u32, y as u32) {
                let off = ((320 + y) * w as usize + (240 + x)) * 3;
                rgb[off] = 15;
                rgb[off + 1] = 15;
                rgb[off + 2] = 15;
            }
        }
    }

    let cfg = BatchPipelineConfig::default();
    let page = PageCaptureInput {
        raw_rgb8: &rgb,
        width: w,
        height: h,
        doc_dims: None,
        format: PixelFormat::Nv12FullRange,
        mesh: make_mesh(17, 13, w, h),
        text_spans: Vec::new(),
        glare_occluded: false,
    };

    let out = run_rgb8_pages_pipeline(&spool, &mut gov, &cfg, &[page]).unwrap();
    let bc = out.decoded_barcodes[0].as_ref().expect("EAN-13 decoded");
    assert_eq!(bc.raw_payload, "4006381333931");
    assert!(bc.parity_verified);
    assert!(
        out.extractions
            .iter()
            .any(|e| e.field == "barcode_gtin" && e.status == ExtractionStatus::Verified)
    );
    let embedded =
        crate::extract_associated_file_bytes(&out.pdf_bytes, MACRODOC_RECORD_FILENAME, 262_144)
            .unwrap()
            .expect("macrodoc.json must be embedded as /AF");
    let rec: DocumentRecordV1 = serde_json::from_slice(&embedded).unwrap();
    assert_eq!(rec.schema, crate::DOCUMENT_RECORD_SCHEMA_V1);
    assert_eq!(rec.barcodes.len(), 1);
    assert_eq!(rec.barcodes[0].raw_payload, "4006381333931");
    assert!(
        rec.verified_extractions
            .iter()
            .any(|e| e.field == "barcode_gtin")
    );
    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn glare_occluded_override_forces_needs_review_and_review_tag() {
    let dir = std::env::temp_dir().join(format!("macrodoc_eng_glare_{}", std::process::id()));
    std::fs::remove_dir_all(&dir).ok();
    let spool = VolatileSpool::new(&dir, 32 * 1024 * 1024).unwrap();
    let mut gov = MemoryGovernor::default();

    let (w, h) = (1280u32, 1280u32);
    let rgb = vec![245u8; (w * h * 3) as usize];
    let page = PageCaptureInput {
        raw_rgb8: &rgb,
        width: w,
        height: h,
        doc_dims: None,
        format: PixelFormat::Nv12FullRange,
        mesh: make_mesh(17, 13, w, h),
        text_spans: Vec::new(),
        glare_occluded: true,
    };
    let out = run_rgb8_pages_pipeline(&spool, &mut gov, &BatchPipelineConfig::default(), &[page])
        .unwrap();
    assert!(out.tags.iter().any(|t| t == OCR_REVIEW_NEEDED_TAG));
    assert!(
        out.extractions
            .iter()
            .any(|e| { e.status == ExtractionStatus::NeedsReview && e.glare_or_crease_hazard })
    );
    std::fs::remove_dir_all(&dir).ok();
}

fn solve_inverse_homography_8x8(src_corners: [[f32; 2]; 4]) -> [f64; 8] {
    let mut h_inv = [[0.0f64; 8]; 8];
    let mut b_inv = [0.0f64; 8];
    let dst_uv = [[0.0f64, 0.0], [1.0, 0.0], [1.0, 1.0], [0.0, 1.0]];
    for i in 0..4 {
        let x = src_corners[i][0] as f64;
        let y = src_corners[i][1] as f64;
        let u = dst_uv[i][0];
        let v = dst_uv[i][1];
        h_inv[i * 2] = [x, y, 1.0, 0.0, 0.0, 0.0, -u * x, -u * y];
        b_inv[i * 2] = u;
        h_inv[i * 2 + 1] = [0.0, 0.0, 0.0, x, y, 1.0, -v * x, -v * y];
        b_inv[i * 2 + 1] = v;
    }
    for col in 0..8 {
        let mut piv = col;
        for r in (col + 1)..8 {
            if h_inv[r][col].abs() > h_inv[piv][col].abs() {
                piv = r;
            }
        }
        h_inv.swap(col, piv);
        b_inv.swap(col, piv);
        let inv = 1.0 / h_inv[col][col];
        for val in h_inv[col].iter_mut().skip(col) {
            *val *= inv;
        }
        b_inv[col] *= inv;
        let piv_row = h_inv[col];
        let piv_b = b_inv[col];
        for r in 0..8 {
            if r == col {
                continue;
            }
            let f = h_inv[r][col];
            for (dst, &src) in h_inv[r].iter_mut().zip(piv_row.iter()).skip(col) {
                *dst -= f * src;
            }
            b_inv[r] -= f * piv_b;
        }
    }
    b_inv
}

#[test]
fn dewarped_output_raster_decodes_barcode_without_barcode_locks() {
    use macrodoc_imaging::{sample_homography_grid, solve_4corner_homography};
    use rxing::Writer;

    // Render an upright EAN-13 barcode in document coordinates, forward-warp into tilted
    // camera pixels (~22 deg perspective skew so horizontal scanlines in camera space fail),
    // then run `G = H + delta` backward Lanczos-3 dewarping with ZERO `barcode_locks` and
    // prove `rxing` decodes cleanly from the dewarped output raster.
    let (doc_w, doc_h) = (960u32, 1280u32);
    let (src_w, src_h) = (1280u32, 1440u32);
    let matrix = rxing::MultiFormatWriter
        .encode("4006381333931", &rxing::BarcodeFormat::EAN_13, 540, 64)
        .unwrap();
    let mut doc_rgb = vec![245u8; (doc_w * doc_h * 3) as usize];
    for y in 0..matrix.height() as usize {
        for x in 0..matrix.width() as usize {
            if matrix.get(x as u32, y as u32) {
                let off = ((500 + y) * doc_w as usize + (210 + x)) * 3;
                doc_rgb[off] = 15;
                doc_rgb[off + 1] = 15;
                doc_rgb[off + 2] = 15;
            }
        }
    }

    // Camera perspective quad (~22.5 deg tilt + roll) inside `src_w x src_h` so horizontal
    // scanlines drop further than the 64px bar height and cannot decode without dewarping.
    let tl = [340.0f32, 110.0];
    let tr = [1040.0f32, 400.0];
    let br = [930.0f32, 1330.0];
    let bl = [90.0f32, 1020.0];
    let h_map = solve_4corner_homography(tl, tr, br, bl).unwrap();
    let b_inv = solve_inverse_homography_8x8([tl, tr, br, bl]);
    let mut src_rgb = vec![40u8; (src_w * src_h * 3) as usize];
    for sy in 0..src_h {
        for sx in 0..src_w {
            let x = sx as f64;
            let y = sy as f64;
            let w = b_inv[6] * x + b_inv[7] * y + 1.0;
            let u = (b_inv[0] * x + b_inv[1] * y + b_inv[2]) / w;
            let v = (b_inv[3] * x + b_inv[4] * y + b_inv[5]) / w;
            if (0.0..=1.0).contains(&u) && (0.0..=1.0).contains(&v) {
                let dx = ((u * (doc_w - 1) as f64).round() as usize).min(doc_w as usize - 1);
                let dy = ((v * (doc_h - 1) as f64).round() as usize).min(doc_h as usize - 1);
                let s_off = ((sy * src_w + sx) * 3) as usize;
                let d_off = (dy * doc_w as usize + dx) * 3;
                src_rgb[s_off..s_off + 3].copy_from_slice(&doc_rgb[d_off..d_off + 3]);
            }
        }
    }
    // Confirm tilted source pixels fail direct un-dewarped horizontal decode.
    let src_luma: Vec<u8> = src_rgb
        .as_chunks::<3>()
        .0
        .iter()
        .map(|p| ((p[0] as u32 * 54 + p[1] as u32 * 183 + p[2] as u32 * 19) >> 8) as u8)
        .collect();
    assert!(
        decode_barcodes_with_consensus(&src_luma, src_w as usize, src_h as usize, None).is_none()
    );

    let rows = 17usize;
    let cols = 13usize;
    let cam_uv_init = sample_homography_grid(rows, cols, &h_map);
    let mesh = ArapInputMesh {
        rows,
        cols,
        world_3d: vec![[0.0, 0.0, 0.0]; rows * cols],
        cam_uv_init,
        vertex_weights: vec![1.0; rows * cols],
        horiz_crease_prob: vec![0.0; (rows - 1) * cols],
        vert_crease_prob: vec![0.0; rows * (cols - 1)],
        textline_rows: vec![],
    };
    let dir = std::env::temp_dir().join(format!("macrodoc_eng_skew_bc_{}", std::process::id()));
    std::fs::remove_dir_all(&dir).ok();
    let spool = VolatileSpool::new(&dir, 32 * 1024 * 1024).unwrap();
    let mut gov = MemoryGovernor::default();
    let page = PageCaptureInput {
        raw_rgb8: &src_rgb,
        width: src_w,
        height: src_h,
        doc_dims: Some([doc_w, doc_h]),
        format: PixelFormat::Nv12FullRange,
        mesh,
        text_spans: Vec::new(),
        glare_occluded: false,
    };
    let out = run_rgb8_pages_pipeline(&spool, &mut gov, &BatchPipelineConfig::default(), &[page])
        .unwrap();
    let bc = out.decoded_barcodes[0]
        .as_ref()
        .expect("barcode must decode from output raster without barcode_locks");
    assert_eq!(bc.raw_payload, "4006381333931");
    std::fs::remove_dir_all(&dir).ok();
}
