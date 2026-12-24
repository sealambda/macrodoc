// SPDX-License-Identifier: MPL-2.0

use crate::{BackwardDisplacementGrid, EnhancementParams, IlluminationGrid, TileRect};

use super::resampler::{
    eval_backward_coord, eval_backward_coord_and_inv_jacobian, gather_lanczos3_linear,
};
use super::{
    RawImageView, TilePassAux, build_illumination_grid, build_illumination_grid_for_document,
    connected_bg_residual_max, process_document_tile,
};

#[test]
fn punctuation_rescue_and_layer2_residual_guard() {
    // Synthetic 8pt chart on white background (bg=245): includes '.' (decimal), '-' (minus),
    // faint '#2H' pencil stroke (luma delta ~0.12 in Mask==0 when noisy, or dark punctuation near text).
    let w = 256u32;
    let h = 256u32;
    let mut img = vec![245u8; (w * h * 3) as usize];

    // Dark glyph anchor block '$14' at y=100..124, x=60..90
    for y in 100..124 {
        for x in 60..90 {
            let off = ((y * w + x) * 3) as usize;
            img[off] = 20;
            img[off + 1] = 20;
            img[off + 2] = 20;
        }
    }
    // Small 3x3 decimal point '.' at y=120..123, x=96..99 (medium contrast gray 170 in linear ~0.40)
    for y in 120..123 {
        for x in 96..99 {
            let off = ((y * w + x) * 3) as usize;
            img[off] = 170;
            img[off + 1] = 170;
            img[off + 2] = 170;
        }
    }
    // Thin minus sign '-' at y=111..113, x=48..56 (3 px tall, 8 px wide)
    for y in 111..113 {
        for x in 48..56 {
            let off = ((y * w + x) * 3) as usize;
            img[off] = 160;
            img[off + 1] = 160;
            img[off + 2] = 160;
        }
    }

    let src = RawImageView {
        width: w,
        height: h,
        channels: 3,
        data: &img,
    };
    let grid = BackwardDisplacementGrid::identity(16, 16, w, h).unwrap();
    let illum = build_illumination_grid(src, 16, 16);
    let params = EnhancementParams::default();
    let rect = TileRect {
        x: 0,
        y: 0,
        width: w,
        height: h,
        halo_px: 0,
    };
    let out = process_document_tile(src, &grid, &illum, &params, rect, &TilePassAux::default());

    // Punctuation rescue must promote both the decimal point and minus sign into Layer 1 Mask == 1
    assert_eq!(
        out.strip_mrc_mask[(121 * w + 97) as usize],
        1,
        "decimal '.' dropped!"
    );
    assert_eq!(
        out.strip_mrc_mask[(112 * w + 52) as usize],
        1,
        "minus '-' dropped!"
    );

    // Faint #2H pencil shading (sRGB 224 -> linear ~0.745, above Sauvola threshold so it stays in Mask==0,
    // yet |I_norm - local_bg| ~0.19 > 0.04 so Layer 2 short-circuiting must refuse to collapse to 1-bit)
    let mut pencil = img.clone();
    for y in 180..200 {
        for x in 180..210 {
            let off = ((y * w + x) * 3) as usize;
            pencil[off] = 224;
            pencil[off + 1] = 224;
            pencil[off + 2] = 224;
        }
    }
    let src_pencil = RawImageView {
        width: w,
        height: h,
        channels: 3,
        data: &pencil,
    };
    let out_p = process_document_tile(
        src_pencil,
        &grid,
        &illum,
        &params,
        rect,
        &TilePassAux::default(),
    );
    assert!(
        out_p.stats.max_bg_residual > 0.04,
        "Layer 2 short-circuit guard must detect faint pencil mark (got {})",
        out_p.stats.max_bg_residual
    );

    // Connected-component gate: isolated 4-pixel 0.25 sensor speckle keeps <= 0.04,
    // while a 6x6 (36-pixel) 0.12 shading patch triggers > 0.04.
    let mut res_grid = vec![0.01f32; 32 * 32];
    res_grid[4 * 32 + 4] = 0.25;
    res_grid[4 * 32 + 5] = 0.25;
    res_grid[5 * 32 + 4] = 0.25;
    res_grid[5 * 32 + 5] = 0.25;
    assert!(connected_bg_residual_max(&res_grid, 32, 32, 0.04, 24) <= 0.04);
    for yy in 12..18 {
        for xx in 12..18 {
            res_grid[yy * 32 + xx] = 0.12;
        }
    }
    assert!(connected_bg_residual_max(&res_grid, 32, 32, 0.04, 24) > 0.04);
}

