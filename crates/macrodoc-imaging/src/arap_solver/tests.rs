// SPDX-License-Identifier: MPL-2.0

use super::{
    ArapConfig, ArapInputMesh, MIN_DET_J, estimate_page_aspect_and_dims,
    fit_dlt_homography_from_grid, sample_homography_grid, solve_piecewise_arap,
};
use proptest::prelude::{ProptestConfig, prop_assert, proptest};

fn make_curved_mesh(rows: usize, cols: usize) -> ArapInputMesh {
    let n = rows * cols;
    let mut world_3d = Vec::with_capacity(n);
    let mut cam_uv_init = Vec::with_capacity(n);
    for r in 0..rows {
        for c in 0..cols {
            let u = c as f32 / (cols - 1) as f32;
            let v = r as f32 / (rows - 1) as f32;
            world_3d.push([u * 210.0, v * 297.0, (u * std::f32::consts::PI).sin() * 8.0]);
            cam_uv_init.push([
                100.0 + u * 800.0,
                100.0 + v * 1100.0 + (u * std::f32::consts::PI).sin() * 14.0,
            ]);
        }
    }
    ArapInputMesh {
        rows,
        cols,
        world_3d,
        cam_uv_init,
        horiz_crease_prob: vec![0.0; (rows - 1) * cols],
        vert_crease_prob: vec![0.0; rows * (cols - 1)],
        vertex_weights: vec![1.0; n],
        textline_rows: Vec::new(),
    }
}

#[test]
fn non_finite_inputs_do_not_poison_solve() {
    let mut mesh = make_curved_mesh(5, 5);
    mesh.cam_uv_init[12] = [f32::NAN, f32::INFINITY];
    let solved = solve_piecewise_arap(&mesh, ArapConfig::default()).expect("solve partial NaN");
    assert!(!solved.used_planar_fast_path);
    assert!(
        solved
            .cam_uv
            .iter()
            .all(|p| p[0].is_finite() && p[1].is_finite())
    );
    assert!(solved.min_det_j >= MIN_DET_J);
    assert!(solved.boundary_simple);

    let mut all_nan = make_curved_mesh(4, 4);
    all_nan.cam_uv_init.fill([f32::NAN, f32::NAN]);
    let solved_nan = solve_piecewise_arap(&all_nan, ArapConfig::default()).expect("solve all NaN");
    assert!(
        solved_nan
            .cam_uv
            .iter()
            .all(|p| p[0].is_finite() && p[1].is_finite())
    );
    assert!(solved_nan.min_det_j >= MIN_DET_J);
    assert!(solved_nan.boundary_simple);
}

#[test]
fn textline_rows_preserve_horizontal_span_without_collapse() {
    let mut mesh = make_curved_mesh(5, 7);
    mesh.textline_rows = vec![(2, 1, 5)];
    let solved = solve_piecewise_arap(&mesh, ArapConfig::default()).expect("solve textline");
    let left_x = solved.cam_uv[2 * 7 + 1][0];
    let right_x = solved.cam_uv[2 * 7 + 5][0];
    assert!(
        (right_x - left_x) > 450.0,
        "textline span collapsed unexpectedly: {}",
        right_x - left_x
    );
}

#[test]
fn dlt_residual_adapter_decomposes_curved_uvdoc_grid_cleanly() {
    let mesh = make_curved_mesh(17, 13);
    let h_dlt = fit_dlt_homography_from_grid(&mesh.cam_uv_init, 17, 13).expect("dlt H");
    let solved = solve_piecewise_arap(&mesh, ArapConfig::default()).expect("solve curved");
    assert!(!solved.used_planar_fast_path);
    assert!(solved.min_det_j >= MIN_DET_J);
    assert!(solved.boundary_simple);
    let h_sampled = sample_homography_grid(17, 13, &h_dlt);
    let max_res = solved
        .cam_uv
        .iter()
        .zip(h_sampled.iter())
        .map(|(a, b)| (a[0] - b[0]).hypot(a[1] - b[1]))
        .fold(0.0f32, f32::max);
    assert!(
        max_res > 3.0,
        "expected curved residual preserved, got {max_res}"
    );
}

