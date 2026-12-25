// SPDX-License-Identifier: MPL-2.0

//! Dynamic `ONNX Runtime` (`ort` `load-dynamic`) loader, `SHA-256` model-pack gate,
//! `enable_memory_arena_shrinkage = "cpu:0"` session builder, and static-shape inference
//! wrappers for `MobileNetV4-DocSeg-320`, `UVDoc-Crease-65x45`, and `PP-DocLayout-S`.

use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};

use macrodoc_imaging::Sha256Digest;
use ort::environment::Environment;
use ort::session::builder::SessionBuilder;
use ort::session::{RunOptions, Session};
use ort::value::Tensor;
use thiserror::Error;

use crate::model_registry::{ModelPackError, OnnxModelKind, resolve_verified_model_file};

/// Canonical `MobileNetV4-DocSeg-320` 4-channel `(Y, Cb, Cr, LocalHighPass)` NHWC `uint8` packer.
/// Single source of truth shared across `macrodoc-ffi`, `macrodoc-tools`, and Python parity tests.
pub fn build_docseg_ycrcb_hp(rgb8: &[u8], w: u32, h: u32) -> Vec<u8> {
    let wu = w as usize;
    let hu = h as usize;
    let total = wu * hu;
    if wu == 0 || hu == 0 || rgb8.len() < total * 3 {
        return vec![0u8; total * 4];
    }
    let mut y_plane = vec![0i32; total];
    let mut cb_plane = vec![128u8; total];
    let mut cr_plane = vec![128u8; total];
    for (i, px) in rgb8.as_chunks::<3>().0.iter().take(total).enumerate() {
        let r = px[0] as i32;
        let g = px[1] as i32;
        let b = px[2] as i32;
        y_plane[i] = ((77 * r + 150 * g + 29 * b) >> 8).clamp(0, 255);
        cb_plane[i] = (((-43 * r - 85 * g + 128 * b) >> 8) + 128).clamp(0, 255) as u8;
        cr_plane[i] = (((128 * r - 107 * g - 21 * b) >> 8) + 128).clamp(0, 255) as u8;
    }

    let mut out = vec![0u8; total * 4];
    for y_row in 0..hu {
        let next_row = (y_row + 1).min(hu - 1);
        for x in 0..wu {
            let idx = y_row * wu + x;
            let yv = y_plane[idx];
            let yn = y_plane[next_row * wu + x];
            let hp = ((yv - yn).abs() * 4).clamp(0, 255) as u8;
            let o = idx * 4;
            out[o] = yv as u8;
            out[o + 1] = cb_plane[idx];
            out[o + 2] = cr_plane[idx];
            out[o + 3] = hp;
        }
    }
    out
}

/// Static input dimensions for `MobileNetV4-DocSeg-320` (`[1, 240, 320, 4]` `uint8`).
pub const DOCSEG_INPUT_SHAPE: [usize; 4] = [1, 240, 320, 4];
pub const DOCSEG_OUT_HW: (usize, usize) = (120, 160);

/// Static input dimensions for `UVDoc-Crease-65x45` (`[1, 3, 736, 512]` `f32`).
pub const UVDOC_INPUT_SHAPE: [usize; 4] = [1, 3, 736, 512];
pub const UVDOC_GRID_HW: (usize, usize) = (65, 45);

/// Static input dimensions for `PP-DocLayout-S` (`[1, 3, 640, 640]` fallback or `[1, 3, 480, 480]` GFL).
pub const DOC_LAYOUT_STATIC_HW: (usize, usize) = (640, 640);
pub const DOC_LAYOUT_GFL_HW: (usize, usize) = (480, 480);

static ORT_ENV: OnceLock<Mutex<Option<Environment>>> = OnceLock::new();

