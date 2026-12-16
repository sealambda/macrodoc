// SPDX-License-Identifier: MPL-2.0

//! Projective `G = H + delta` residual geometry solver.
//!
//! Models every document backward map as an exact closed-form 8-DoF planar homography `H`
//! (`[0, 1]^2 -> camera ROI px`) plus a crease-weighted Gauss-Seidel/SOR Laplacian residual `delta`
//! on the `65x45` grid, enforcing bounded-domain `Meisters-Olech` univalence with unified
//! `det J_G / det J_H >= 0.15` normalization and backtracking homotopy.

mod homography;
#[cfg(test)]
mod tests;

use thiserror::Error;

pub use homography::{
    ProjectiveHomography, estimate_page_aspect_and_dims, fit_dlt_homography_from_grid, orient2d,
    sample_homography_grid, solve_4corner_homography,
};

use homography::build_safe_projective_reference;

pub const MESH_ROWS: usize = 65;
pub const MESH_COLS: usize = 45;
pub const MIN_DET_J: f32 = 0.15;

#[derive(Debug, Error)]
pub enum ArapError {
    #[error("invalid mesh vertex buffer length (expected {expected}, got {actual})")]
    InvalidMeshLength { expected: usize, actual: usize },
    #[error("singular projective homography system")]
    SingularHomography,
}

/// Input `rows x cols` predicted mesh from `UVDoc-Crease-65x45` (canonical `65x45`, `17x13` in tiny tests).
#[derive(Debug, Clone)]
pub struct ArapInputMesh {
    pub rows: usize,
    pub cols: usize,
    /// Predicted 3D surface coordinates `W_hat` (normalized units), `rows * cols`.
    pub world_3d: Vec<[f32; 3]>,
    /// Predicted 2D camera pixel coordinates `G_0`, `rows * cols`.
    pub cam_uv_init: Vec<[f32; 2]>,
    /// Confidence weights per vertex `[0.0, 1.0]`.
    pub vertex_weights: Vec<f32>,
    /// Crease break probabilities `C_ij in [0, 1]` on grid edges: horizontal `(rows-1)*cols`, vertical `rows*(cols-1)`.
    pub horiz_crease_prob: Vec<f32>,
    pub vert_crease_prob: Vec<f32>,
    /// Optional straight text-line baseline constraints: `(r, c_start..=c_end)` should align smoothly in output.
    pub textline_rows: Vec<(usize, usize, usize)>,
}

#[derive(Debug, Clone, Copy)]
pub struct ArapConfig {
    pub lambda_data: f64,
    pub lambda_smooth: f64,
    pub lambda_line: f64,
    pub max_iterations: usize,
    pub min_det_j: f32,
}

impl Default for ArapConfig {
    fn default() -> Self {
        Self {
            lambda_data: 4.0,
            lambda_smooth: 0.75,
            lambda_line: 0.5,
            max_iterations: 28,
            min_det_j: MIN_DET_J,
        }
    }
}

#[derive(Debug, Clone)]
pub struct ArapSolveResult {
    pub rows: usize,
    pub cols: usize,
    pub cam_uv: Vec<[f32; 2]>,
    pub homography: ProjectiveHomography,
    pub used_planar_fast_path: bool,
    pub min_det_j: f32,
    pub boundary_simple: bool,
}

/// Checks whether a closed perimeter polygon of `rows x cols` boundary vertices has zero non-adjacent intersections.
pub fn check_boundary_injectivity(rows: usize, cols: usize, uv: &[[f32; 2]]) -> bool {
    if rows < 2 || cols < 2 || uv.len() != rows * cols {
        return false;
    }
    let mut ring = Vec::with_capacity(2 * (rows + cols) - 4);
    for &p in uv.iter().take(cols) {
        ring.push(p);
    }
    for r in 1..rows {
        ring.push(uv[r * cols + (cols - 1)]);
    }
    for c in (0..cols - 1).rev() {
        ring.push(uv[(rows - 1) * cols + c]);
    }
    for r in (1..rows - 1).rev() {
        ring.push(uv[r * cols]);
    }

    let n = ring.len();
    for i in 0..n {
        let a1 = ring[i];
        let a2 = ring[(i + 1) % n];
        if (a1[0] - a2[0]).hypot(a1[1] - a2[1]) < 1e-6 {
            return false;
        }
        for j in (i + 2)..n {
            if i == 0 && j + 1 == n {
                continue;
            }
            let b1 = ring[j];
            let b2 = ring[(j + 1) % n];
            if segments_intersect(a1, a2, b1, b2) {
                return false;
            }
        }
    }
    true
}

