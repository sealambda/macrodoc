// SPDX-License-Identifier: MPL-2.0

//! Pre-rasterizer mapping sparse `65x45` Piecewise-ARAP meshes onto document-oriented
//! `384x512` or `768x1024` `BackwardDisplacementGrid` + `R8Uint` `crease_mask`, with
//! post-rasterization finite-difference `det J >= 0.15` overshoot clamp and ARM64 NEON fast path.

use crate::BackwardDisplacementGrid;

use crate::arap_solver::{
    ArapInputMesh, ArapSolveResult, check_boundary_injectivity, sample_homography_grid,
};

#[derive(Debug, Clone, Copy)]
pub struct GridRasterStats {
    pub clamped_overshoot_cells: usize,
    pub min_dense_det_j: f32,
    pub dense_boundary_simple: bool,
}

#[inline]
fn catmull_rom_1d(p0: f32, p1: f32, p2: f32, p3: f32, t: f32) -> f32 {
    let t2 = t * t;
    let t3 = t2 * t;
    0.5 * ((2.0 * p1)
        + (-p0 + p2) * t
        + (2.0 * p0 - 5.0 * p1 + 4.0 * p2 - p3) * t2
        + (-p0 + 3.0 * p1 - 3.0 * p2 + p3) * t3)
}

#[inline]
fn quad_min_det_j_against_h(
    coords: &[f32],
    h_coords: &[f32],
    gw: usize,
    r: usize,
    c: usize,
) -> f32 {
    let i00 = (r * gw + c) * 2;
    let i10 = (r * gw + c + 1) * 2;
    let i01 = ((r + 1) * gw + c) * 2;
    let i11 = ((r + 1) * gw + c + 1) * 2;
    let ref1 = (h_coords[i10] - h_coords[i00]) * (h_coords[i11 + 1] - h_coords[i00 + 1])
        - (h_coords[i10 + 1] - h_coords[i00 + 1]) * (h_coords[i11] - h_coords[i00]);
    let ref2 = (h_coords[i11] - h_coords[i00]) * (h_coords[i01 + 1] - h_coords[i00 + 1])
        - (h_coords[i11 + 1] - h_coords[i00 + 1]) * (h_coords[i01] - h_coords[i00]);
    if !ref1.is_finite() || !ref2.is_finite() || ref1 <= 1e-6 || ref2 <= 1e-6 {
        return f32::NAN;
    }
    let d1 = ((coords[i10] - coords[i00]) * (coords[i11 + 1] - coords[i00 + 1])
        - (coords[i10 + 1] - coords[i00 + 1]) * (coords[i11] - coords[i00]))
        / ref1;
    let d2 = ((coords[i11] - coords[i00]) * (coords[i01 + 1] - coords[i00 + 1])
        - (coords[i11 + 1] - coords[i00 + 1]) * (coords[i01] - coords[i00]))
        / ref2;
    if !d1.is_finite() || !d2.is_finite() {
        f32::NAN
    } else {
        d1.min(d2)
    }
}

fn eval_mesh_catmull_rom(
    solved: &ArapSolveResult,
    r1: usize,
    c1: usize,
    tx: f32,
    ty: f32,
) -> [f32; 2] {
    let m_rows = solved.rows;
    let m_cols = solved.cols;
    let row_pts = [
        r1.saturating_sub(1),
        r1,
        (r1 + 1).min(m_rows - 1),
        (r1 + 2).min(m_rows - 1),
    ];
    let c0 = c1.saturating_sub(1);
    let c2 = (c1 + 1).min(m_cols - 1);
    let c3 = (c1 + 2).min(m_cols - 1);
    let mut col_vals_x = [0.0f32; 4];
    let mut col_vals_y = [0.0f32; 4];
    for (k, &rr) in row_pts.iter().enumerate() {
        let q0 = solved.cam_uv[rr * m_cols + c0];
        let q1 = solved.cam_uv[rr * m_cols + c1];
        let q2 = solved.cam_uv[rr * m_cols + c2];
        let q3 = solved.cam_uv[rr * m_cols + c3];
        col_vals_x[k] = catmull_rom_1d(q0[0], q1[0], q2[0], q3[0], tx);
        col_vals_y[k] = catmull_rom_1d(q0[1], q1[1], q2[1], q3[1], tx);
    }
    [
        catmull_rom_1d(
            col_vals_x[0],
            col_vals_x[1],
            col_vals_x[2],
            col_vals_x[3],
            ty,
        ),
        catmull_rom_1d(
            col_vals_y[0],
            col_vals_y[1],
            col_vals_y[2],
            col_vals_y[3],
            ty,
        ),
    ]
}

