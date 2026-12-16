# SPDX-License-Identifier: MPL-2.0
"""ONNX FP32/INT8/FP16 export, Rust ARAP mesh validation, and ORT evaluation for UVDoc-Crease-65x45."""

from __future__ import annotations

import contextlib
import json
import math
import os
import pathlib
import shutil
import subprocess
import time
from collections.abc import Sequence
from dataclasses import dataclass
from typing import TYPE_CHECKING, Any, Protocol

import numpy as np
import onnx
from onnx import TensorProto

from macrodoc_dev.cleanroom.core.ml_pipeline_common import (
    LabelOverrideStore,
    ShardReader,
    ShardRef,
    atomic_write_json,
    repo_root,
)
from macrodoc_dev.cleanroom.core.origami_sensor_ops import (
    check_boundary_injectivity,
    compute_min_mesh_det_j,
)
from macrodoc_dev.cleanroom.train.ml_ort_utils import (
    benchmark_ort_providers,
    convert_fp32_to_fp16_io32,
    evaluate_model_gates,
    export_torch_to_onnx_fp32,
    quantize_onnx_static_qdq,
)
from macrodoc_dev.cleanroom.train.ml_train_utils import save_torch_ckpt
from macrodoc_dev.cleanroom.train.uvdoc_data import load_shard_item
from macrodoc_dev.cleanroom.train.uvdoc_losses import compute_torch_det_j
from macrodoc_dev.cleanroom.train.uvdoc_model import (
    UVDOC_CONTRACT,
    UVDocRunCtx,
    require_torch_uvdoc,
)

if TYPE_CHECKING:
    import torch
    from torch import nn

try:
    import onnxruntime as _ort
except ImportError:
    _ort = None

try:
    from onnxruntime.quantization import CalibrationDataReader as _CalibrationDataReader
except ImportError:
    _CalibrationDataReader = None


def _require_ort():
    if _ort is None:
        raise RuntimeError(
            "onnxruntime is required for UVDoc ONNX validation; run via .direnv/ml-venv"
        )
    return _ort


def _require_ort_calib_reader():
    if _CalibrationDataReader is None:
        raise RuntimeError(
            "onnxruntime.quantization is required for UVDoc INT8 export; run via .direnv/ml-venv"
        )
    return _CalibrationDataReader


def export_fp32_onnx(torch_model: nn.Module, fp32_path: pathlib.Path) -> None:
    torch, _, _, _, _ = require_torch_uvdoc()
    raw = getattr(torch_model, "_orig_mod", torch_model)
    raw = raw.cpu().to(memory_format=torch.contiguous_format).eval()
    dummy = torch.zeros((1, 3, 736, 512), dtype=torch.float32)
    export_torch_to_onnx_fp32(
        raw,
        dummy,
        fp32_path,
        input_names=["rgb_proxy"],
        output_names=["w_3d", "g0_uv", "c_crease"],
        opset_version=19,
    )


def quantize_to_qdq_int8(
    fp32_path: pathlib.Path,
    calib_inputs: list[np.ndarray],
    out_onnx: pathlib.Path,
    qat_act_abs_max: dict[str, float] | None = None,
) -> None:
    calib_reader_cls = _require_ort_calib_reader()

    class Reader(calib_reader_cls):
        def __init__(self, samples: list[np.ndarray]) -> None:
            self._iter = iter(samples)

        def get_next(self) -> dict[str, np.ndarray] | None:
            try:
                arr = next(self._iter)
                return {"rgb_proxy": arr[None, ...].astype(np.float32)}
            except StopIteration:
                return None

    quantize_onnx_static_qdq(
        fp32_path,
        Reader(calib_inputs[:64]),
        out_onnx,
        per_channel=True,
        qat_act_abs_max=qat_act_abs_max,
    )


def find_validate_mesh_bin() -> list[str] | None:
    root = repo_root()
    for cand in (
        root / "target" / "release" / "macrodoc-validate-mesh",
        root / "target" / "debug" / "macrodoc-validate-mesh",
    ):
        if cand.is_file() and os.access(cand, os.X_OK):
            return [str(cand)]
    found = shutil.which("macrodoc-validate-mesh")
    if found:
        return [found]
    return None