#[test]
fn jacobian_anisotropic_lanczos_prefilters_foreshortened_axis() {
    // High-frequency horizontal checkerboard in camera space (`x` alternates 20/240),
    // compressed 2x along u (`dx/du = 2.0`, `dy/dv = 1.0`).
    let src_w = 128u32;
    let src_h = 64u32;
    let mut src_buf = vec![0u8; (src_w * src_h * 3) as usize];
    for y in 0..src_h {
        for x in 0..src_w {
            let val = if (x & 1) == 0 { 20u8 } else { 240u8 };
            let off = ((y * src_w + x) * 3) as usize;
            src_buf[off] = val;
            src_buf[off + 1] = val;
            src_buf[off + 2] = val;
        }
    }
    let src = RawImageView {
        width: src_w,
        height: src_h,
        channels: 3,
        data: &src_buf,
    };
    let doc_w = 64u32;
    let doc_h = 64u32;
    let mut grid = BackwardDisplacementGrid::identity(16, 16, doc_w, doc_h).unwrap();
    for xy in grid.coords_xy.as_chunks_mut::<2>().0 {
        xy[0] *= 2.0; // dx/du = 2.0
    }
    let (cam, inv_j) = eval_backward_coord_and_inv_jacobian(&grid, 32.0, 32.0);
    // inv_j[0] should be ~0.5 (widening filter along compressed x axis), inv_j[3] ~1.0
    assert!((inv_j[0] - 0.5).abs() < 0.05, "inv_j={inv_j:?}");
    assert!((inv_j[3] - 1.0).abs() < 0.05, "inv_j={inv_j:?}");
    let aniso = gather_lanczos3_linear(src, cam, inv_j);
    let iso = gather_lanczos3_linear(src, cam, [1.0, 0.0, 0.0, 1.0]);
    // At Nyquist 2x minification, isotropic sampling aliases to extreme peak (`~240` or `~20`),
    // whereas Jacobian-anisotropic Lanczos-3 low-passes toward the linear mean (`~0.44`).
    let aniso_mid_dist = (aniso[0] - 0.44).abs();
    let iso_mid_dist = (iso[0] - 0.44).abs();
    assert!(
        aniso_mid_dist < iso_mid_dist,
        "expected anisotropic filter ({}) closer to mean than isotropic ({})",
        aniso[0],
        iso[0]
    );
}

#[test]
fn illumination_grid_512x384_morphological_closing_bridges_dark_ink_strokes() {
    let w = 1024u32;
    let h = 768u32;
    let mut img = vec![230u8; (w * h * 3) as usize];
    // Draw dark 4 px vertical ink bars across the page
    for y in 0..h {
        for x in (100..900).step_by(24) {
            for dx in 0..4 {
                let off = ((y * w + (x + dx)) * 3) as usize;
                img[off] = 15;
                img[off + 1] = 15;
                img[off + 2] = 15;
            }
        }
    }
    let src = RawImageView {
        width: w,
        height: h,
        channels: 3,
        data: &img,
    };
    let illum = build_illumination_grid(src, 512, 384);
    assert_eq!(illum.width, 512);
    assert_eq!(illum.height, 384);
    assert_eq!(illum.rgb_linear.len(), 512 * 384 * 3);
    let min_env = illum
        .rgb_linear
        .iter()
        .copied()
        .fold(f32::INFINITY, f32::min);
    assert!(
        min_env > 0.65,
        "morphological closing must bridge dark strokes (min_env={min_env})"
    );
}