fn segments_intersect(a1: [f32; 2], a2: [f32; 2], b1: [f32; 2], b2: [f32; 2]) -> bool {
    let min_ax = a1[0].min(a2[0]);
    let max_ax = a1[0].max(a2[0]);
    let min_bx = b1[0].min(b2[0]);
    let max_bx = b1[0].max(b2[0]);
    if max_ax < min_bx || max_bx < min_ax {
        return false;
    }
    let min_ay = a1[1].min(a2[1]);
    let max_ay = a1[1].max(a2[1]);
    let min_by = b1[1].min(b2[1]);
    let max_by = b1[1].max(b2[1]);
    if max_ay < min_by || max_by < min_ay {
        return false;
    }
    let o1 = orient2d(a1, a2, b1);
    let o2 = orient2d(a1, a2, b2);
    let o3 = orient2d(b1, b2, a1);
    let o4 = orient2d(b1, b2, a2);
    (o1 * o2 <= 0.0) && (o3 * o4 <= 0.0)
}

/// Evaluates minimum `det J_G / det J_H` across all `(rows-1)*(cols-1)*2` mesh triangles against reference `H`.
pub fn compute_min_mesh_det_j_against_h(
    rows: usize,
    cols: usize,
    uv: &[[f32; 2]],
    h: &ProjectiveHomography,
) -> f32 {
    if rows < 2 || cols < 2 || uv.len() != rows * cols {
        return -1.0;
    }
    let h_grid = sample_homography_grid(rows, cols, h);
    let mut min_det = f32::INFINITY;
    for r in 0..(rows - 1) {
        for c in 0..(cols - 1) {
            let i00 = r * cols + c;
            let i10 = i00 + 1;
            let i01 = (r + 1) * cols + c;
            let i11 = i01 + 1;

            let ref1 = orient2d(h_grid[i00], h_grid[i10], h_grid[i11]);
            let ref2 = orient2d(h_grid[i00], h_grid[i11], h_grid[i01]);
            if !ref1.is_finite() || !ref2.is_finite() || ref1 <= 1e-6 || ref2 <= 1e-6 {
                return -1.0;
            }
            let d1 = orient2d(uv[i00], uv[i10], uv[i11]) / ref1;
            let d2 = orient2d(uv[i00], uv[i11], uv[i01]) / ref2;
            if !d1.is_finite() || !d2.is_finite() {
                return f32::NAN;
            }
            min_det = min_det.min(d1).min(d2);
        }
    }
    min_det
}

/// Evaluates minimum normalized Jacobian determinant `det J_G / det J_H` across all mesh triangles.
pub fn compute_min_mesh_det_j(rows: usize, cols: usize, uv: &[[f32; 2]]) -> f32 {
    if rows < 2 || cols < 2 || uv.len() != rows * cols {
        return -1.0;
    }
    let tl = uv[0];
    let tr = uv[cols - 1];
    let bl = uv[(rows - 1) * cols];
    let br = uv[rows * cols - 1];
    if orient2d(tl, tr, br) <= 0.0 || orient2d(tl, br, bl) <= 0.0 {
        return -1.0;
    }
    let Some(h) = fit_dlt_homography_from_grid(uv, rows, cols)
        .or_else(|| solve_4corner_homography(tl, tr, br, bl))
    else {
        return -1.0;
    };
    compute_min_mesh_det_j_against_h(rows, cols, uv, &h)
}