def python_fallback_validate_mesh(samples_payload: list[dict[str, Any]]) -> dict[str, Any]:
    """Lightweight geometry/det_J fallback when Rust `macrodoc-validate-mesh` binary is absent (e.g. Colab)."""
    min_det_j = float("inf")
    all_simple = True
    passed_count = 0
    epes: list[float] = []
    f1s: list[float] = []
    for item in samples_payload:
        g0 = np.asarray(item["g0_uv"], dtype=np.float32)
        if g0.ndim == 4:
            g0 = g0[0]
        if g0.ndim == 1:
            g0 = g0.reshape(2, 65, 45)
        w_px = float(item.get("width_px", 1000.0))
        h_px = float(item.get("height_px", 1000.0))
        uv_2chw = np.stack(
            [(g0[0] + 1.0) * 0.5 * (w_px - 1.0), (g0[1] + 1.0) * 0.5 * (h_px - 1.0)], axis=0
        )
        det = float(compute_min_mesh_det_j(uv_2chw))
        simple = bool(check_boundary_injectivity(uv_2chw))
        uv = np.transpose(uv_2chw, (1, 2, 0))
        min_det_j = min(min_det_j, det)
        all_simple = all_simple and simple
        if simple and det >= 0.15:
            passed_count += 1
        if "gt_uv" in item:
            gt = np.asarray(item["gt_uv"], dtype=np.float32)
            if gt.ndim == 4:
                gt = gt[0]
            if gt.ndim == 1:
                gt = gt.reshape(2, 65, 45)
            gt_uv = np.stack(
                [(gt[0] + 1.0) * 0.5 * (w_px - 1.0), (gt[1] + 1.0) * 0.5 * (h_px - 1.0)], axis=-1
            )
            epes.append(float(np.linalg.norm(uv - gt_uv, axis=-1).mean()))
        if "gt_crease" in item:
            pred_c = np.asarray(item["c_crease"], dtype=np.float32).reshape(-1) > 0.5
            gt_c = np.asarray(item["gt_crease"], dtype=np.float32).reshape(-1) > 0.5
            tp = int(np.sum(pred_c & gt_c))
            fp = int(np.sum(pred_c & ~gt_c))
            fn = int(np.sum(~pred_c & gt_c))
            f1s.append(
                1.0
                if (tp + fp + fn == 0)
                else (0.0 if tp == 0 else (2.0 * tp) / (2.0 * tp + fp + fn))
            )

    n = len(samples_payload)
    return {
        "validator": "python_det_j_fallback",
        "passed": passed_count == n and n > 0,
        "min_det_j_threshold": 0.15,
        "sample_count": n,
        "passed_count": passed_count,
        "failed_count": n - passed_count,
        "min_det_j": 0.0 if not math.isfinite(min_det_j) else float(min_det_j),
        "all_boundaries_simple": all_simple,
        "mean_epe_px": float(np.mean(epes)) if epes else None,
        "mean_crease_f1": float(np.mean(f1s)) if f1s else None,
    }


def invoke_rust_validate_mesh(
    samples_payload: list[dict[str, Any]],
    work_dir: pathlib.Path,
    allow_python_mesh_fallback: bool = False,
) -> dict[str, Any] | None:
    cmd_prefix = find_validate_mesh_bin()
    if cmd_prefix is None:
        cargo = shutil.which("cargo")
        if cargo is None:
            if allow_python_mesh_fallback:
                return python_fallback_validate_mesh(samples_payload)
            return None
        cmd_prefix = [
            cargo,
            "run",
            "--quiet",
            "--locked",
            "--offline",
            "-p",
            "macrodoc-tools",
            "--bin",
            "macrodoc-validate-mesh",
            "--",
        ]

    in_json = work_dir / "uvdoc_mesh_preds.json"
    out_json = work_dir / "uvdoc_mesh_report.json"
    out_json.unlink(missing_ok=True)
    in_json.write_text(json.dumps({"samples": samples_payload}), encoding="utf-8")

    proc = subprocess.run(
        [*cmd_prefix, "--input", str(in_json), "--out", str(out_json), "--min-det-j", "0.15"],
        capture_output=True,
        text=True,
        check=False,
    )
    if out_json.is_file():
        rep = json.loads(out_json.read_text(encoding="utf-8"))
        rep["cli_exit_code"] = proc.returncode
        return rep
    return {
        "passed": False,
        "cli_exit_code": proc.returncode,
        "stderr": proc.stderr.strip(),
    }