proptest! {
    #![proptest_config(ProptestConfig { cases: 256, ..ProptestConfig::default() })]

    #[test]
    fn prop_random_homography_0_30deg_tilt_reproduced_within_0_05px_and_1_5pct_aspect(
        pitch_deg in -30.0f64..30.0f64,
        yaw_deg in -30.0f64..30.0f64,
        roll_deg in -12.0f64..12.0f64,
        kind in 0u8..4u8,
        f_px in 1800.0f64..3200.0f64,
    ) {
        let (phys_w, phys_h, expect_snap) = match kind {
            0 => (0.210, 0.297, true),     // ISO A4
            1 => (0.2159, 0.2794, true),   // ANSI US Letter
            2 => (0.080, 0.240, false),    // Narrow thermal receipt (1:3)
            _ => (0.148, 0.105, true),     // ISO A6 landscape
        };
        let src_w = 3000u32;
        let src_h = 4000u32;
        let cx = (src_w - 1) as f64 * 0.5;
        let cy = (src_h - 1) as f64 * 0.5;
        let dist = 0.52f64;

        let rx = pitch_deg.to_radians();
        let ry = yaw_deg.to_radians();
        let rz = roll_deg.to_radians();
        let (sx, cxr) = rx.sin_cos();
        let (sy, cyr) = ry.sin_cos();
        let (sz, czr) = rz.sin_cos();
        let rot = |p: [f64; 3]| -> [f64; 3] {
            // Rz * Ry * Rx
            let p1 = [p[0], cxr * p[1] - sx * p[2], sx * p[1] + cxr * p[2]];
            let p2 = [cyr * p1[0] + sy * p1[2], p1[1], -sy * p1[0] + cyr * p1[2]];
            [czr * p2[0] - sz * p2[1], sz * p2[0] + czr * p2[1], p2[2] + dist]
        };
        let proj = |u: f64, v: f64| -> [f32; 2] {
            let pt = rot([(u - 0.5) * phys_w, (v - 0.5) * phys_h, 0.0]);
            [(f_px * pt[0] / pt[2] + cx) as f32, (f_px * pt[1] / pt[2] + cy) as f32]
        };

        let rows = 17usize;
        let cols = 13usize;
        let mut cam_uv_init = Vec::with_capacity(rows * cols);
        let mut world_3d = Vec::with_capacity(rows * cols);
        for r in 0..rows {
            let v = (r as f64) / ((rows - 1) as f64);
            for c in 0..cols {
                let u = (c as f64) / ((cols - 1) as f64);
                cam_uv_init.push(proj(u, v));
                world_3d.push([(u * phys_w) as f32, (v * phys_h) as f32, 0.0]);
            }
        }
        let mesh = ArapInputMesh {
            rows,
            cols,
            world_3d,
            cam_uv_init: cam_uv_init.clone(),
            vertex_weights: vec![1.0; rows * cols],
            horiz_crease_prob: vec![0.0; (rows - 1) * cols],
            vert_crease_prob: vec![0.0; rows * (cols - 1)],
            textline_rows: vec![],
        };
        let solved = solve_piecewise_arap(&mesh, ArapConfig::default()).unwrap();
        prop_assert!(solved.used_planar_fast_path);
        prop_assert!(solved.min_det_j >= 0.99, "projective H det_j={}", solved.min_det_j);
        let max_err = solved.cam_uv.iter().zip(cam_uv_init.iter())
            .map(|(a, b)| (a[0] - b[0]).hypot(a[1] - b[1]))
            .fold(0.0f32, f32::max);
        prop_assert!(max_err <= 0.05, "homography err {} px > 0.05", max_err);

        let corners = [
            cam_uv_init[0],
            cam_uv_init[cols - 1],
            cam_uv_init[(rows - 1) * cols],
            cam_uv_init[rows * cols - 1],
        ];
        let (est_aspect, _dims) = estimate_page_aspect_and_dims(
            corners,
            src_w,
            src_h,
            f_px as f32,
            None,
        );
        let true_aspect = (phys_w / phys_h) as f32;
        let rel_err = (est_aspect - true_aspect).abs() / true_aspect;
        prop_assert!(
            rel_err <= 0.015,
            "aspect err {} > 1.5% (kind={}, est={}, true={}, snap={})",
            rel_err, kind, est_aspect, true_aspect, expect_snap
        );
    }
}

#[test]
fn page_turned_in_the_frame_keeps_its_resolution() {
    let (w, h) = (2560u32, 1920u32);
    let (x1, y1) = (w as f32 - 1.0, h as f32 - 1.0);
    let [tl, tr, bl, br] = [[0.0, 0.0], [x1, 0.0], [0.0, y1], [x1, y1]];
    let (_, [flat_w, flat_h]) = estimate_page_aspect_and_dims([tl, tr, bl, br], w, h, 0.0, None);
    let (_, turned) = estimate_page_aspect_and_dims([bl, tl, br, tr], w, h, 0.0, None);
    assert!(flat_w > 2500 && flat_h > 1900);
    assert!(
        turned[0].abs_diff(flat_h) <= 2 && turned[1].abs_diff(flat_w) <= 2,
        "{turned:?}"
    );
}