fn build_edge_stiffness_weights(mesh: &ArapInputMesh, cfg: ArapConfig) -> (Vec<f64>, Vec<f64>) {
    let horiz_edge_count = mesh.rows * (mesh.cols - 1);
    let mut horiz_edge_weights = vec![0.0f64; horiz_edge_count];
    for r in 0..mesh.rows {
        for c in 0..(mesh.cols - 1) {
            let e = r * (mesh.cols - 1) + c;
            let crease = mesh
                .vert_crease_prob
                .get(e)
                .copied()
                .unwrap_or(0.0)
                .clamp(0.0, 1.0) as f64;
            horiz_edge_weights[e] = cfg.lambda_smooth * (1.0 - 0.98 * crease);
        }
    }
    for &(r, c0, c1) in &mesh.textline_rows {
        if r < mesh.rows && c0 < c1 && c1 < mesh.cols {
            for c in c0..c1 {
                horiz_edge_weights[r * (mesh.cols - 1) + c] += cfg.lambda_line;
            }
        }
    }

    let vert_edge_count = (mesh.rows - 1) * mesh.cols;
    let mut vert_edge_weights = vec![0.0f64; vert_edge_count];
    for r in 0..(mesh.rows - 1) {
        for c in 0..mesh.cols {
            let e = r * mesh.cols + c;
            let crease = mesh
                .horiz_crease_prob
                .get(e)
                .copied()
                .unwrap_or(0.0)
                .clamp(0.0, 1.0) as f64;
            vert_edge_weights[e] = cfg.lambda_smooth * (1.0 - 0.98 * crease);
        }
    }
    (horiz_edge_weights, vert_edge_weights)
}

fn run_sor_residual_sweeps(
    rows: usize,
    cols: usize,
    delta_init: &[[f64; 2]],
    eff_weights: &[f64],
    horiz_edge_weights: &[f64],
    vert_edge_weights: &[f64],
    sweeps: usize,
) -> Vec<[f64; 2]> {
    let mut delta = delta_init.to_vec();
    let sor_omega = 1.35f64;
    for _ in 0..sweeps {
        for r in 0..rows {
            for c in 0..cols {
                let idx = r * cols + c;
                let w_i = eff_weights[idx];
                let mut num_x = w_i * delta_init[idx][0];
                let mut num_y = w_i * delta_init[idx][1];
                let mut den = w_i;

                if c + 1 < cols {
                    let w = horiz_edge_weights[r * (cols - 1) + c];
                    num_x += w * delta[idx + 1][0];
                    num_y += w * delta[idx + 1][1];
                    den += w;
                }
                if c > 0 {
                    let w = horiz_edge_weights[r * (cols - 1) + (c - 1)];
                    num_x += w * delta[idx - 1][0];
                    num_y += w * delta[idx - 1][1];
                    den += w;
                }
                if r + 1 < rows {
                    let w = vert_edge_weights[idx];
                    num_x += w * delta[idx + cols][0];
                    num_y += w * delta[idx + cols][1];
                    den += w;
                }
                if r > 0 {
                    let w = vert_edge_weights[idx - cols];
                    num_x += w * delta[idx - cols][0];
                    num_y += w * delta[idx - cols][1];
                    den += w;
                }

                delta[idx][0] += sor_omega * (num_x / den - delta[idx][0]);
                delta[idx][1] += sor_omega * (num_y / den - delta[idx][1]);
            }
        }
    }
    delta
}

