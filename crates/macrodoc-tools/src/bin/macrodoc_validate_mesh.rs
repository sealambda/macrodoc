// SPDX-License-Identifier: MPL-2.0

//! Clean-room `UVDoc-Crease-65x45` + Rust projective `H + delta` mesh validator CLI.

#![forbid(unsafe_code)]

use std::fs;
use std::path::Path;
use std::process::ExitCode;

use macrodoc_imaging::arap_solver::{
    ArapConfig, ArapInputMesh, MESH_COLS, MESH_ROWS, MIN_DET_J, check_boundary_injectivity,
    compute_min_mesh_det_j, solve_piecewise_arap,
};
use macrodoc_ml::{
    DOCSEG_INPUT_SHAPE, DOCSEG_OUT_HW, UVDOC_GRID_HW, UVDOC_INPUT_SHAPE, build_docseg_ycrcb_hp,
};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

fn print_usage() {
    eprintln!(
        "Usage: macrodoc-validate-mesh --input <mesh.json> [--out <report.json>] [--min-det-j <0.15>]\n\
         \tmacrodoc-validate-mesh --emit-parity-contract [--out <contract.json>]\n\
         \n\
         Options:\n\
         \t--input <path>           Input 65x45 mesh JSON (w_3d, g0_uv, c_crease)\n\
         \t--emit-parity-contract   Emit compiled Rust ML shape/YCbCr+HP contract JSON\n\
         \t--out <path>             Optional JSON output path\n\
         \t--min-det-j <float>      Minimum Meisters-Olech det(J) gate (default: 0.15)\n\
         \t--help, -h               Show this usage message"
    );
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct YcrcbProbeSample {
    x: usize,
    y: usize,
    rgb: [u8; 3],
    ycrcb_hp: [u8; 4],
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct RustMlParityContract {
    docseg_input_shape: [usize; 4],
    docseg_out_hw: [usize; 2],
    uvdoc_input_shape: [usize; 4],
    uvdoc_grid_hw: [usize; 2],
    min_det_j: f32,
    ycrcb_probe_hw: [usize; 2],
    ycrcb_probe_sha256: String,
    ycrcb_probe_samples: Vec<YcrcbProbeSample>,
}

fn build_parity_contract() -> RustMlParityContract {
    let h = DOCSEG_INPUT_SHAPE[1];
    let w = DOCSEG_INPUT_SHAPE[2];
    let mut rgb8 = vec![0u8; w * h * 3];
    for y in 0..h {
        for x in 0..w {
            let idx = (y * w + x) * 3;
            rgb8[idx] = ((x * 73 + y * 137 + 19) & 0xff) as u8;
            rgb8[idx + 1] = ((x * 41 + y * 97 + 101) & 0xff) as u8;
            rgb8[idx + 2] = ((x * 19 + y * 53 + 211) & 0xff) as u8;
        }
    }
    let packed = build_docseg_ycrcb_hp(&rgb8, w as u32, h as u32);
    let digest = Sha256::digest(&packed);
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut sha_hex = String::with_capacity(64);
    for b in digest {
        sha_hex.push(HEX[(b >> 4) as usize] as char);
        sha_hex.push(HEX[(b & 0x0f) as usize] as char);
    }
    let coords = [(0usize, 0usize), (159, 119), (37, 201), (w - 1, h - 1)];
    let mut samples = Vec::with_capacity(coords.len());
    for (x, y) in coords {
        let rgb_i = (y * w + x) * 3;
        let out_i = (y * w + x) * 4;
        samples.push(YcrcbProbeSample {
            x,
            y,
            rgb: [rgb8[rgb_i], rgb8[rgb_i + 1], rgb8[rgb_i + 2]],
            ycrcb_hp: [
                packed[out_i],
                packed[out_i + 1],
                packed[out_i + 2],
                packed[out_i + 3],
            ],
        });
    }
    RustMlParityContract {
        docseg_input_shape: DOCSEG_INPUT_SHAPE,
        docseg_out_hw: [DOCSEG_OUT_HW.0, DOCSEG_OUT_HW.1],
        uvdoc_input_shape: UVDOC_INPUT_SHAPE,
        uvdoc_grid_hw: [UVDOC_GRID_HW.0, UVDOC_GRID_HW.1],
        min_det_j: MIN_DET_J,
        ycrcb_probe_hw: [h, w],
        ycrcb_probe_sha256: sha_hex,
        ycrcb_probe_samples: samples,
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(untagged)]
enum TensorJson {
    Flat(Vec<f32>),
    Pairs(Vec<[f32; 2]>),
    Triples(Vec<[f32; 3]>),
    Nested3D(Vec<Vec<Vec<f32>>>),
    Nested4D(Vec<Vec<Vec<Vec<f32>>>>),
}

impl TensorJson {
    fn into_channels(self, expected_ch: usize) -> Result<Vec<f32>, String> {
        let rows = MESH_ROWS;
        let cols = MESH_COLS;
        let plane = rows * cols;
        match self {
            TensorJson::Flat(v) => {
                if v.len() != expected_ch * plane {
                    return Err(format!(
                        "expected {} floats for [{expected_ch}, {rows}, {cols}], got {}",
                        expected_ch * plane,
                        v.len()
                    ));
                }
                Ok(v)
            }
            TensorJson::Pairs(pairs) => {
                if expected_ch != 2 || pairs.len() != plane {
                    return Err(format!(
                        "expected [{plane}, 2] pairs for 2-channel tensor, got [{}, 2]",
                        pairs.len()
                    ));
                }
                let mut out = vec![0.0f32; 2 * plane];
                for (i, [a, b]) in pairs.into_iter().enumerate() {
                    out[i] = a;
                    out[plane + i] = b;
                }
                Ok(out)
            }
            TensorJson::Triples(triples) => {
                if expected_ch != 3 || triples.len() != plane {
                    return Err(format!(
                        "expected [{plane}, 3] triples for 3-channel tensor, got [{}, 3]",
                        triples.len()
                    ));
                }
                let mut out = vec![0.0f32; 3 * plane];
                for (i, [a, b, c]) in triples.into_iter().enumerate() {
                    out[i] = a;
                    out[plane + i] = b;
                    out[2 * plane + i] = c;
                }
                Ok(out)
            }
            TensorJson::Nested3D(ch_grid) => flatten_3d(ch_grid, expected_ch, rows, cols),
            TensorJson::Nested4D(batch) => match <[_; 1]>::try_from(batch) {
                Ok([first]) => flatten_3d(first, expected_ch, rows, cols),
                Err(v) => Err(format!("expected batch size 1, got {}", v.len())),
            },
        }
    }
}

fn flatten_3d(
    ch_grid: Vec<Vec<Vec<f32>>>,
    expected_ch: usize,
    rows: usize,
    cols: usize,
) -> Result<Vec<f32>, String> {
    if ch_grid.len() != expected_ch {
        return Err(format!(
            "expected {expected_ch} channels, got {}",
            ch_grid.len()
        ));
    }
    let mut out = Vec::with_capacity(expected_ch * rows * cols);
    for ch in ch_grid {
        if ch.len() != rows {
            return Err(format!("expected {rows} rows, got {}", ch.len()));
        }
        for row in ch {
            if row.len() != cols {
                return Err(format!("expected {cols} cols, got {}", row.len()));
            }
            out.extend_from_slice(&row);
        }
    }
    Ok(out)
}

#[derive(Debug, Clone, Deserialize)]
struct MeshPredictionInput {
    #[serde(default)]
    id: Option<String>,
    #[serde(default)]
    width_px: Option<f32>,
    #[serde(default)]
    height_px: Option<f32>,
    w_3d: TensorJson,
    g0_uv: TensorJson,
    c_crease: TensorJson,
    #[serde(default)]
    gt_uv: Option<TensorJson>,
    #[serde(default)]
    gt_crease: Option<TensorJson>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(untagged)]
enum MeshFileInput {
    Single(Box<MeshPredictionInput>),
    List(Vec<MeshPredictionInput>),
    WrappedSamples {
        samples: Vec<MeshPredictionInput>,
    },
    WrappedPredictions {
        predictions: Vec<MeshPredictionInput>,
    },
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct MeshSampleReport {
    id: String,
    passed: bool,
    min_det_j: f32,
    boundary_simple: bool,
    used_planar_fast_path: bool,
    raw_epe_px: Option<f32>,
    epe_px: Option<f32>,
    crease_f1: Option<f32>,
    error: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct MeshValidationReport {
    passed: bool,
    min_det_j_threshold: f32,
    sample_count: usize,
    passed_count: usize,
    failed_count: usize,
    min_det_j: f32,
    all_boundaries_simple: bool,
    mean_epe_px: Option<f32>,
    mean_crease_f1: Option<f32>,
    samples: Vec<MeshSampleReport>,
}

fn decode_uv_coords(
    ch_buf: &[f32],
    width_px: f32,
    height_px: f32,
) -> Result<Vec<[f32; 2]>, String> {
    let plane = MESH_ROWS * MESH_COLS;
    if ch_buf.len() != 2 * plane {
        return Err(format!("invalid UV buffer len {}", ch_buf.len()));
    }
    if !ch_buf.iter().all(|v| v.is_finite()) {
        return Err("UV coordinates contain non-finite floats".to_owned());
    }
    let max_abs = ch_buf.iter().fold(0.0f32, |m, &v| m.max(v.abs()));
    let min_val = ch_buf.iter().copied().fold(f32::INFINITY, f32::min);
    let mut out = Vec::with_capacity(plane);
    for idx in 0..plane {
        let raw_u = ch_buf[idx];
        let raw_v = ch_buf[plane + idx];
        let (u_px, v_px) = if min_val < -0.01 && max_abs <= 1.25 {
            // `[-1, 1]` Tanh UVDoc coordinates -> `[0, width_px]`
            (
                (raw_u + 1.0) * 0.5 * width_px,
                (raw_v + 1.0) * 0.5 * height_px,
            )
        } else if min_val >= -0.01 && max_abs <= 1.25 {
            // `[0, 1]` normalized UV coordinates -> `[0, width_px]`
            (raw_u * width_px, raw_v * height_px)
        } else {
            (raw_u, raw_v)
        };
        out.push([u_px, v_px]);
    }
    Ok(out)
}

fn compute_crease_f1(pred: &[f32], gt: &[f32]) -> f32 {
    let mut tp = 0usize;
    let mut fp = 0usize;
    let mut fn_ = 0usize;
    for (&p, &g) in pred.iter().zip(gt.iter()) {
        let p_pos = p >= 0.5;
        let g_pos = g >= 0.5;
        match (p_pos, g_pos) {
            (true, true) => tp += 1,
            (true, false) => fp += 1,
            (false, true) => fn_ += 1,
            (false, false) => {}
        }
    }
    if tp == 0 && fp == 0 && fn_ == 0 {
        1.0
    } else if tp == 0 {
        0.0
    } else {
        (2.0 * tp as f32) / (2.0 * tp as f32 + fp as f32 + fn_ as f32)
    }
}

struct PreparedMeshSample {
    id: String,
    cam_uv_init: Vec<[f32; 2]>,
    c_flat: Vec<f32>,
    gt_uv: Option<Vec<[f32; 2]>>,
    gt_crease: Option<Vec<f32>>,
    mesh: ArapInputMesh,
}

fn prepare_mesh_sample(
    idx: usize,
    item: MeshPredictionInput,
) -> Result<PreparedMeshSample, String> {
    let plane = MESH_ROWS * MESH_COLS;
    let id = item.id.unwrap_or_else(|| format!("sample_{idx}"));
    let width_px = item.width_px.unwrap_or(1000.0).max(16.0);
    let height_px = item.height_px.unwrap_or(1000.0).max(16.0);

    let w_flat = item.w_3d.into_channels(3)?;
    let g0_flat = item.g0_uv.into_channels(2)?;
    let c_flat = item.c_crease.into_channels(2)?;

    if !w_flat.iter().all(|v| v.is_finite()) || !c_flat.iter().all(|v| v.is_finite()) {
        return Err(format!(
            "sample '{id}' contains non-finite w_3d or c_crease"
        ));
    }

    let mut world_3d = Vec::with_capacity(plane);
    for i in 0..plane {
        world_3d.push([w_flat[i], w_flat[plane + i], w_flat[2 * plane + i]]);
    }
    let cam_uv_init = decode_uv_coords(&g0_flat, width_px, height_px)?;

    let mut horiz_crease_prob = Vec::with_capacity((MESH_ROWS - 1) * MESH_COLS);
    for r in 0..(MESH_ROWS - 1) {
        for c in 0..MESH_COLS {
            horiz_crease_prob.push(c_flat[r * MESH_COLS + c].clamp(0.0, 1.0));
        }
    }
    let mut vert_crease_prob = Vec::with_capacity(MESH_ROWS * (MESH_COLS - 1));
    for r in 0..MESH_ROWS {
        for c in 0..(MESH_COLS - 1) {
            vert_crease_prob.push(c_flat[plane + r * MESH_COLS + c].clamp(0.0, 1.0));
        }
    }

    let gt_uv = match item.gt_uv {
        Some(raw_gt) => Some(decode_uv_coords(
            &raw_gt.into_channels(2)?,
            width_px,
            height_px,
        )?),
        None => None,
    };
    let gt_crease = match item.gt_crease {
        Some(raw_c) => Some(raw_c.into_channels(2)?),
        None => None,
    };

    let mesh = ArapInputMesh {
        rows: MESH_ROWS,
        cols: MESH_COLS,
        world_3d,
        cam_uv_init: cam_uv_init.clone(),
        vertex_weights: vec![1.0; plane],
        horiz_crease_prob,
        vert_crease_prob,
        textline_rows: vec![],
    };

    Ok(PreparedMeshSample {
        id,
        cam_uv_init,
        c_flat,
        gt_uv,
        gt_crease,
        mesh,
    })
}

fn evaluate_mesh_sample(
    sample: PreparedMeshSample,
    min_det_j_threshold: f32,
) -> (MeshSampleReport, Option<f64>) {
    let plane = MESH_ROWS * MESH_COLS;
    let cfg = ArapConfig {
        min_det_j: min_det_j_threshold,
        ..ArapConfig::default()
    };

    match solve_piecewise_arap(&sample.mesh, cfg) {
        Ok(solved) => {
            let raw_min_det_j = compute_min_mesh_det_j(MESH_ROWS, MESH_COLS, &sample.cam_uv_init);
            let raw_boundary_simple =
                check_boundary_injectivity(MESH_ROWS, MESH_COLS, &sample.cam_uv_init);
            let actual_min_det_j = compute_min_mesh_det_j(MESH_ROWS, MESH_COLS, &solved.cam_uv);
            let actual_boundary_simple = solved.boundary_simple
                && check_boundary_injectivity(MESH_ROWS, MESH_COLS, &solved.cam_uv);

            let sample_passed = actual_boundary_simple
                && raw_boundary_simple
                && raw_min_det_j >= 0.0
                && actual_min_det_j >= min_det_j_threshold
                && solved
                    .cam_uv
                    .iter()
                    .all(|p| p[0].is_finite() && p[1].is_finite());

            let (raw_epe_px, solved_epe_f64) = if let Some(ref gt) = sample.gt_uv {
                let raw_mean = sample
                    .cam_uv_init
                    .iter()
                    .zip(gt.iter())
                    .map(|(a, b)| (a[0] - b[0]).hypot(a[1] - b[1]) as f64)
                    .sum::<f64>()
                    / plane as f64;
                let solved_mean = solved
                    .cam_uv
                    .iter()
                    .zip(gt.iter())
                    .map(|(a, b)| (a[0] - b[0]).hypot(a[1] - b[1]) as f64)
                    .sum::<f64>()
                    / plane as f64;
                (Some(raw_mean as f32), Some(solved_mean))
            } else {
                (None, None)
            };

            let crease_f1 = sample
                .gt_crease
                .as_ref()
                .map(|gt| compute_crease_f1(&sample.c_flat, gt));

            let report = MeshSampleReport {
                id: sample.id,
                passed: sample_passed,
                min_det_j: actual_min_det_j,
                boundary_simple: actual_boundary_simple,
                used_planar_fast_path: solved.used_planar_fast_path,
                raw_epe_px,
                epe_px: solved_epe_f64.map(|v| v as f32),
                crease_f1,
                error: None,
            };
            (report, solved_epe_f64)
        }
        Err(err) => {
            let report = MeshSampleReport {
                id: sample.id,
                passed: false,
                min_det_j: -1.0,
                boundary_simple: false,
                used_planar_fast_path: false,
                raw_epe_px: None,
                epe_px: None,
                crease_f1: None,
                error: Some(err.to_string()),
            };
            (report, None)
        }
    }
}

fn validate_mesh_json_bytes(
    json_bytes: &[u8],
    min_det_j_threshold: f32,
) -> Result<MeshValidationReport, String> {
    let parsed: MeshFileInput =
        serde_json::from_slice(json_bytes).map_err(|e| format!("invalid mesh JSON: {e}"))?;
    let inputs = match parsed {
        MeshFileInput::Single(s) => vec![*s],
        MeshFileInput::List(v) => v,
        MeshFileInput::WrappedSamples { samples } => samples,
        MeshFileInput::WrappedPredictions { predictions } => predictions,
    };
    if inputs.is_empty() {
        return Err("mesh JSON contains 0 predictions".to_owned());
    }

    let mut reports = Vec::with_capacity(inputs.len());
    let mut epe_sum = 0.0f64;
    let mut epe_cnt = 0usize;
    let mut f1_sum = 0.0f64;
    let mut f1_cnt = 0usize;
    let mut global_min_det_j = f32::INFINITY;
    let mut all_simple = true;
    let mut passed_count = 0usize;

    for (idx, item) in inputs.into_iter().enumerate() {
        let prepared = prepare_mesh_sample(idx, item)?;
        let (report, solved_epe_f64) = evaluate_mesh_sample(prepared, min_det_j_threshold);
        if let Some(epe) = solved_epe_f64 {
            epe_sum += epe;
            epe_cnt += 1;
        }
        if let Some(f1) = report.crease_f1 {
            f1_sum += f1 as f64;
            f1_cnt += 1;
        }
        global_min_det_j = global_min_det_j.min(report.min_det_j);
        all_simple &= report.boundary_simple;
        if report.passed {
            passed_count += 1;
        }
        reports.push(report);
    }

    let sample_count = reports.len();
    let failed_count = sample_count - passed_count;
    Ok(MeshValidationReport {
        passed: failed_count == 0,
        min_det_j_threshold,
        sample_count,
        passed_count,
        failed_count,
        min_det_j: if global_min_det_j.is_finite() {
            global_min_det_j
        } else {
            0.0
        },
        all_boundaries_simple: all_simple,
        mean_epe_px: (epe_cnt > 0).then(|| (epe_sum / epe_cnt as f64) as f32),
        mean_crease_f1: (f1_cnt > 0).then(|| (f1_sum / f1_cnt as f64) as f32),
        samples: reports,
    })
}

fn run_cli(input_path: &Path, out_path: Option<&Path>, min_det_j: f32) -> Result<bool, String> {
    let bytes = fs::read(input_path).map_err(|e| format!("read {}: {e}", input_path.display()))?;
    let report = validate_mesh_json_bytes(&bytes, min_det_j)?;
    let json =
        serde_json::to_string_pretty(&report).map_err(|e| format!("serialize report: {e}"))?;
    if let Some(out) = out_path {
        if let Some(parent) = out.parent()
            && !parent.as_os_str().is_empty()
        {
            fs::create_dir_all(parent).map_err(|e| format!("mkdir {}: {e}", parent.display()))?;
        }
        fs::write(out, &json).map_err(|e| format!("write {}: {e}", out.display()))?;
    } else {
        println!("{json}");
    }
    Ok(report.passed)
}

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.iter().any(|a| a == "--help" || a == "-h") {
        print_usage();
        return ExitCode::SUCCESS;
    }
    if args.is_empty() {
        print_usage();
        return ExitCode::from(2);
    }

    let mut input_path: Option<String> = None;
    let mut out_path: Option<String> = None;
    let mut emit_parity_contract = false;
    let mut min_det_j = MIN_DET_J;
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--emit-parity-contract" => {
                emit_parity_contract = true;
                i += 1;
            }
            "--input" | "--out" | "--min-det-j" => {
                let flag = &args[i];
                let Some(val) = args.get(i + 1) else {
                    eprintln!("ERROR: missing value for {flag}");
                    print_usage();
                    return ExitCode::from(2);
                };
                match flag.as_str() {
                    "--input" => input_path = Some(val.clone()),
                    "--out" => out_path = Some(val.clone()),
                    "--min-det-j" => match val.parse::<f32>() {
                        Ok(v) if v.is_finite() && v > 0.0 => min_det_j = v,
                        _ => {
                            eprintln!("ERROR: invalid --min-det-j value '{val}'");
                            return ExitCode::from(2);
                        }
                    },
                    _ => {}
                }
                i += 2;
            }
            other => {
                eprintln!("ERROR: unknown argument '{other}'");
                print_usage();
                return ExitCode::from(2);
            }
        }
    }

    if emit_parity_contract {
        let contract = build_parity_contract();
        let Ok(json) = serde_json::to_string_pretty(&contract) else {
            eprintln!("ERROR: failed to serialize parity contract");
            return ExitCode::from(1);
        };
        if let Some(out) = out_path.as_deref().map(Path::new) {
            if let Some(parent) = out.parent()
                && !parent.as_os_str().is_empty()
                && let Err(e) = fs::create_dir_all(parent)
            {
                eprintln!("ERROR: mkdir {}: {e}", parent.display());
                return ExitCode::from(1);
            }
            if let Err(e) = fs::write(out, &json) {
                eprintln!("ERROR: write {}: {e}", out.display());
                return ExitCode::from(1);
            }
        } else {
            println!("{json}");
        }
        return ExitCode::SUCCESS;
    }

    let Some(input) = input_path else {
        eprintln!("ERROR: --input is required");
        print_usage();
        return ExitCode::from(2);
    };

    match run_cli(
        Path::new(&input),
        out_path.as_deref().map(Path::new),
        min_det_j,
    ) {
        Ok(true) => ExitCode::SUCCESS,
        Ok(false) => ExitCode::from(1),
        Err(e) => {
            eprintln!("ERROR: {e}");
            ExitCode::from(1)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn synthetic_65x45_json(invert_corner: bool, with_gt: bool) -> serde_json::Value {
        let plane = MESH_ROWS * MESH_COLS;
        let mut w_3d = vec![0.0f32; 3 * plane];
        let mut g0_uv = vec![0.0f32; 2 * plane];
        let mut gt_uv = vec![0.0f32; 2 * plane];
        let mut c_crease = vec![0.0f32; 2 * plane];
        let mut gt_crease = vec![0.0f32; 2 * plane];

        for r in 0..MESH_ROWS {
            let v = r as f32 / (MESH_ROWS - 1) as f32;
            for c in 0..MESH_COLS {
                let u = c as f32 / (MESH_COLS - 1) as f32;
                let idx = r * MESH_COLS + c;
                w_3d[idx] = u;
                w_3d[plane + idx] = v;
                let wave = 0.015 * (u * std::f32::consts::PI).sin();
                g0_uv[idx] = (u + wave) * 1.8 - 0.9;
                g0_uv[plane + idx] = v * 1.8 - 0.9;
                gt_uv[idx] = u * 1.8 - 0.9;
                gt_uv[plane + idx] = v * 1.8 - 0.9;
                if c == 22 {
                    c_crease[plane + idx] = 0.9;
                    gt_crease[plane + idx] = 1.0;
                }
            }
        }
        if invert_corner {
            // Invert top edge past bottom edge so boundary intersects & det(J) < 0.
            for r in 0..10 {
                for c in 0..MESH_COLS {
                    let idx = r * MESH_COLS + c;
                    g0_uv[plane + idx] = 1.0;
                }
            }
        }

        if with_gt {
            serde_json::json!({
                "id": "page_0",
                "width_px": 1000.0,
                "height_px": 1000.0,
                "w_3d": w_3d,
                "g0_uv": g0_uv,
                "c_crease": c_crease,
                "gt_uv": gt_uv,
                "gt_crease": gt_crease
            })
        } else {
            serde_json::json!({
                "w_3d": w_3d,
                "g0_uv": g0_uv,
                "c_crease": c_crease
            })
        }
    }

    #[test]
    fn validate_mesh_passes_injective_65x45_with_epe_and_crease_f1() {
        let payload = serde_json::to_vec(&synthetic_65x45_json(false, true)).unwrap();
        let report = validate_mesh_json_bytes(&payload, 0.15).unwrap();
        assert!(report.passed);
        assert!(report.all_boundaries_simple);
        assert!(report.min_det_j >= 0.15);
        assert!(report.mean_epe_px.unwrap() < 20.0);
        assert!((report.mean_crease_f1.unwrap() - 1.0).abs() < 1e-5);
    }

    #[test]
    fn validate_mesh_rejects_folded_non_injective_input_when_strict() {
        // Inverted/folded prediction must fail validation (`passed == false`), never silently pass.
        let folded_payload = serde_json::to_vec(&synthetic_65x45_json(true, false)).unwrap();
        let folded_rep = validate_mesh_json_bytes(&folded_payload, 0.15).unwrap();
        assert!(!folded_rep.passed);
        assert_eq!(folded_rep.failed_count, 1);

        let short = serde_json::to_vec(&serde_json::json!({
            "w_3d": [0.0],
            "g0_uv": [0.0],
            "c_crease": [0.0]
        }))
        .unwrap();
        assert!(validate_mesh_json_bytes(&short, 0.15).is_err());

        // Strict threshold > 1.0 causes pass=false even on smooth non-folded grid.
        let ok_payload = serde_json::to_vec(&synthetic_65x45_json(false, false)).unwrap();
        let strict_fail = validate_mesh_json_bytes(&ok_payload, 2.0).unwrap();
        assert!(!strict_fail.passed);
        assert_eq!(strict_fail.failed_count, 1);
    }

    #[test]
    fn parity_contract_matches_compiled_ml_constants() {
        let contract = build_parity_contract();
        assert_eq!(contract.docseg_input_shape, [1, 240, 320, 4]);
        assert_eq!(contract.docseg_out_hw, [120, 160]);
        assert_eq!(contract.uvdoc_input_shape, [1, 3, 736, 512]);
        assert_eq!(contract.uvdoc_grid_hw, [65, 45]);
        assert_eq!(contract.min_det_j, 0.15);
        assert_eq!(contract.ycrcb_probe_sha256.len(), 64);
        assert_eq!(contract.ycrcb_probe_samples.len(), 4);
    }
}