#[derive(Debug, Error)]
pub enum OrtRuntimeError {
    #[error("model pack or ONNX Runtime dylib not installed: {0}")]
    ModelPackNotInstalled(String),
    #[error("model pack verification error: {0}")]
    Pack(#[from] ModelPackError),
    #[error("ONNX Runtime error: {0}")]
    Ort(String),
    #[error("static tensor shape mismatch: expected {expected}, got {actual}")]
    TensorShapeMismatch { expected: String, actual: String },
    #[error("missing expected ONNX output tensor '{0}'")]
    MissingOutputTensor(String),
}

/// Configuration for dynamic `ort` runtime initialization.
#[derive(Debug, Clone, Default)]
pub struct OrtRuntimeConfig {
    pub dylib_path: Option<PathBuf>,
    pub models_root: Option<PathBuf>,
    pub intra_threads: usize,
}

impl OrtRuntimeConfig {
    /// Reads `ORT_DYLIB_PATH` and `MACRODOC_MODELS_DIR` from the process environment without failing.
    pub fn from_env() -> Self {
        Self {
            dylib_path: std::env::var_os("ORT_DYLIB_PATH")
                .filter(|v| !v.is_empty())
                .map(PathBuf::from),
            models_root: std::env::var_os("MACRODOC_MODELS_DIR")
                .filter(|v| !v.is_empty())
                .map(PathBuf::from),
            intra_threads: 2,
        }
    }
}

/// Resolves the dynamic `libonnxruntime` library path from explicit override, `ORT_DYLIB_PATH`,
/// or a bundled shared library adjacent to the current executable.
pub fn resolve_ort_dylib_path(explicit: Option<&Path>) -> Result<PathBuf, OrtRuntimeError> {
    if let Some(p) = explicit {
        if p.is_file() {
            return Ok(p.to_path_buf());
        }
        return Err(OrtRuntimeError::ModelPackNotInstalled(format!(
            "ORT dylib not found at {}",
            p.display()
        )));
    }

    if let Some(env_p) = std::env::var_os("ORT_DYLIB_PATH").filter(|v| !v.is_empty()) {
        let pb = PathBuf::from(env_p);
        if pb.is_file() {
            return Ok(pb);
        }
        return Err(OrtRuntimeError::ModelPackNotInstalled(format!(
            "ORT_DYLIB_PATH points to missing file {}",
            pb.display()
        )));
    }

    if let Ok(exe) = std::env::current_exe()
        && let Some(dir) = exe.parent()
    {
        let candidates: &[&str] = if cfg!(any(target_os = "macos", target_os = "ios")) {
            &[
                "libonnxruntime.dylib",
                "Frameworks/onnxruntime.framework/onnxruntime",
            ]
        } else {
            &["libonnxruntime.so", "lib/libonnxruntime.so"]
        };
        for rel in candidates {
            let p = dir.join(rel);
            if p.is_file() {
                return Ok(p);
            }
        }
    }

    #[cfg(target_os = "android")]
    {
        Ok(PathBuf::from("libonnxruntime.so"))
    }
    #[cfg(not(target_os = "android"))]
    Err(OrtRuntimeError::ModelPackNotInstalled(
        "ORT_DYLIB_PATH is unset and no bundled libonnxruntime was found".to_owned(),
    ))
}

/// Initializes (or reuses) the process-global dynamic `ort::Environment` with telemetry disabled.
pub fn init_ort_environment(explicit_dylib: Option<&Path>) -> Result<Environment, OrtRuntimeError> {
    let cell = ORT_ENV.get_or_init(|| Mutex::new(None));
    let mut guard = cell
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if let Some(env) = guard.as_ref() {
        return Ok(env.clone());
    }

    let dylib_path = resolve_ort_dylib_path(explicit_dylib)?;
    let builder = ort::init_from(&dylib_path).map_err(|e| {
        OrtRuntimeError::ModelPackNotInstalled(format!(
            "failed to dlopen ONNX Runtime from {}: {e}",
            dylib_path.display()
        ))
    })?;
    let env = builder
        .with_telemetry(false)
        .build()
        .map_err(|e| OrtRuntimeError::Ort(format!("{e}")))?;
    *guard = Some(env.clone());
    Ok(env)
}

/// Official ONNX Runtime `OrtRunOptions` config key for post-run CPU arena shrinkage
/// (`onnxruntime_run_options_config_keys.h::kOrtRunOptionsConfigEnableMemoryArenaShrinkage`).
pub const ORT_RUN_OPT_ARENA_SHRINKAGE_KEY: &str = "memory.enable_memory_arena_shrinkage";
pub const DEFAULT_ARENA_SHRINKAGE_SPEC: &str = "cpu:0";

/// Creates `RunOptions` enabling ONNX Runtime post-run memory arena shrinkage (`AGENTS.md §8`).
/// NOTE: ONNX Runtime only honors `memory.enable_memory_arena_shrinkage` on `RunOptions`, never
/// on `SessionOptions`.
pub fn make_arena_shrinkage_run_options(spec: &str) -> Result<RunOptions, OrtRuntimeError> {
    let mut opts = RunOptions::new().map_err(|e| OrtRuntimeError::Ort(format!("{e}")))?;
    opts.set(ORT_RUN_OPT_ARENA_SHRINKAGE_KEY, spec)
        .map_err(|e| OrtRuntimeError::Ort(format!("{e}")))?;
    Ok(opts)
}

/// Creates a `SessionBuilder` configured for low-RSS mobile execution with disabled memory
/// pattern growth. With `use_xnnpack` it registers the XNNPACK EP (gracefully falling back to
/// CPU if unavailable); without it the session runs on the CPU EP only.
/// Pair with `make_arena_shrinkage_run_options` on every `session.run_with_options`.
pub fn configure_ort_session_builder(
    env: &Environment,
    intra_threads: usize,
    use_xnnpack: bool,
) -> Result<SessionBuilder, OrtRuntimeError> {
    let threads = intra_threads.max(1);
    let builder = Session::builder(env).map_err(|e| OrtRuntimeError::Ort(format!("{e}")))?;
    let builder = builder
        .with_memory_pattern(false)
        .map_err(|e| OrtRuntimeError::Ort(format!("{e}")))?;
    let builder = builder
        .with_intra_threads(threads)
        .map_err(|e| OrtRuntimeError::Ort(format!("{e}")))?;
    if use_xnnpack && let Some(nz) = std::num::NonZeroUsize::new(threads) {
        let xnnpack = ort::ep::XNNPACK::default()
            .with_intra_op_num_threads(nz)
            .build();
        return builder
            .with_execution_providers([xnnpack])
            .map_err(|e| OrtRuntimeError::Ort(format!("{e}")));
    }
    Ok(builder)
}

/// Verifies `onnx_path` against `expected_sha256` (when present) or pack manifest and commits
/// a dynamic `ort::Session` with `enable_memory_arena_shrinkage = "cpu:0"`.
pub fn load_verified_onnx_session_from_root(
    cfg: &OrtRuntimeConfig,
    model: OnnxModelKind,
    relpath_override: Option<&str>,
    expected_sha256: Option<&Sha256Digest>,
) -> Result<Session, OrtRuntimeError> {
    let models_root = cfg.models_root.as_deref().ok_or_else(|| {
        OrtRuntimeError::ModelPackNotInstalled(format!(
            "MACRODOC_MODELS_DIR unset; cannot load {}",
            model.default_filename()
        ))
    })?;
    let relpath = relpath_override.unwrap_or_else(|| model.default_filename());
    let pack_kind = model.pack_kind();
    let verified_path =
        resolve_verified_model_file(models_root, pack_kind.as_ref(), relpath, expected_sha256)
            .map_err(|e| match e {
                ModelPackError::ModelPackNotInstalled(msg) => {
                    OrtRuntimeError::ModelPackNotInstalled(msg)
                }
                other => OrtRuntimeError::Pack(other),
            })?;
    let env = init_ort_environment(cfg.dylib_path.as_deref())?;
    // ONNX Runtime 1.27.1 lets its XNNPACK EP take a `Softmax` of opset 12 or lower whose input
    // has an unknown dimension. It then runs the kernel with a channel count of -1 and reads past
    // the buffer (issue #14). `ppocrv5_mobile_rec.onnx` is opset 7 with dynamic dimensions, so it
    // runs on the CPU EP until the bundled ONNX Runtime rejects such nodes.
    // The text detector's activations peak at ~110 MiB. The arena and the XNNPACK EP each add
    // ~30 MiB to that, or keep it resident after the run, without making it faster on a Pixel 9a.
    let is_det = matches!(model, OnnxModelKind::PpOcrV5MobileDet);
    let is_rec = matches!(model, OnnxModelKind::PpOcrV5MobileRec);
    let use_xnnpack = !is_det && !is_rec;
    // Text recognition dominates a save: four threads take 1.0 s where two take 1.57 s (Pixel 9a).
    let intra_threads = if is_rec && cfg!(target_os = "android") {
        4
    } else {
        cfg.intra_threads
    };
    let mut builder = configure_ort_session_builder(&env, intra_threads, use_xnnpack)?;
    if is_det {
        builder = builder
            .with_execution_providers([ort::ep::CPU::default().with_arena_allocator(false).build()])
            .map_err(|e| OrtRuntimeError::Ort(format!("{e}")))?;
    }
    builder
        .commit_from_file(verified_path)
        .map_err(|e| OrtRuntimeError::Ort(format!("{e}")))
}

/// Explicit fallback representation when `MobileNetV4-DocSeg-320` or `ORT_DYLIB_PATH` is absent.
#[derive(Debug, Clone, PartialEq)]
pub enum DocSegOutcome {
    Inference(DocSegOutput),
    Geometric4PtFallback {
        quad_norm: [[f32; 2]; 4],
        reason: String,
    },
}

#[derive(Debug, Clone, PartialEq)]
pub struct DocSegOutput {
    /// `[1, 1, 120, 160]` flattened document segmentation probability map.
    pub p_doc: Vec<f32>,
    /// `[1, 2, 120, 160]` flattened edge/gutter SDF map.
    pub d_edge: Vec<f32>,
    /// `[1, 1, 120, 160]` flattened margin finger intrusion mask.
    pub p_finger: Vec<f32>,
}

/// Real `ort::Session` runner for `MobileNetV4-DocSeg-320` (`[1, 240, 320, 4]` `uint8`).
pub struct DocSegSession {
    session: Session,
    run_options: RunOptions,
}

impl DocSegSession {
    pub fn load(
        cfg: &OrtRuntimeConfig,
        expected_sha256: Option<&Sha256Digest>,
    ) -> Result<Self, OrtRuntimeError> {
        let session = load_verified_onnx_session_from_root(
            cfg,
            OnnxModelKind::MobileNetV4DocSeg320,
            None,
            expected_sha256,
        )?;
        let run_options = make_arena_shrinkage_run_options(DEFAULT_ARENA_SHRINKAGE_SPEC)?;
        Ok(Self {
            session,
            run_options,
        })
    }