#[test]
fn crease_cell_interpolates_continuously_without_nearest_neighbor_mosaic() {
    let grid = BackwardDisplacementGrid {
        width: 3,
        height: 3,
        output_doc_width: 21,
        output_doc_height: 21,
        coords_xy: vec![
            0.0, 0.0, 10.0, 0.0, 20.0, 0.0, 0.0, 10.0, 10.0, 10.0, 20.0, 10.0, 0.0, 20.0, 10.0,
            20.0, 20.0, 20.0,
        ],
        crease_mask: vec![1u8; 9],
        min_det_j: 1.0,
    };
    let p_a = eval_backward_coord(&grid, 2.0, 3.0);
    let p_b = eval_backward_coord(&grid, 3.0, 3.0);
    assert!(
        (p_a[0] - 2.0).abs() < 1e-4 && (p_b[0] - 3.0).abs() < 1e-4,
        "crease cell must evaluate smoothly, not snap to grid node: p_a={p_a:?}, p_b={p_b:?}"
    );
}

#[test]
fn document_space_illumination_ignores_dark_table_outside_warped_page() {
    let cam_w = 200u32;
    let cam_h = 200u32;
    // Dark table (RGB=20) everywhere, bright white document (RGB=240) ONLY in center [50..150, 50..150].
    let mut img = vec![20u8; (cam_w * cam_h * 3) as usize];
    for y in 50..150 {
        for x in 50..150 {
            let off = ((y * cam_w + x) * 3) as usize;
            img[off] = 240;
            img[off + 1] = 240;
            img[off + 2] = 240;
        }
    }
    let grid = BackwardDisplacementGrid {
        width: 2,
        height: 2,
        output_doc_width: 100,
        output_doc_height: 100,
        coords_xy: vec![50.0, 50.0, 149.0, 50.0, 50.0, 149.0, 149.0, 149.0],
        crease_mask: vec![0; 4],
        min_det_j: 1.0,
    };
    let src = RawImageView {
        width: cam_w,
        height: cam_h,
        channels: 3,
        data: &img,
    };
    let illum = build_illumination_grid_for_document(src, &grid, 16, 16);
    let min_env = illum
        .rgb_linear
        .iter()
        .copied()
        .fold(f32::INFINITY, f32::min);
    assert!(
        min_env > 0.80,
        "document-space illumination must sample inside page, not dark table (min_env={min_env})"
    );
}