class _OrtSessionLike(Protocol):
    def run(
        self, output_names: list[str] | None, input_feed: dict[str, np.ndarray]
    ) -> Sequence[Any]: ...


@dataclass(frozen=True)
class UVDocEvalConfig:
    precision: str = "int8"
    warmup: int = 3
    runs: int = 15
    cloud_gates: bool = False
    allow_python_mesh_fallback: bool = False
    label_override: LabelOverrideStore | None = None


def compute_crease_f1(pred_c_arr: np.ndarray, gt_c_arr: np.ndarray) -> float:
    pred_c = pred_c_arr >= 0.5
    gt_c = gt_c_arr >= 0.5
    tp = float(np.logical_and(pred_c, gt_c).sum())
    fp = float(np.logical_and(pred_c, ~gt_c).sum())
    fn = float(np.logical_and(~pred_c, gt_c).sum())
    if tp == 0 and fp == 0 and fn == 0:
        return 1.0
    if tp == 0:
        return 0.0
    return (2.0 * tp) / (2.0 * tp + fp + fn)


def _benchmark_uvdoc_latency(
    onnx_path: pathlib.Path,
    sess: _OrtSessionLike,
    in_name: str,
    bench_rgbs: list[np.ndarray],
    *,
    warmup: int,
    runs: int,
) -> tuple[float, float, dict[str, dict[str, Any]]]:
    feed_samples = [{in_name: arr[None, ...].astype(np.float32)} for arr in bench_rgbs]
    provider_bench = benchmark_ort_providers(
        onnx_path,
        feed_samples,
        warmup=warmup,
        runs=runs,
        intra_threads=4,
        include_coreml=True,
    )
    cpu_bench = provider_bench.get("cpu", {})
    if cpu_bench.get("available"):
        return float(cpu_bench["mean_ms"]), float(cpu_bench["p95_ms"]), provider_bench
    sample_x = bench_rgbs[0][None, ...].astype(np.float32)
    for _ in range(warmup):
        sess.run(None, {in_name: sample_x})
    latencies_ms: list[float] = []
    for i in range(runs):
        inp = bench_rgbs[i % len(bench_rgbs)][None, ...].astype(np.float32)
        t0 = time.perf_counter()
        sess.run(None, {in_name: inp})
        latencies_ms.append((time.perf_counter() - t0) * 1000.0)
    return float(np.mean(latencies_ms)), float(np.percentile(latencies_ms, 95)), provider_bench