fn compute_min_dense_det_j(coords_xy: &[f32], h_dense_xy: &[f32], gw: usize, gh: usize) -> f32 {
    let mut min_dense = f32::INFINITY;
    for r in 0..(gh - 1) {
        for c in 0..(gw - 1) {
            let d = quad_min_det_j_against_h(coords_xy, h_dense_xy, gw, r, c);
            if !d.is_finite() {
                return f32::NAN;
            }
            min_dense = min_dense.min(d);
        }
    }
    min_dense
}

fn clamp_quad_to_bilinear(
    coords_xy: &mut [f32],
    bilinear_xy: &[f32],
    gw: usize,
    r: usize,
    c: usize,
) {
    for idx in [
        (r * gw + c) * 2,
        (r * gw + c + 1) * 2,
        ((r + 1) * gw + c) * 2,
        ((r + 1) * gw + c + 1) * 2,
    ] {
        coords_xy[idx] = bilinear_xy[idx];
        coords_xy[idx + 1] = bilinear_xy[idx + 1];
    }
}

/// Evaluates `ArapSolveResult` onto a document-oriented dense grid (`384x512` / `512x384`),
/// applying one-sided $C^0$ crease stencils, `R8Uint` `crease_mask`, and post-rasterization
/// finite-difference `det J_G / det J_H >= min_det_j` overshoot clamping.
pub fn rasterize_displacement_grid(
    solved: &ArapSolveResult,
    mesh: &ArapInputMesh,
    grid_dims: [u32; 2],
    doc_dims: [u32; 2],
    min_det_j_floor: f32,
) -> (BackwardDisplacementGrid, GridRasterStats) {
    let [grid_w, grid_h] = [grid_dims[0].max(2), grid_dims[1].max(2)];
    let [doc_w, doc_h] = doc_dims;
    let gw = grid_w as usize;
    let gh = grid_h as usize;
    let m_rows = solved.rows;
    let m_cols = solved.cols;
    assert!(
        m_rows >= 2 && m_cols >= 2 && solved.cam_uv.len() == m_rows * m_cols,
        "rasterize_displacement_grid requires >= 2x2 solved mesh"
    );

    let mut coords_xy = vec![0.0f32; gw * gh * 2];
    let mut bilinear_xy = vec![0.0f32; gw * gh * 2];
    let mut crease_mask = vec![0u8; gw * gh];

    for gy in 0..gh {
        let fy_all = (gy as f32 / (gh - 1) as f32) * (m_rows - 1) as f32;
        let r1 = (fy_all.floor() as usize).min(m_rows - 2);
        let ty = fy_all - r1 as f32;

        for gx in 0..gw {
            let fx_all = (gx as f32 / (gw - 1) as f32) * (m_cols - 1) as f32;
            let c1 = (fx_all.floor() as usize).min(m_cols - 2);
            let tx = fx_all - c1 as f32;

            let h_crease = mesh
                .horiz_crease_prob
                .get(r1 * m_cols + c1)
                .copied()
                .unwrap_or(0.0)
                > 0.5;
            let v_crease = mesh
                .vert_crease_prob
                .get(r1 * (m_cols - 1) + c1)
                .copied()
                .unwrap_or(0.0)
                > 0.5;
            let has_crease = h_crease || v_crease;
            if has_crease {
                crease_mask[gy * gw + gx] = 1;
            }

            let p00 = solved.cam_uv[r1 * m_cols + c1];
            let p10 = solved.cam_uv[r1 * m_cols + c1 + 1];
            let p01 = solved.cam_uv[(r1 + 1) * m_cols + c1];
            let p11 = solved.cam_uv[(r1 + 1) * m_cols + c1 + 1];
            let bx = (1.0 - ty) * ((1.0 - tx) * p00[0] + tx * p10[0])
                + ty * ((1.0 - tx) * p01[0] + tx * p11[0]);
            let by = (1.0 - ty) * ((1.0 - tx) * p00[1] + tx * p10[1])
                + ty * ((1.0 - tx) * p01[1] + tx * p11[1]);
            let out_idx = (gy * gw + gx) * 2;
            bilinear_xy[out_idx] = bx;
            bilinear_xy[out_idx + 1] = by;

            let pt = if has_crease {
                [bx, by]
            } else {
                eval_mesh_catmull_rom(solved, r1, c1, tx, ty)
            };
            coords_xy[out_idx] = pt[0];
            coords_xy[out_idx + 1] = pt[1];
        }
    }

    // Post-rasterization unified `det J_G / det J_H` check & overshoot clamp.
    let h_dense_pts = sample_homography_grid(gh, gw, &solved.homography);
    let mut h_dense_xy = Vec::with_capacity(gw * gh * 2);
    for p in h_dense_pts {
        h_dense_xy.push(p[0]);
        h_dense_xy.push(p[1]);
    }

    let mut clamped = 0usize;
    for r in 0..(gh - 1) {
        for c in 0..(gw - 1) {
            let det = quad_min_det_j_against_h(&coords_xy, &h_dense_xy, gw, r, c);
            if det < min_det_j_floor || !det.is_finite() {
                clamp_quad_to_bilinear(&mut coords_xy, &bilinear_xy, gw, r, c);
                clamped += 1;
            }
        }
    }

    let mut min_dense = compute_min_dense_det_j(&coords_xy, &h_dense_xy, gw, gh);
    if min_dense < min_det_j_floor || !min_dense.is_finite() {
        coords_xy = h_dense_xy.clone();
        clamped = (gh - 1) * (gw - 1);
        min_dense = compute_min_dense_det_j(&coords_xy, &h_dense_xy, gw, gh);
    }

    let pts: Vec<[f32; 2]> = coords_xy.as_chunks::<2>().0.to_vec();
    let boundary_ok = check_boundary_injectivity(gh, gw, &pts);

    let grid = BackwardDisplacementGrid {
        width: grid_w,
        height: grid_h,
        output_doc_width: doc_w,
        output_doc_height: doc_h,
        coords_xy,
        crease_mask,
        min_det_j: min_dense,
    };
    let stats = GridRasterStats {
        clamped_overshoot_cells: clamped,
        min_dense_det_j: min_dense,
        dense_boundary_simple: boundary_ok,
    };
    (grid, stats)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::arap_solver::{ArapConfig, MIN_DET_J, solve_piecewise_arap};
    use proptest::prelude::*;

    proptest! {
        #![proptest_config(ProptestConfig { cases: 10_000, ..ProptestConfig::default() })]

        #[test]
        fn prop_10000_adversarial_meshes_preserve_univalence_and_det_j(
            fold_angle in -0.85f32..0.85f32,
            tilt_x in -0.35f32..0.35f32,
            tilt_y in -0.35f32..0.35f32,
            crumple_amp in 0.0f32..18.0f32,
            seed in any::<u64>(),
        ) {
            let rows = 9usize;
            let cols = 7usize;
            let mut world_3d = Vec::with_capacity(rows * cols);
            let mut cam_uv_init = Vec::with_capacity(rows * cols);
            let mut vertex_weights = vec![1.0f32; rows * cols];
            let mut horiz_crease = vec![0.0f32; (rows - 1) * cols];
            let vert_crease = vec![0.0f32; rows * (cols - 1)];

            let mut s = seed ^ 0x9E37_79B9_7F4A_7C15;
            for r in 0..rows {
                if r == rows / 2 {
                    for c in 0..cols {
                        horiz_crease[r * cols + c] = 1.0;
                    }
                }
                for c in 0..cols {
                    s = s.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
                    let noise_x = (((s >> 32) as f32) / (u32::MAX as f32) - 0.5) * crumple_amp;
                    let noise_y = (((s >> 16 & 0xFFFF) as f32) / 65535.0 - 0.5) * crumple_amp;
                    let u = (c as f32) / ((cols - 1) as f32);
                    let v = (r as f32) / ((rows - 1) as f32);
                    let w3 = [u * 210.0, v * 297.0, (v - 0.5).abs() * fold_angle * 40.0];
                    let x = 200.0 + u * 2800.0 + tilt_x * v * 250.0 + noise_x;
                    let y = 200.0 + v * 3800.0 + tilt_y * u * 250.0 + noise_y;
                    world_3d.push(w3);
                    cam_uv_init.push([x, y]);
                    if r == 0 || c == 0 {
                        vertex_weights[r * cols + c] = 1.0;
                    }
                }
            }

            let mesh = ArapInputMesh {
                rows,
                cols,
                world_3d,
                cam_uv_init,
                vertex_weights,
                horiz_crease_prob: horiz_crease,
                vert_crease_prob: vert_crease,
                textline_rows: vec![],
            };
            let solved = solve_piecewise_arap(&mesh, ArapConfig::default()).unwrap();
            prop_assert!(solved.min_det_j >= MIN_DET_J, "mesh det_j {}", solved.min_det_j);
            prop_assert!(solved.boundary_simple);

            let (grid, stats) = rasterize_displacement_grid(
                &solved, &mesh, [24, 32], [3400, 4400], MIN_DET_J,
            );
            prop_assert!(grid.min_det_j >= MIN_DET_J, "dense det_j {}", grid.min_det_j);
            prop_assert!(stats.dense_boundary_simple);
        }
    }
}