#[test]
fn flatbed_photometry_removes_cast_shadow_and_keeps_solid_logo_in_jbig2_mask() {
    let w = 256u32;
    let h = 256u32;
    let mut img = vec![0u8; (w * h * 3) as usize];
    for y in 0..h {
        // Left half lit paper (225), right half under a smooth cast shadow (150).
        for x in 0..w {
            let t = ((x as f32 - 118.0) / 20.0).clamp(0.0, 1.0);
            let paper = (225.0 * (1.0 - t) + 150.0 * t).round() as u8;
            let off = ((y * w + x) * 3) as usize;
            img[off] = paper;
            img[off + 1] = paper;
            img[off + 2] = paper.saturating_sub(6);
        }
    }
    // Solid black logo block (50x50) in the lit region
    for y in 40..90 {
        for x in 40..90 {
            let off = ((y * w + x) * 3) as usize;
            img[off] = 18;
            img[off + 1] = 18;
            img[off + 2] = 18;
        }
    }

    let src = RawImageView {
        width: w,
        height: h,
        channels: 3,
        data: &img,
    };
    let grid = BackwardDisplacementGrid::identity(16, 16, w, h).unwrap();
    let illum = build_illumination_grid(src, 128, 128);
    let params = EnhancementParams::default();
    let rect = TileRect {
        x: 0,
        y: 0,
        width: w,
        height: h,
        halo_px: 0,
    };
    let out = process_document_tile(src, &grid, &illum, &params, rect, &TilePassAux::default());

    // Both lit paper (20, 200) and shadowed paper (220, 200) must normalize to pure flatbed white.
    let lit_off = ((200 * w + 20) * 3) as usize;
    let sh_off = ((200 * w + 220) * 3) as usize;
    assert!(
        out.strip_rgb8[lit_off] >= 250 && out.strip_rgb8[lit_off + 2] >= 250,
        "lit paper must reach flatbed white, got {:?}",
        &out.strip_rgb8[lit_off..lit_off + 3]
    );
    assert!(
        out.strip_rgb8[sh_off] >= 248 && out.strip_rgb8[sh_off + 2] >= 248,
        "shadowed paper must reach flatbed white, got {:?}",
        &out.strip_rgb8[sh_off..sh_off + 3]
    );

    // Interior of the solid black logo must remain solid in Layer 1 mask (no hollow center).
    let mut logo_mask_hits = 0usize;
    let mut logo_total = 0usize;
    for y in 44..86 {
        for x in 44..86 {
            logo_total += 1;
            if out.strip_mrc_mask[(y * w + x) as usize] == 1 {
                logo_mask_hits += 1;
            }
        }
    }
    assert!(
        logo_mask_hits * 100 >= logo_total * 95,
        "solid black logo interior must stay in Layer 1 mask ({logo_mask_hits}/{logo_total})"
    );
}

#[test]
#[ignore = "microbenchmark"]
fn bench_20_tile_50mp_cpu_throughput() {
    use std::time::Instant;
    // 20 tiles (4 cols x 5 rows of 1024x1024 valid, 1088x1088 halo=32 slots) -> 4096x5120 doc.
    let doc_w = 4096u32;
    let doc_h = 5120u32;
    let src_w = 4200u32;
    let src_h = 5240u32;
    let mut src_buf = vec![235u8; (src_w * src_h * 3) as usize];
    for y in (100..src_h - 100).step_by(48) {
        for x in 200..src_w - 200 {
            let off = ((y * src_w + x) * 3) as usize;
            src_buf[off] = 25;
            src_buf[off + 1] = 25;
            src_buf[off + 2] = 25;
        }
    }
    let src = RawImageView {
        width: src_w,
        height: src_h,
        channels: 3,
        data: &src_buf,
    };
    let mut grid = BackwardDisplacementGrid::identity(65, 45, doc_w, doc_h).unwrap();
    for r in 0..45usize {
        for c in 0..65usize {
            let idx = (r * 65 + c) * 2;
            grid.coords_xy[idx] += 40.0 + 12.0 * ((c as f32) / 64.0).sin();
            grid.coords_xy[idx + 1] += 40.0 + 8.0 * ((r as f32) / 44.0).sin();
        }
    }
    let illum = IlluminationGrid {
        width: 512,
        height: 384,
        rgb_linear: vec![0.88f32; 512 * 384 * 3],
    };
    let params = EnhancementParams::default();
    let aux = TilePassAux::default();

    let t0 = Instant::now();
    let mut total_px = 0usize;
    for row in 0..5u32 {
        for col in 0..4u32 {
            let rect = TileRect {
                x: col * 1024,
                y: row * 1024,
                width: 1024,
                height: 1024,
                halo_px: 32,
            };
            let out = process_document_tile(src, &grid, &illum, &params, rect, &aux);
            total_px += out.strip_mrc_mask.len();
        }
    }
    let elapsed_ms = t0.elapsed().as_secs_f64() * 1000.0;
    println!(
        "20-tile benchmark: total_px={total_px}, elapsed_ms={elapsed_ms:.2}, per_tile_ms={:.2}",
        elapsed_ms / 20.0
    );
    assert_eq!(total_px, 20 * 1024 * 1024);
}