def evaluate_onnx(
    onnx_path: pathlib.Path,
    val_paths: Sequence[pathlib.Path | ShardRef],
    eval_cfg: UVDocEvalConfig | None = None,
) -> dict[str, Any]:
    cfg = eval_cfg or UVDocEvalConfig()
    ort = _require_ort()
    gates = UVDOC_CONTRACT["cloud_gates"] if cfg.cloud_gates else UVDOC_CONTRACT["gates"]
    size_bytes = onnx_path.stat().st_size
    opts = ort.SessionOptions()
    opts.graph_optimization_level = ort.GraphOptimizationLevel.ORT_ENABLE_ALL
    opts.intra_op_num_threads = 4
    sess = ort.InferenceSession(
        str(onnx_path), sess_options=opts, providers=["CPUExecutionProvider"]
    )
    in_meta = sess.get_inputs()[0]
    in_name = in_meta.name
    out_metas = {o.name: list(o.shape) for o in sess.get_outputs()}
    contract_ok = (
        in_name == UVDOC_CONTRACT["input_name"]
        and list(in_meta.shape) == UVDOC_CONTRACT["input_shape"]
        and out_metas == UVDOC_CONTRACT["outputs"]
    )

    reader = ShardReader(label_override=cfg.label_override)
    try:
        bench_rgbs = [
            load_shard_item(val_paths[i % len(val_paths)], reader)["rgb"]
            for i in range(min(len(val_paths), 8))
        ]
        mean_ms, p95_ms, provider_bench = _benchmark_uvdoc_latency(
            onnx_path, sess, in_name, bench_rgbs, warmup=cfg.warmup, runs=cfg.runs
        )

        mesh_samples: list[dict[str, Any]] = []
        epe_px_list: list[float] = []
        f1_list: list[float] = []
        for idx, p in enumerate(val_paths):
            item = load_shard_item(p, reader)
            raw_outs = sess.run(None, {in_name: item["rgb"][None, ...].astype(np.float32)})
            w_pred = np.asarray(raw_outs[0], dtype=np.float32)
            g0_pred = np.asarray(raw_outs[1], dtype=np.float32)
            c_pred = np.asarray(raw_outs[2], dtype=np.float32)
            if not (
                np.all(np.isfinite(w_pred))
                and np.all(np.isfinite(g0_pred))
                and np.all(np.isfinite(c_pred))
            ):
                raise RuntimeError("Non-finite ONNX output in UVDoc-Crease-65x45")

            du = (g0_pred[0, 0] - item["g0_uv"][0]) * 0.5 * 512.0
            dv = (g0_pred[0, 1] - item["g0_uv"][1]) * 0.5 * 736.0
            epe_px_list.append(float(np.mean(np.hypot(du, dv))))
            f1_list.append(compute_crease_f1(c_pred[0], item["c_crease"]))
            if idx < 256:
                mesh_samples.append(
                    {
                        "id": f"val_{idx:03d}",
                        "width_px": 512.0,
                        "height_px": 736.0,
                        "w_3d": w_pred[0].tolist(),
                        "g0_uv": g0_pred[0].tolist(),
                        "c_crease": c_pred[0].tolist(),
                        "gt_uv": item["g0_uv"].tolist(),
                        "gt_crease": item["c_crease"].tolist(),
                    }
                )
    finally:
        reader.close()

    rust_report = (
        invoke_rust_validate_mesh(
            mesh_samples,
            onnx_path.parent,
            allow_python_mesh_fallback=cfg.allow_python_mesh_fallback,
        )
        if mesh_samples
        else None
    )
    mean_epe = float(np.mean(epe_px_list))
    mean_f1 = float(np.mean(f1_list))
    size_limit = int(
        UVDOC_CONTRACT["max_fp16_pivot_bytes"]
        if cfg.precision == "fp16"
        else UVDOC_CONTRACT["max_int8_bytes"]
    )
    rust_passed = bool(rust_report and rust_report.get("passed", False))
    min_det_j = float(rust_report.get("min_det_j", 0.0)) if rust_report else 0.0
    all_simple = bool(rust_report.get("all_boundaries_simple", False)) if rust_report else False
    validator_name = (
        rust_report.get("validator", "macrodoc-validate-mesh") if rust_report else "missing"
    )
    return {
        "model": "UVDoc-Crease-65x45",
        "precision": cfg.precision,
        "cloud_gates": cfg.cloud_gates,
        "onnx_path": str(onnx_path),
        "size_bytes": size_bytes,
        "size_limit_bytes": size_limit,
        "ort_level3_mean_ms": round(mean_ms, 3),
        "ort_level3_p95_ms": round(p95_ms, 3),
        "provider_latency": provider_bench,
        "val_count": len(val_paths),
        "raw_uv_epe_px": round(mean_epe, 3),
        "raw_crease_f1": round(mean_f1, 4),
        "finite_outputs": True,
        "contract_ok": contract_ok,
        "rust_arap_report": {
            "validator": validator_name,
            "passed": rust_passed,
            "min_det_j": round(min_det_j, 4),
            "all_boundaries_simple": all_simple,
            "mean_epe_px": rust_report.get("mean_epe_px") if rust_report else None,
            "mean_crease_f1": rust_report.get("mean_crease_f1") if rust_report else None,
        },
        "size_ok": size_bytes <= size_limit,
        "latency_ok": mean_ms <= float(UVDOC_CONTRACT["max_ort_level3_ms"]),
        "mesh_ok": rust_passed and min_det_j >= 0.15 and all_simple,
        "accuracy_ok": (
            mean_epe <= float(gates["uv_endpoint_err_px_max"])
            and mean_f1 >= float(gates["c0_crease_hinge_f1_min"])
        ),
    }