/// Solves `G = H + delta` residual geometry: exact closed-form 8-DoF homography `H` +
/// crease-weighted Gauss-Seidel/SOR Laplacian smoothing on `delta`, enforcing `Meisters-Olech`
/// univalence and unified `det J_G / det J_H >= 0.15`.
pub fn solve_piecewise_arap(
    mesh: &ArapInputMesh,
    cfg: ArapConfig,
) -> Result<ArapSolveResult, ArapError> {
    let n = mesh.rows * mesh.cols;
    if mesh.rows < 2
        || mesh.cols < 2
        || mesh.cam_uv_init.len() != n
        || mesh.world_3d.len() != n
        || mesh.vertex_weights.len() != n
    {
        return Err(ArapError::InvalidMeshLength {
            expected: n,
            actual: mesh.cam_uv_init.len(),
        });
    }

    let homography = build_safe_projective_reference(mesh.rows, mesh.cols, &mesh.cam_uv_init);
    let h_grid = sample_homography_grid(mesh.rows, mesh.cols, &homography);

    let mut all_finite = true;
    let mut delta_init = vec![[0.0f64; 2]; n];
    let mut eff_weights = vec![0.0f64; n];
    let mut max_dev = 0.0f32;
    for i in 0..n {
        let p = mesh.cam_uv_init[i];
        let h_p = h_grid[i];
        if p[0].is_finite() && p[1].is_finite() {
            let dx = p[0] - h_p[0];
            let dy = p[1] - h_p[1];
            max_dev = max_dev.max(dx.hypot(dy));
            delta_init[i] = [dx as f64, dy as f64];
            eff_weights[i] = (mesh.vertex_weights[i].clamp(0.05, 1.0) as f64) * cfg.lambda_data;
        } else {
            all_finite = false;
            delta_init[i] = [0.0, 0.0];
            eff_weights[i] = 0.05 * cfg.lambda_data;
        }
    }

    // Planar fast-path when residual from exact projective H is < 0.25 px.
    if all_finite && max_dev < 0.25 && check_boundary_injectivity(mesh.rows, mesh.cols, &h_grid) {
        let min_j = compute_min_mesh_det_j_against_h(mesh.rows, mesh.cols, &h_grid, &homography);
        if min_j >= cfg.min_det_j {
            return Ok(ArapSolveResult {
                rows: mesh.rows,
                cols: mesh.cols,
                cam_uv: h_grid,
                homography,
                used_planar_fast_path: true,
                min_det_j: min_j,
                boundary_simple: true,
            });
        }
    }

    let (horiz_edge_weights, vert_edge_weights) = build_edge_stiffness_weights(mesh, cfg);
    let delta = run_sor_residual_sweeps(
        mesh.rows,
        mesh.cols,
        &delta_init,
        &eff_weights,
        &horiz_edge_weights,
        &vert_edge_weights,
        cfg.max_iterations.max(12),
    );

    let eval_with_scale = |scale: f32| -> Vec<[f32; 2]> {
        h_grid
            .iter()
            .zip(delta.iter())
            .map(|(h, d)| [h[0] + scale * d[0] as f32, h[1] + scale * d[1] as f32])
            .collect()
    };

    // Fast acceptance of full residual (scale = 1.0), else binary-search maximal admissible scale.
    let full_cand = eval_with_scale(1.0);
    let full_det = compute_min_mesh_det_j_against_h(mesh.rows, mesh.cols, &full_cand, &homography);
    if full_det >= cfg.min_det_j && check_boundary_injectivity(mesh.rows, mesh.cols, &full_cand) {
        return Ok(ArapSolveResult {
            rows: mesh.rows,
            cols: mesh.cols,
            cam_uv: full_cand,
            homography,
            used_planar_fast_path: false,
            min_det_j: full_det,
            boundary_simple: true,
        });
    }

    let mut lo = 0.0f32;
    let mut hi = 1.0f32;
    for _ in 0..10 {
        let mid = 0.5 * (lo + hi);
        let cand = eval_with_scale(mid);
        let det = compute_min_mesh_det_j_against_h(mesh.rows, mesh.cols, &cand, &homography);
        if det >= cfg.min_det_j && check_boundary_injectivity(mesh.rows, mesh.cols, &cand) {
            lo = mid;
        } else {
            hi = mid;
        }
    }

    if lo > 0.0 {
        let cand = eval_with_scale(lo);
        let det = compute_min_mesh_det_j_against_h(mesh.rows, mesh.cols, &cand, &homography);
        if det >= cfg.min_det_j && check_boundary_injectivity(mesh.rows, mesh.cols, &cand) {
            return Ok(ArapSolveResult {
                rows: mesh.rows,
                cols: mesh.cols,
                cam_uv: cand,
                homography,
                used_planar_fast_path: false,
                min_det_j: det,
                boundary_simple: true,
            });
        }
    }

    // Exact projective H fallback guarantees Meisters-Olech univalence when extreme tangles occur.
    let min_j = compute_min_mesh_det_j_against_h(mesh.rows, mesh.cols, &h_grid, &homography);
    let boundary_simple = check_boundary_injectivity(mesh.rows, mesh.cols, &h_grid);
    Ok(ArapSolveResult {
        rows: mesh.rows,
        cols: mesh.cols,
        cam_uv: h_grid,
        homography,
        used_planar_fast_path: false,
        min_det_j: min_j,
        boundary_simple,
    })
}