    pub fn run(&mut self, frame_ycrcb_hp: &[u8]) -> Result<DocSegOutput, OrtRuntimeError> {
        let expected_len = DOCSEG_INPUT_SHAPE[0]
            * DOCSEG_INPUT_SHAPE[1]
            * DOCSEG_INPUT_SHAPE[2]
            * DOCSEG_INPUT_SHAPE[3];
        if frame_ycrcb_hp.len() != expected_len {
            return Err(OrtRuntimeError::TensorShapeMismatch {
                expected: format!("{DOCSEG_INPUT_SHAPE:?} ({expected_len} bytes)"),
                actual: format!("{} bytes", frame_ycrcb_hp.len()),
            });
        }
        let tensor = Tensor::<u8>::from_array((DOCSEG_INPUT_SHAPE, frame_ycrcb_hp.to_vec()))
            .map_err(|e| OrtRuntimeError::Ort(format!("{e}")))?;
        let outputs = self
            .session
            .run_with_options(ort::inputs![tensor], &self.run_options)
            .map_err(|e| OrtRuntimeError::Ort(format!("{e}")))?;
        if outputs.len() < 3 {
            return Err(OrtRuntimeError::MissingOutputTensor(
                "expected p_doc, d_edge, p_finger outputs".to_owned(),
            ));
        }

        let (_, p_doc_slice) = outputs[0]
            .try_extract_tensor::<f32>()
            .map_err(|e| OrtRuntimeError::Ort(format!("{e}")))?;
        let (_, d_edge_slice) = outputs[1]
            .try_extract_tensor::<f32>()
            .map_err(|e| OrtRuntimeError::Ort(format!("{e}")))?;
        let (_, p_finger_slice) = outputs[2]
            .try_extract_tensor::<f32>()
            .map_err(|e| OrtRuntimeError::Ort(format!("{e}")))?;

        Ok(DocSegOutput {
            p_doc: p_doc_slice.to_vec(),
            d_edge: d_edge_slice.to_vec(),
            p_finger: p_finger_slice.to_vec(),
        })
    }
}

/// Runs `MobileNetV4-DocSeg-320` when installed, or explicitly falls back to a geometric 4-point
/// boundary estimate when `ORT_DYLIB_PATH` or model packs are absent.
pub fn run_docseg_or_geometric_fallback(
    cfg: &OrtRuntimeConfig,
    expected_sha256: Option<&Sha256Digest>,
    frame_ycrcb_hp: &[u8],
) -> Result<DocSegOutcome, OrtRuntimeError> {
    match DocSegSession::load(cfg, expected_sha256) {
        Ok(mut sess) => Ok(DocSegOutcome::Inference(sess.run(frame_ycrcb_hp)?)),
        Err(OrtRuntimeError::ModelPackNotInstalled(reason))
        | Err(OrtRuntimeError::Pack(ModelPackError::ModelPackNotInstalled(reason))) => {
            Ok(DocSegOutcome::Geometric4PtFallback {
                quad_norm: [[0.0, 0.0], [1.0, 0.0], [1.0, 1.0], [0.0, 1.0]],
                reason,
            })
        }
        Err(other) => Err(other),
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct UvDocOutput {
    /// `[1, 3, 65, 45]` 3D surface coordinates.
    pub w_3d: Vec<f32>,
    /// `[1, 2, 65, 45]` coarse UV displacement grid.
    pub g0_uv: Vec<f32>,
    /// `[1, 2, 65, 45]` C0 crease discontinuity hinge probabilities.
    pub c_crease: Vec<f32>,
}

/// Real `ort::Session` runner for `UVDoc-Crease-65x45` (`[1, 3, 736, 512]` `f32`).
pub struct UvDocSession {
    session: Session,
    run_options: RunOptions,
}

impl UvDocSession {
    pub fn load(
        cfg: &OrtRuntimeConfig,
        expected_sha256: Option<&Sha256Digest>,
    ) -> Result<Self, OrtRuntimeError> {
        let session = load_verified_onnx_session_from_root(
            cfg,
            OnnxModelKind::UvDocCrease65x45,
            None,
            expected_sha256,
        )?;
        let run_options = make_arena_shrinkage_run_options(DEFAULT_ARENA_SHRINKAGE_SPEC)?;
        Ok(Self {
            session,
            run_options,
        })
    }

    pub fn run(&mut self, rgb_proxy_chw: &[f32]) -> Result<UvDocOutput, OrtRuntimeError> {
        let expected_len = UVDOC_INPUT_SHAPE[0]
            * UVDOC_INPUT_SHAPE[1]
            * UVDOC_INPUT_SHAPE[2]
            * UVDOC_INPUT_SHAPE[3];
        if rgb_proxy_chw.len() != expected_len {
            return Err(OrtRuntimeError::TensorShapeMismatch {
                expected: format!("{UVDOC_INPUT_SHAPE:?} ({expected_len} floats)"),
                actual: format!("{} floats", rgb_proxy_chw.len()),
            });
        }
        let tensor = Tensor::<f32>::from_array((UVDOC_INPUT_SHAPE, rgb_proxy_chw.to_vec()))
            .map_err(|e| OrtRuntimeError::Ort(format!("{e}")))?;
        let outputs = self
            .session
            .run_with_options(ort::inputs![tensor], &self.run_options)
            .map_err(|e| OrtRuntimeError::Ort(format!("{e}")))?;
        if outputs.len() < 3 {
            return Err(OrtRuntimeError::MissingOutputTensor(
                "expected w_3d, g0_uv, c_crease outputs".to_owned(),
            ));
        }

        let (_, w_3d_slice) = outputs[0]
            .try_extract_tensor::<f32>()
            .map_err(|e| OrtRuntimeError::Ort(format!("{e}")))?;
        let (_, g0_uv_slice) = outputs[1]
            .try_extract_tensor::<f32>()
            .map_err(|e| OrtRuntimeError::Ort(format!("{e}")))?;
        let (_, c_crease_slice) = outputs[2]
            .try_extract_tensor::<f32>()
            .map_err(|e| OrtRuntimeError::Ort(format!("{e}")))?;

        Ok(UvDocOutput {
            w_3d: w_3d_slice.to_vec(),
            g0_uv: g0_uv_slice.to_vec(),
            c_crease: c_crease_slice.to_vec(),
        })
    }
}

/// Layout detection region produced by `PP-DocLayout-S`.
#[derive(Debug, Clone, PartialEq)]
pub struct LayoutDetection {
    pub class_id: u32,
    pub is_figure_exclusion: bool,
    pub score: f32,
    pub bbox_px: [u32; 4],
}

/// Real `ort::Session` runner for `PP-DocLayout-S` (`[1, 3, 640, 640]` `f32`).
pub struct DocLayoutSession {
    session: Session,
    run_options: RunOptions,
}

impl DocLayoutSession {
    pub fn load(
        cfg: &OrtRuntimeConfig,
        expected_sha256: Option<&Sha256Digest>,
    ) -> Result<Self, OrtRuntimeError> {
        let session = load_verified_onnx_session_from_root(
            cfg,
            OnnxModelKind::PpDocLayoutS,
            None,
            expected_sha256,
        )?;
        let run_options = make_arena_shrinkage_run_options(DEFAULT_ARENA_SHRINKAGE_SPEC)?;
        Ok(Self {
            session,
            run_options,
        })
    }

    fn run_gfl_two_input(
        &mut self,
        rgb_chw_640: &[f32],
        page_w: u32,
        page_h: u32,
        score_threshold: f32,
    ) -> Result<Vec<LayoutDetection>, OrtRuntimeError> {
        // `PP-DocLayout-S` GFL 2-input ONNX (`image` [1,3,480,480] + `scale_factor` [1,2]).
        let (gh, gw) = DOC_LAYOUT_GFL_HW;
        let src_plane = DOC_LAYOUT_STATIC_HW.0 * DOC_LAYOUT_STATIC_HW.1;
        let dst_plane = gh * gw;
        let means = [0.485f32, 0.456f32, 0.406f32];
        let stds = [0.229f32, 0.224f32, 0.225f32];
        let mut norm_480 = vec![0.0f32; 3 * dst_plane];
        for ch in 0..3 {
            for dy in 0..gh {
                let sy = ((dy * DOC_LAYOUT_STATIC_HW.0) / gh).min(DOC_LAYOUT_STATIC_HW.0 - 1);
                for dx in 0..gw {
                    let sx = ((dx * DOC_LAYOUT_STATIC_HW.1) / gw).min(DOC_LAYOUT_STATIC_HW.1 - 1);
                    let v = rgb_chw_640[ch * src_plane + sy * DOC_LAYOUT_STATIC_HW.1 + sx];
                    norm_480[ch * dst_plane + dy * gw + dx] = (v - means[ch]) / stds[ch];
                }
            }
        }
        let img_tensor = Tensor::<f32>::from_array(([1usize, 3, gh, gw], norm_480))
            .map_err(|e| OrtRuntimeError::Ort(format!("{e}")))?;
        let scale_factor = Tensor::<f32>::from_array((
            [1usize, 2],
            vec![
                (gh as f32) / (page_h.max(1) as f32),
                (gw as f32) / (page_w.max(1) as f32),
            ],
        ))
        .map_err(|e| OrtRuntimeError::Ort(format!("{e}")))?;
        let outputs = self
            .session
            .run_with_options(ort::inputs![img_tensor, scale_factor], &self.run_options)
            .map_err(|e| OrtRuntimeError::Ort(format!("{e}")))?;
        if outputs.len() == 0 {
            return Err(OrtRuntimeError::MissingOutputTensor(
                "PP-DocLayout-S returned no outputs".to_owned(),
            ));
        }
        let (shape, data) = outputs[0]
            .try_extract_tensor::<f32>()
            .map_err(|e| OrtRuntimeError::Ort(format!("{e}")))?;
        let dims: &[i64] = shape;
        let row_len = dims.last().copied().unwrap_or(0) as usize;
        if row_len < 6 {
            return Ok(Vec::new());
        }
        let valid_rows = if outputs.len() >= 2 {
            if let Ok((_, n_i64)) = outputs[1].try_extract_tensor::<i64>() {
                n_i64.first().copied().unwrap_or(0).max(0) as usize
            } else if let Ok((_, n_i32)) = outputs[1].try_extract_tensor::<i32>() {
                n_i32.first().copied().unwrap_or(0).max(0) as usize
            } else {
                data.len() / row_len
            }
        } else {
            data.len() / row_len
        };

        let mut detections = Vec::new();
        for row in data.chunks_exact(row_len).take(valid_rows) {
            let class_id = row[0].max(0.0).round() as u32;
            let score = row[1];
            if !score.is_finite() || score < score_threshold {
                continue;
            }
            let x0 = row[2].round().clamp(0.0, page_w as f32) as u32;
            let y0 = row[3].round().clamp(0.0, page_h as f32) as u32;
            let x1 = row[4].round().clamp(0.0, page_w as f32) as u32;
            let y1 = row[5].round().clamp(0.0, page_h as f32) as u32;
            if x1 <= x0 || y1 <= y0 {
                continue;
            }
            detections.push(LayoutDetection {
                class_id,
                is_figure_exclusion: is_figure_exclusion_class(class_id),
                score,
                bbox_px: [x0, y0, x1, y1],
            });
        }
        Ok(detections)
    }

    /// Runs `PP-DocLayout-S` over a `[1, 3, 640, 640]` RGB `f32` CHW tensor and maps detections
    /// back into `[0..page_w, 0..page_h]`.
    pub fn run(
        &mut self,
        rgb_chw_640: &[f32],
        page_w: u32,
        page_h: u32,
        score_threshold: f32,
    ) -> Result<Vec<LayoutDetection>, OrtRuntimeError> {
        let expected_len = 3 * DOC_LAYOUT_STATIC_HW.0 * DOC_LAYOUT_STATIC_HW.1;
        if rgb_chw_640.len() != expected_len {
            return Err(OrtRuntimeError::TensorShapeMismatch {
                expected: format!("[1, 3, 640, 640] ({expected_len} floats)"),
                actual: format!("{} floats", rgb_chw_640.len()),
            });
        }

        let input_count = self.session.inputs().len();
        if input_count == 2 {
            return self.run_gfl_two_input(rgb_chw_640, page_w, page_h, score_threshold);
        }

        let img_tensor = Tensor::<f32>::from_array((
            [1usize, 3, DOC_LAYOUT_STATIC_HW.0, DOC_LAYOUT_STATIC_HW.1],
            rgb_chw_640.to_vec(),
        ))
        .map_err(|e| OrtRuntimeError::Ort(format!("{e}")))?;

        let outputs = if input_count >= 3 {
            let im_shape = Tensor::<f32>::from_array(([1usize, 2], vec![640.0f32, 640.0]))
                .map_err(|e| OrtRuntimeError::Ort(format!("{e}")))?;
            let scale_factor = Tensor::<f32>::from_array(([1usize, 2], vec![1.0f32, 1.0]))
                .map_err(|e| OrtRuntimeError::Ort(format!("{e}")))?;
            self.session
                .run_with_options(
                    ort::inputs![im_shape, img_tensor, scale_factor],
                    &self.run_options,
                )
                .map_err(|e| OrtRuntimeError::Ort(format!("{e}")))?
        } else {
            self.session
                .run_with_options(ort::inputs![img_tensor], &self.run_options)
                .map_err(|e| OrtRuntimeError::Ort(format!("{e}")))?
        };

        if outputs.len() == 0 {
            return Err(OrtRuntimeError::MissingOutputTensor(
                "PP-DocLayout-S returned no outputs".to_owned(),
            ));
        }

        let (shape, data) = outputs[0]
            .try_extract_tensor::<f32>()
            .map_err(|e| OrtRuntimeError::Ort(format!("{e}")))?;
        let dims: &[i64] = shape;
        let row_len = dims.last().copied().unwrap_or(0) as usize;
        if row_len < 6 {
            return Ok(Vec::new());
        }

        let sx = (page_w as f32) / (DOC_LAYOUT_STATIC_HW.1 as f32);
        let sy = (page_h as f32) / (DOC_LAYOUT_STATIC_HW.0 as f32);
        let mut detections = Vec::new();

        for row in data.chunks_exact(row_len) {
            let class_id = row[0].max(0.0).round() as u32;
            let score = row[1];
            if !score.is_finite() || score < score_threshold {
                continue;
            }
            let x0 = (row[2] * sx).round().clamp(0.0, page_w as f32) as u32;
            let y0 = (row[3] * sy).round().clamp(0.0, page_h as f32) as u32;
            let x1 = (row[4] * sx).round().clamp(0.0, page_w as f32) as u32;
            let y1 = (row[5] * sy).round().clamp(0.0, page_h as f32) as u32;
            if x1 <= x0 || y1 <= y0 {
                continue;
            }
            let is_figure_exclusion = is_figure_exclusion_class(class_id);
            detections.push(LayoutDetection {
                class_id,
                is_figure_exclusion,
                score,
                bbox_px: [x0, y0, x1, y1],
            });
        }

        Ok(detections)
    }
}

/// `PP-DocLayout-S` 23-class ontology (`inference.yml`):
/// `1=image`, `16=seal`, `18=chart`, `20=header_image`, `21=footer_image`.
pub fn is_figure_exclusion_class(class_id: u32) -> bool {
    matches!(class_id, 1 | 16 | 18 | 20 | 21)
}

/// Filters `PP-DocLayout-S` figure exclusions so any region overlapping a `PP-OCRv5_mobile_det`
/// text box is never suppressed from Layer-1 MRC text preservation (`AGENTS.md §3`).
pub fn filter_figure_exclusions_against_ocr(
    detections: &[LayoutDetection],
    ocr_text_boxes_px: &[[u32; 4]],
) -> Vec<[u32; 4]> {
    let mut figure_boxes = Vec::new();
    for det in detections {
        if !det.is_figure_exclusion {
            continue;
        }
        let [fx0, fy0, fx1, fy1] = det.bbox_px;
        let overlaps_ocr = ocr_text_boxes_px.iter().any(|&[tx0, ty0, tx1, ty1]| {
            let ix0 = fx0.max(tx0);
            let iy0 = fy0.max(ty0);
            let ix1 = fx1.min(tx1);
            let iy1 = fy1.min(ty1);
            ix1 > ix0 && iy1 > iy0
        });
        if !overlaps_ocr {
            figure_boxes.push(det.bbox_px);
        }
    }
    figure_boxes
}

/// Resizes an interleaved RGB8 slice `(src_w, src_h)` into `[3, dst_h, dst_w]` normalized `[0.0..1.0]` CHW `f32`.
pub fn resize_rgb8_to_chw_f32(
    rgb8: &[u8],
    src_w: u32,
    src_h: u32,
    dst_w: usize,
    dst_h: usize,
) -> Vec<f32> {
    let mut out = vec![0.0f32; 3 * dst_h * dst_w];
    if src_w == 0
        || src_h == 0
        || dst_w == 0
        || dst_h == 0
        || rgb8.len() < (src_w as usize * src_h as usize * 3)
    {
        return out;
    }
    let plane = dst_h * dst_w;
    for dy in 0..dst_h {
        let fy = ((dy as f32 + 0.5) * (src_h as f32) / (dst_h as f32) - 0.5)
            .clamp(0.0, (src_h - 1) as f32);
        let y0 = fy.floor() as usize;
        let y1 = (y0 + 1).min(src_h as usize - 1);
        let wy = fy - y0 as f32;

        for dx in 0..dst_w {
            let fx = ((dx as f32 + 0.5) * (src_w as f32) / (dst_w as f32) - 0.5)
                .clamp(0.0, (src_w - 1) as f32);
            let x0 = fx.floor() as usize;
            let x1 = (x0 + 1).min(src_w as usize - 1);
            let wx = fx - x0 as f32;

            let i00 = (y0 * src_w as usize + x0) * 3;
            let i10 = (y0 * src_w as usize + x1) * 3;
            let i01 = (y1 * src_w as usize + x0) * 3;
            let i11 = (y1 * src_w as usize + x1) * 3;

            for ch in 0..3 {
                let c00 = rgb8[i00 + ch] as f32;
                let c10 = rgb8[i10 + ch] as f32;
                let c01 = rgb8[i01 + ch] as f32;
                let c11 = rgb8[i11 + ch] as f32;
                let c0 = c00 * (1.0 - wx) + c10 * wx;
                let c1 = c01 * (1.0 - wx) + c11 * wx;
                out[ch * plane + dy * dst_w + dx] =
                    ((c0 * (1.0 - wy) + c1 * wy) / 255.0).clamp(0.0, 1.0);
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn missing_ort_dylib_returns_explicit_model_pack_not_installed_and_geometric_fallback() {
        let cfg = OrtRuntimeConfig {
            dylib_path: Some(PathBuf::from("/nonexistent/libonnxruntime.so")),
            models_root: Some(PathBuf::from("/nonexistent/models")),
            intra_threads: 2,
        };
        let err = resolve_ort_dylib_path(cfg.dylib_path.as_deref()).unwrap_err();
        assert!(matches!(err, OrtRuntimeError::ModelPackNotInstalled(_)));

        let dummy_frame = vec![128u8; 240 * 320 * 4];
        let outcome = run_docseg_or_geometric_fallback(&cfg, None, &dummy_frame).unwrap();
        assert!(matches!(
            outcome,
            DocSegOutcome::Geometric4PtFallback { .. }
        ));

        let uv_err = UvDocSession::load(&cfg, None).err().unwrap();
        assert!(matches!(uv_err, OrtRuntimeError::ModelPackNotInstalled(_)));
    }

    #[test]
    fn layout_figure_exclusion_preserves_overlapping_ocr_text_boxes() {
        let dets = vec![
            LayoutDetection {
                class_id: 3, // figure
                is_figure_exclusion: true,
                score: 0.92,
                bbox_px: [100, 100, 400, 400],
            },
            LayoutDetection {
                class_id: 6, // photo/figure
                is_figure_exclusion: true,
                score: 0.88,
                bbox_px: [500, 100, 700, 300],
            },
        ];
        // OCR hit overlaps first figure box, does not overlap second
        let ocr_boxes = vec![[120, 150, 300, 190]];
        let exclusions = filter_figure_exclusions_against_ocr(&dets, &ocr_boxes);
        assert_eq!(exclusions, vec![[500, 100, 700, 300]]);
    }

    #[test]
    fn arena_shrinkage_run_options_uses_real_ort_run_config_key() {
        assert_eq!(
            ORT_RUN_OPT_ARENA_SHRINKAGE_KEY,
            "memory.enable_memory_arena_shrinkage"
        );
        if let Ok(_dylib) = resolve_ort_dylib_path(None) {
            let _env = init_ort_environment(None).expect("init ort env");
            let opts = make_arena_shrinkage_run_options(DEFAULT_ARENA_SHRINKAGE_SPEC)
                .expect("ORT must accept memory.enable_memory_arena_shrinkage on RunOptions");
            drop(opts);
        }
    }
}