def evaluate_uvdoc_val_probe(
    model: nn.Module,
    val_paths: Sequence[pathlib.Path | ShardRef],
    device: torch.device,
    max_val: int = 128,
    *,
    label_override: LabelOverrideStore | None = None,
    use_channels_last: bool = False,
    use_amp: bool = False,
) -> dict[str, float]:
    torch, _, _, _, _ = require_torch_uvdoc()
    if not val_paths:
        return {"val_epe_px": 0.0, "val_crease_f1": 1.0, "val_min_det_j": 1.0}
    step = max(1, len(val_paths) // max_val)
    subset = val_paths[::step][:max_val]
    reader = ShardReader(max_open_fds=128, label_override=label_override)
    epe_px_list: list[float] = []
    f1_list: list[float] = []
    min_dj = float("inf")
    raw_model = getattr(model, "_orig_mod", model)
    raw_model.eval()
    eval_bs = 16 if device.type == "cuda" else 4
    try:
        with torch.inference_mode():
            for b0 in range(0, len(subset), eval_bs):
                batch_items = [
                    load_shard_item(entry, reader, label_override=label_override)
                    for entry in subset[b0 : b0 + eval_bs]
                ]
                xb_np = np.stack([it["rgb"] for it in batch_items], axis=0)
                xb = torch.from_numpy(xb_np).to(device, non_blocking=True)
                if use_channels_last:
                    xb = xb.to(memory_format=torch.channels_last)
                ctx = (
                    torch.amp.autocast("cuda", dtype=torch.bfloat16)
                    if use_amp
                    else contextlib.nullcontext()
                )
                with ctx:
                    _, g0_t, c_t = raw_model(xb)
                dj = float(compute_torch_det_j(g0_t.float()).min().item())
                min_dj = min(min_dj, dj)
                g0_np = g0_t.float().cpu().numpy()
                c_np = c_t.float().cpu().numpy()
                for i, item in enumerate(batch_items):
                    du = (g0_np[i, 0] - item["g0_uv"][0]) * 0.5 * 512.0
                    dv = (g0_np[i, 1] - item["g0_uv"][1]) * 0.5 * 736.0
                    epe_px_list.append(float(np.mean(np.hypot(du, dv))))
                    f1_list.append(compute_crease_f1(c_np[i], item["c_crease"]))
    finally:
        reader.close()
    return {
        "val_epe_px": round(float(np.mean(epe_px_list)), 3),
        "val_crease_f1": round(float(np.mean(f1_list)), 4),
        "val_min_det_j": round(min_dj if min_dj != float("inf") else 1.0, 4),
    }


def infer_uvdoc_onnx_precision(
    onnx_path: pathlib.Path, saved_prec: object, force_fp16_pivot: bool
) -> str:
    if isinstance(saved_prec, str) and saved_prec in ("int8", "fp16"):
        return saved_prec
    if force_fp16_pivot:
        return "fp16"
    try:
        m = onnx.load(str(onnx_path), load_external_data=False)
        if any(init.data_type == TensorProto.FLOAT16 for init in m.graph.initializer):
            return "fp16"
    except (OSError, ValueError, RuntimeError) as exc:
        print(
            f"[UVDoc-65x45] WARN: could not inspect ONNX precision for {onnx_path}: {exc}",
            flush=True,
        )
    return "int8"


def _uvdoc_precision_summary(onnx_path: pathlib.Path, rep: dict[str, Any]) -> dict[str, Any]:
    return {
        "onnx_path": str(onnx_path),
        "size_bytes": rep["size_bytes"],
        "raw_uv_epe_px": rep["raw_uv_epe_px"],
        "raw_crease_f1": rep["raw_crease_f1"],
        "min_det_j": rep["rust_arap_report"]["min_det_j"],
        "provider_latency": rep.get("provider_latency"),
    }


def _export_uvdoc_fp16_candidate(
    ctx: UVDocRunCtx,
    fp32_tmp: pathlib.Path,
    int8_report: dict[str, Any],
    precision_comparison: dict[str, Any],
) -> dict[str, Any]:
    out_onnx = ctx.cfg.out_onnx
    print(
        f"[UVDoc-65x45] Exporting FP16 ONNX (<= 15,000,000 B; mode={ctx.effective_export_precision})...",
        flush=True,
    )
    eval_fp16 = UVDocEvalConfig(
        precision="fp16",
        cloud_gates=ctx.cfg.cloud_gates,
        allow_python_mesh_fallback=ctx.cfg.allow_python_mesh_fallback,
        label_override=ctx.label_override,
    )
    if ctx.effective_export_precision == "both":
        fp16_sibling = out_onnx.with_name(f"{out_onnx.stem}_fp16.onnx")
        convert_fp32_to_fp16_io32(fp32_tmp, fp16_sibling)
        fp16_rep = evaluate_onnx(fp16_sibling, ctx.val_paths, eval_fp16)
        precision_comparison["fp16"] = _uvdoc_precision_summary(fp16_sibling, fp16_rep)
        if (
            (not ctx.cfg.smoke)
            and (not int8_report["accuracy_ok"] or not int8_report["mesh_ok"])
            and fp16_rep["size_ok"]
            and fp16_rep["accuracy_ok"]
            and fp16_rep["mesh_ok"]
        ):
            int8_sibling = out_onnx.with_name(f"{out_onnx.stem}_int8.onnx")
            shutil.copy2(out_onnx, int8_sibling)
            precision_comparison["int8"]["onnx_path"] = str(int8_sibling)
            shutil.copy2(fp16_sibling, out_onnx)
            fp16_rep["onnx_path"] = str(out_onnx)
            fp16_rep["pivoted_from_int8"] = True
            return fp16_rep
        return int8_report

    fp16_path = out_onnx.with_name(f".{out_onnx.stem}.fp16.tmp.{os.getpid()}.onnx")
    convert_fp32_to_fp16_io32(fp32_tmp, fp16_path)
    fp16_rep = evaluate_onnx(fp16_path, ctx.val_paths, eval_fp16)
    precision_comparison["fp16"] = _uvdoc_precision_summary(out_onnx, fp16_rep)
    if (
        fp16_rep["size_ok"]
        and (
            ctx.cfg.skip_latency_gate
            or (ctx.cfg.smoke and not ctx.cfg.cloud_gates)
            or fp16_rep["latency_ok"]
        )
        and (fp16_rep["accuracy_ok"] and fp16_rep["mesh_ok"])
    ):
        fp16_path.replace(out_onnx)
        fp16_rep["onnx_path"] = str(out_onnx)
        fp16_rep["pivoted_from_int8"] = True
        return fp16_rep
    fp16_path.unlink(missing_ok=True)
    return int8_report


def export_and_evaluate_uvdoc(
    ctx: UVDocRunCtx,
    model: nn.Module,
    param_count: int,
    qat_act_ranges: dict[str, float] | None,
) -> dict[str, Any]:
    out_onnx = ctx.cfg.out_onnx
    out_onnx.parent.mkdir(parents=True, exist_ok=True)
    fp32_tmp = out_onnx.with_name(f".{out_onnx.stem}.fp32.tmp.{os.getpid()}.onnx")
    export_fp32_onnx(model, fp32_tmp)

    calib_reader = ShardReader(label_override=ctx.label_override)
    try:
        calib_step = max(1, len(ctx.train_paths) // 64)
        calib = [
            load_shard_item(p, calib_reader, label_override=ctx.label_override)["rgb"]
            for p in ctx.train_paths[::calib_step][:64]
        ]
    finally:
        calib_reader.close()

    precision_comparison: dict[str, Any] = {}
    try:
        if ctx.effective_export_precision == "fp16":
            convert_fp32_to_fp16_io32(fp32_tmp, out_onnx)
            report = evaluate_onnx(
                out_onnx,
                ctx.val_paths,
                UVDocEvalConfig(
                    precision="fp16",
                    cloud_gates=ctx.cfg.cloud_gates,
                    allow_python_mesh_fallback=ctx.cfg.allow_python_mesh_fallback,
                    label_override=ctx.label_override,
                ),
            )
            precision_comparison["fp16"] = _uvdoc_precision_summary(out_onnx, report)
        else:
            quantize_to_qdq_int8(fp32_tmp, calib, out_onnx, qat_act_abs_max=qat_act_ranges)
            report = evaluate_onnx(
                out_onnx,
                ctx.val_paths,
                UVDocEvalConfig(
                    precision="int8",
                    cloud_gates=ctx.cfg.cloud_gates,
                    allow_python_mesh_fallback=ctx.cfg.allow_python_mesh_fallback,
                    label_override=ctx.label_override,
                ),
            )
            precision_comparison["int8"] = _uvdoc_precision_summary(out_onnx, report)
            want_fp16 = ctx.effective_export_precision == "both" or (
                ctx.effective_export_precision == "auto"
                and not ctx.cfg.smoke
                and (not report["accuracy_ok"] or not report["mesh_ok"])
            )
            if want_fp16:
                report = _export_uvdoc_fp16_candidate(ctx, fp32_tmp, report, precision_comparison)
    finally:
        fp32_tmp.unlink(missing_ok=True)

    report["mode"] = "smoke" if ctx.cfg.smoke else "full"
    report["device"] = ctx.device.type
    report["epochs"] = ctx.epochs
    report["param_count"] = param_count
    report["distill_teacher"] = ctx.cfg.distill_teacher
    report["qat"] = ctx.cfg.qat
    report["export_precision"] = ctx.effective_export_precision
    report["arch_version"] = ctx.cfg_sig["arch_version"]
    if precision_comparison:
        report["precision_comparison"] = precision_comparison
    if ctx.ckpt_path is not None:
        gates_ok, gate_reasons = evaluate_model_gates(
            "uvdoc",
            report,
            smoke=ctx.cfg.smoke,
            cloud_gates=ctx.cfg.cloud_gates,
            enforce_latency_gate=False,
        )
        if gates_ok:
            ctx.ckpt_seq += 1
            save_torch_ckpt(
                ctx.ckpt_path,
                {
                    "config": ctx.cfg_sig,
                    "stage": "done",
                    "epoch": ctx.epochs,
                    "ckpt_seq": ctx.ckpt_seq,
                    "precision": report["precision"],
                    "param_count": param_count,
                    "student_state": {k: v.detach().cpu() for k, v in model.state_dict().items()},
                },
            )
            ctx.emit_hb(
                "done",
                ctx.epochs,
                ctx.epochs,
                0.0,
                val_probe={
                    "raw_uv_epe_px": report["raw_uv_epe_px"],
                    "raw_crease_f1": report["raw_crease_f1"],
                },
            )
        else:
            print(
                f"[UVDoc-65x45] WARN: model gates failed ({'; '.join(gate_reasons)}); "
                "NOT marking checkpoint stage='done'.",
                flush=True,
            )
    return report


def write_validation_report(out_onnx: pathlib.Path, uvdoc_report: dict[str, Any]) -> pathlib.Path:
    report_path = out_onnx.parent / "validation_report.json"
    existing: dict[str, Any] = {}
    if report_path.is_file():
        try:
            existing = json.loads(report_path.read_text(encoding="utf-8"))
        except (OSError, json.JSONDecodeError) as exc:
            print(
                f"[UVDoc-65x45] WARN: resetting unreadable validation report {report_path}: {exc}",
                flush=True,
            )
            existing = {}
    existing["schema_version"] = 1
    existing["uvdoc_crease_65x45"] = uvdoc_report
    atomic_write_json(report_path, existing)
    return report_path
