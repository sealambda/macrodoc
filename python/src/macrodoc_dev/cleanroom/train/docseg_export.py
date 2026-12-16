# SPDX-License-Identifier: MPL-2.0
"""ONNX FP32/INT8/FP16 export, projective quad extraction, and ORT validation for DocSeg-320."""

from __future__ import annotations

import contextlib
import json
import os
import pathlib
import time
from collections import deque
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
)
from macrodoc_dev.cleanroom.train.docseg_data import load_shard_item
from macrodoc_dev.cleanroom.train.docseg_model import (
    DocSegRunCtx,
    docseg_contract_for_channels,
    require_torch_model,
)
from macrodoc_dev.cleanroom.train.ml_ort_utils import (
    benchmark_ort_providers,
    convert_fp32_to_fp16_io32,
    evaluate_model_gates,
    export_torch_to_onnx_fp32,
    quantize_onnx_static_qdq,
)
from macrodoc_dev.cleanroom.train.ml_train_utils import save_torch_ckpt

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
            "onnxruntime is required for DocSeg ONNX validation; run via .direnv/ml-venv"
        )
    return _ort


def _require_ort_calib_reader():
    if _CalibrationDataReader is None:
        raise RuntimeError(
            "onnxruntime.quantization is required for DocSeg INT8 export; run via .direnv/ml-venv"
        )
    return _CalibrationDataReader


def export_fp32_onnx(
    torch_model: nn.Module, fp32_path: pathlib.Path, input_channels: int = 4
) -> None:
    torch, _, _ = require_torch_model()

    contract = docseg_contract_for_channels(input_channels)
    dummy = torch.zeros(tuple(contract["input_shape"]), dtype=torch.uint8)
    raw = getattr(torch_model, "_orig_mod", torch_model)
    raw = raw.cpu().to(memory_format=torch.contiguous_format).eval()
    export_torch_to_onnx_fp32(
        raw,
        dummy,
        fp32_path,
        input_names=[str(contract["input_name"])],
        output_names=["p_doc", "d_edge", "p_finger"],
        opset_version=19,
    )


def export_static_qdq_int8(
    torch_model: nn.Module,
    calib_inputs: list[np.ndarray],
    out_onnx: pathlib.Path,
    input_channels: int = 4,
    fp32_preexported: pathlib.Path | None = None,
    qat_act_abs_max: dict[str, float] | None = None,
) -> None:
    calib_reader_cls = _require_ort_calib_reader()
    contract = docseg_contract_for_channels(input_channels)
    in_name = str(contract["input_name"])
    out_onnx.parent.mkdir(parents=True, exist_ok=True)
    own_tmp = fp32_preexported is None
    fp32_tmp = fp32_preexported or out_onnx.with_name(
        f".{out_onnx.stem}.fp32.tmp.{os.getpid()}.onnx"
    )
    try:
        if own_tmp:
            export_fp32_onnx(torch_model, fp32_tmp, input_channels=input_channels)

        class Reader(calib_reader_cls):
            def __init__(self, samples: list[np.ndarray]) -> None:
                self._iter = iter(samples)

            def get_next(self) -> dict[str, np.ndarray] | None:
                try:
                    arr = next(self._iter)
                    return {in_name: arr[None, ...].astype(np.uint8)}
                except StopIteration:
                    return None

        quantize_onnx_static_qdq(
            fp32_tmp,
            Reader(calib_inputs[:64]),
            out_onnx,
            per_channel=True,
            qat_act_abs_max=qat_act_abs_max,
        )
    finally:
        if own_tmp:
            fp32_tmp.unlink(missing_ok=True)


def _fit_tls_line_2d(pts: list[tuple[float, float, float]]) -> tuple[float, float, float] | None:
    if len(pts) < 3:
        return None
    arr = np.asarray(pts, dtype=np.float64)
    w = arr[:, 2]
    valid = np.isfinite(arr[:, 0]) & np.isfinite(arr[:, 1]) & np.isfinite(w) & (w > 0.0)
    if np.count_nonzero(valid) < 3:
        return None
    xy = arr[valid, :2]
    w = w[valid]
    w_sum = float(np.sum(w))
    if w_sum <= 1e-9:
        return None
    mx = float(np.sum(w * xy[:, 0]) / w_sum)
    my = float(np.sum(w * xy[:, 1]) / w_sum)
    dx = xy[:, 0] - mx
    dy = xy[:, 1] - my
    cxx = float(np.sum(w * dx * dx))
    cxy = float(np.sum(w * dx * dy))
    cyy = float(np.sum(w * dy * dy))
    trace = cxx + cyy
    if trace <= 1e-12:
        return None
    diff = cxx - cyy
    disc = float(np.sqrt(diff * diff + 4.0 * cxy * cxy))
    lambda_min = 0.5 * (trace - disc)
    if abs(cxy) > 1e-12:
        if abs(cxx - lambda_min) >= abs(cyy - lambda_min):
            nx, ny = -cxy, cxx - lambda_min
        else:
            nx, ny = cyy - lambda_min, -cxy
    elif cxx <= cyy:
        nx, ny = 1.0, 0.0
    else:
        nx, ny = 0.0, 1.0
    n_len = float(np.hypot(nx, ny))
    if n_len <= 1e-12:
        return None
    nx /= n_len
    ny /= n_len
    d = -(nx * mx + ny * my)
    return (nx, ny, d)


def _intersect_lines_2d(
    l1: tuple[float, float, float], l2: tuple[float, float, float]
) -> tuple[float, float] | None:
    det = l1[0] * l2[1] - l1[1] * l2[0]
    if abs(det) <= 1e-5:
        return None
    x = (l1[1] * l2[2] - l2[1] * l1[2]) / det
    y = (l2[0] * l1[2] - l1[0] * l2[2]) / det
    if np.isfinite(x) and np.isfinite(y):
        return (float(x), float(y))
    return None


def _largest_4cc_mask(mask: np.ndarray) -> np.ndarray:
    """Keep only the largest 4-connected foreground component in a small 2D boolean mask."""
    oh, ow = mask.shape
    visited = np.zeros((oh, ow), dtype=np.bool_)
    best_comp: list[tuple[int, int]] = []
    ys, xs = np.nonzero(mask)
    for sy, sx in zip(ys.tolist(), xs.tolist(), strict=True):
        if visited[sy, sx]:
            continue
        comp: list[tuple[int, int]] = []
        q: deque[tuple[int, int]] = deque([(sy, sx)])
        visited[sy, sx] = True
        while q:
            cy, cx = q.popleft()
            comp.append((cy, cx))
            if cy > 0 and mask[cy - 1, cx] and not visited[cy - 1, cx]:
                visited[cy - 1, cx] = True
                q.append((cy - 1, cx))
            if cy + 1 < oh and mask[cy + 1, cx] and not visited[cy + 1, cx]:
                visited[cy + 1, cx] = True
                q.append((cy + 1, cx))
            if cx > 0 and mask[cy, cx - 1] and not visited[cy, cx - 1]:
                visited[cy, cx - 1] = True
                q.append((cy, cx - 1))
            if cx + 1 < ow and mask[cy, cx + 1] and not visited[cy, cx + 1]:
                visited[cy, cx + 1] = True
                q.append((cy, cx + 1))
        if len(comp) > len(best_comp):
            best_comp = comp
    out = np.zeros_like(mask, dtype=np.bool_)
    for y, x in best_comp:
        out[y, x] = True
    return out


def _initial_quad_from_boundary(
    boundary: list[tuple[float, float, float]], cx: float, cy: float
) -> list[tuple[float, float]]:
    best_q: list[tuple[float, float] | None] = [None, None, None, None]
    best_r2 = [-1.0, -1.0, -1.0, -1.0]
    for px, py, _ in boundary:
        dx = px - cx
        dy = py - cy
        r2 = dx * dx + dy * dy
        q_idx = (1 if dx >= 0.0 else 0) + (2 if dy >= 0.0 else 0)
        if r2 > best_r2[q_idx]:
            best_r2[q_idx] = r2
            best_q[q_idx] = (px, py)
    if all(pt is not None for pt in best_q):
        return [pt for pt in best_q if pt is not None]
    tl = min(boundary, key=lambda p: p[0] + p[1])
    br = max(boundary, key=lambda p: p[0] + p[1])
    tr = max(boundary, key=lambda p: p[0] - p[1])
    bl = min(boundary, key=lambda p: p[0] - p[1])
    return [(tl[0], tl[1]), (tr[0], tr[1]), (bl[0], bl[1]), (br[0], br[1])]


def _assign_boundary_to_sides(
    boundary: list[tuple[float, float, float]], init: list[tuple[float, float]]
) -> list[list[tuple[float, float, float]]]:
    segs = [
        (init[0], init[1]),
        (init[1], init[3]),
        (init[3], init[2]),
        (init[2], init[0]),
    ]
    side_pts: list[list[tuple[float, float, float]]] = [[], [], [], []]
    for px, py, w in boundary:
        best_side, best_dist, best_t, best_len = -1, float("inf"), 0.0, 0.0
        for s_idx, (a, b) in enumerate(segs):
            vx, vy = b[0] - a[0], b[1] - a[1]
            len2 = vx * vx + vy * vy
            if len2 <= 4.0:
                continue
            t = ((px - a[0]) * vx + (py - a[1]) * vy) / len2
            t_c = min(1.0, max(0.0, t))
            d = float(np.hypot(px - (a[0] + t_c * vx), py - (a[1] + t_c * vy)))
            if d < best_dist:
                best_dist, best_side, best_t, best_len = d, s_idx, t, float(np.sqrt(len2))
        if best_side >= 0 and (0.10 <= best_t <= 0.90) and best_dist <= max(6.0, 0.08 * best_len):
            side_pts[best_side].append((px, py, w))
    return side_pts


def _refine_quad_with_tls(
    side_pts: list[list[tuple[float, float, float]]],
    init: list[tuple[float, float]],
    center: tuple[float, float],
    shape: tuple[int, int],
) -> list[tuple[float, float]] | None:
    cx, cy = center
    oh, ow = shape
    raw_lines = [_fit_tls_line_2d(pts) for pts in side_pts]
    valid_lines = [ln for ln in raw_lines if ln is not None]
    if len(valid_lines) != 4:
        return None
    max_rms = max(
        float(np.sqrt(np.mean([(ln[0] * x + ln[1] * y + ln[2]) ** 2 for x, y, _ in pts])))
        for ln, pts in zip(valid_lines, side_pts, strict=True)
    )
    if max_rms > 0.50:
        return None
    shifted: list[tuple[float, float, float]] = []
    for nx, ny, dist in valid_lines:
        sign = -1.0 if (nx * cx + ny * cy + dist) < 0.0 else 1.0
        shifted.append((sign * nx, sign * ny, sign * dist + 0.50))
    l_top, l_right, l_bot, l_left = shifted
    tl_p = _intersect_lines_2d(l_top, l_left)
    tr_p = _intersect_lines_2d(l_top, l_right)
    bl_p = _intersect_lines_2d(l_bot, l_left)
    br_p = _intersect_lines_2d(l_bot, l_right)
    if not (tl_p and tr_p and bl_p and br_p):
        return None
    cands = [tl_p, tr_p, bl_p, br_p]
    in_bounds = all(-0.1 * ow <= p[0] <= 1.1 * ow and -0.1 * oh <= p[1] <= 1.1 * oh for p in cands)
    area2 = (
        (tr_p[0] - tl_p[0]) * (br_p[1] - tl_p[1]) - (tr_p[1] - tl_p[1]) * (br_p[0] - tl_p[0])
    ) + ((br_p[0] - tl_p[0]) * (bl_p[1] - tl_p[1]) - (br_p[1] - tl_p[1]) * (bl_p[0] - tl_p[0]))
    max_shift_px = max(
        float(np.hypot((c[0] - o[0]) * (320.0 / float(ow)), (c[1] - o[1]) * (240.0 / float(oh))))
        for c, o in zip(cands, init, strict=True)
    )
    if in_bounds and area2 > 0.05 * float(ow * oh) and max_shift_px <= 4.5:
        return cands
    return None


def _push_corners_outward(
    init: list[tuple[float, float]], cx: float, cy: float
) -> list[tuple[float, float]]:
    pushed: list[tuple[float, float]] = []
    for px, py in init:
        dx, dy = px - cx, py - cy
        rn = float(np.hypot(dx, dy))
        if rn > 1e-6:
            pushed.append((px + 0.60 * dx / rn, py + 0.60 * dy / rn))
        else:
            pushed.append((px, py))
    return pushed


def extract_projective_quad_corners(
    p_doc_120x160: np.ndarray, d_edge_120x160: np.ndarray | None = None
) -> np.ndarray | None:
    """Extracts ordered [TL, TR, BL, BR] projective corners in 320x240 pixel space (matches frame_plane.rs)."""
    oh, ow = p_doc_120x160.shape
    raw_mask = np.isfinite(p_doc_120x160) & (p_doc_120x160 >= 0.5)
    if oh < 8 or ow < 8 or int(np.count_nonzero(raw_mask)) == 0:
        return None
    mask = _largest_4cc_mask(raw_mask)
    if int(np.count_nonzero(mask)) / float(oh * ow) < 0.05:
        return None
    ys, xs = np.nonzero(mask)
    if int(xs.max()) <= int(xs.min()) + 4 or int(ys.max()) <= int(ys.min()) + 4:
        return None

    cx = float(np.mean(xs.astype(np.float64) + 0.5))
    cy = float(np.mean(ys.astype(np.float64) + 0.5))
    padded = np.pad(mask, 1, mode="constant", constant_values=False)
    border = mask & (
        (~padded[:-2, 1:-1]) | (~padded[2:, 1:-1]) | (~padded[1:-1, :-2]) | (~padded[1:-1, 2:])
    )
    bys, bxs = np.nonzero(border)
    if len(bys) < 12:
        return None

    has_edge_sdf = (
        d_edge_120x160 is not None
        and d_edge_120x160.shape == (oh, ow)
        and bool(np.any(np.isfinite(d_edge_120x160) & (np.abs(d_edge_120x160) > 1e-4)))
    )
    boundary: list[tuple[float, float, float]] = []
    for by, bx in zip(bys.tolist(), bxs.tolist(), strict=True):
        w = 1.0
        if has_edge_sdf and d_edge_120x160 is not None and np.isfinite(d_edge_120x160[by, bx]):
            w = 1.0 / (1.0 + 40.0 * abs(float(d_edge_120x160[by, bx])))
        boundary.append((float(bx) + 0.5, float(by) + 0.5, w))

    init = _initial_quad_from_boundary(boundary, cx, cy)
    side_pts = _assign_boundary_to_sides(boundary, init)
    refined = _refine_quad_with_tls(side_pts, init, (cx, cy), (oh, ow))
    final_pts = refined if refined is not None else _push_corners_outward(init, cx, cy)

    out = np.asarray(final_pts, dtype=np.float32)
    out[:, 0] = np.clip(out[:, 0] / float(ow), 0.0, 1.0) * 320.0
    out[:, 1] = np.clip(out[:, 1] / float(oh), 0.0, 1.0) * 240.0
    if (out[:, 0].max() - out[:, 0].min()) < 320.0 * 0.20 or (
        out[:, 1].max() - out[:, 1].min()
    ) < 240.0 * 0.20:
        return None
    return out


def _infer_docseg_onnx_precision(
    onnx_path: pathlib.Path, explicit_precision: str | None = None
) -> str:
    if explicit_precision in ("int8", "fp16"):
        return explicit_precision
    try:
        m = onnx.load(str(onnx_path), load_external_data=False)
        if any(init.data_type == TensorProto.FLOAT16 for init in m.graph.initializer):
            return "fp16"
    except (OSError, ValueError, RuntimeError) as exc:
        print(
            f"[DocSeg-320] WARN: could not inspect ONNX precision for {onnx_path}: {exc}",
            flush=True,
        )
    return "int8"


@dataclass(frozen=True)
class DocSegEvalConfig:
    warmup: int = 5
    runs: int = 30
    cloud_gates: bool = False
    label_override: LabelOverrideStore | None = None
    input_channels: int | None = None
    precision: str | None = None


class _OrtSessionLike(Protocol):
    def run(
        self, output_names: list[str] | None, input_feed: dict[str, np.ndarray]
    ) -> Sequence[Any]: ...


def _benchmark_docseg_latency(
    onnx_path: pathlib.Path,
    sess: _OrtSessionLike,
    in_name: str,
    bench_xs: list[np.ndarray],
    *,
    warmup: int,
    runs: int,
) -> tuple[float, float, dict[str, dict[str, Any]]]:
    provider_bench = benchmark_ort_providers(
        onnx_path,
        [{in_name: x} for x in bench_xs],
        warmup=warmup,
        runs=runs,
        intra_threads=4,
        include_coreml=True,
    )
    cpu_bench = provider_bench.get("cpu", {})
    if cpu_bench.get("available"):
        return float(cpu_bench["mean_ms"]), float(cpu_bench["p95_ms"]), provider_bench
    sample_x = bench_xs[0]
    for _ in range(warmup):
        sess.run(None, {in_name: sample_x})
    latencies_ms: list[float] = []
    for i in range(runs):
        inp = bench_xs[i % len(bench_xs)]
        t0 = time.perf_counter()
        sess.run(None, {in_name: inp})
        latencies_ms.append((time.perf_counter() - t0) * 1000.0)
    return float(np.mean(latencies_ms)), float(np.percentile(latencies_ms, 95)), provider_bench


def score_docseg_prediction(
    item: dict[str, Any],
    p_doc_2d: np.ndarray,
    d_edge_2d: np.ndarray,
    p_fng_2d: np.ndarray,
) -> tuple[float, float, float, float | None]:
    pred_mask = p_doc_2d >= 0.5
    gt_mask = item["p_doc"] >= 0.5
    inter = float(np.logical_and(pred_mask, gt_mask).sum())
    union = float(np.logical_or(pred_mask, gt_mask).sum())
    iou = inter / union if union > 0 else 1.0

    tp, fn = 0.0, 0.0
    gt_fng = item["p_finger"] >= 0.5
    if np.any(gt_fng):
        pred_fng = p_fng_2d >= 0.5
        tp = float(np.logical_and(pred_fng, gt_fng).sum())
        fn = float(np.logical_and(~pred_fng, gt_fng).sum())

    gt_corners = item.get("quad_corners_320")
    if gt_corners is None or not np.all(np.isfinite(gt_corners)):
        gt_d_edge0 = item["d_edge"][0] if item["d_edge"].ndim == 3 else None
        gt_corners = extract_projective_quad_corners(item["p_doc"], gt_d_edge0)
    pr_corners = extract_projective_quad_corners(p_doc_2d, d_edge_2d)
    corner_err: float | None = None
    if gt_corners is not None and pr_corners is not None:
        corner_err = float(np.mean(np.linalg.norm(pr_corners - gt_corners, axis=-1)))
    elif gt_corners is not None or np.any(gt_mask):
        corner_err = 160.0
    return iou, tp, fn, corner_err


def measure_and_validate_onnx(
    onnx_path: pathlib.Path,
    val_items_or_paths: Sequence[pathlib.Path | ShardRef | dict[str, Any]],
    eval_cfg: DocSegEvalConfig | None = None,
) -> dict[str, Any]:
    cfg = eval_cfg or DocSegEvalConfig()
    ort = _require_ort()
    size_bytes = onnx_path.stat().st_size
    opts = ort.SessionOptions()
    opts.graph_optimization_level = ort.GraphOptimizationLevel.ORT_ENABLE_ALL
    opts.intra_op_num_threads = 4
    sess = ort.InferenceSession(
        str(onnx_path), sess_options=opts, providers=["CPUExecutionProvider"]
    )

    in_meta = sess.get_inputs()[0]
    detected_ch = (
        int(in_meta.shape[-1])
        if len(in_meta.shape) == 4 and isinstance(in_meta.shape[-1], int)
        else 4
    )
    eff_ch = (
        int(cfg.input_channels)
        if cfg.input_channels is not None
        else (detected_ch if detected_ch in (3, 4) else 4)
    )
    contract = docseg_contract_for_channels(eff_ch)
    gates = contract["cloud_gates"] if cfg.cloud_gates else contract["gates"]
    eff_precision = _infer_docseg_onnx_precision(onnx_path, cfg.precision)
    size_limit = (
        contract["max_fp16_bytes"] if eff_precision == "fp16" else contract["max_int8_bytes"]
    )

    out_metas = {o.name: list(o.shape) for o in sess.get_outputs()}
    contract_ok = (
        in_meta.name == contract["input_name"]
        and list(in_meta.shape) == contract["input_shape"]
        and out_metas == contract["outputs"]
    )

    reader = ShardReader(label_override=cfg.label_override)
    try:

        def _get_item(entry: pathlib.Path | ShardRef | dict[str, Any]) -> dict[str, Any]:
            if isinstance(entry, (pathlib.Path, ShardRef)):
                return load_shard_item(entry, reader, input_channels=eff_ch)
            return entry

        in_name = in_meta.name
        bench_xs = [
            _get_item(val_items_or_paths[i % len(val_items_or_paths)])["x"][None, ...].astype(
                np.uint8
            )
            for i in range(min(len(val_items_or_paths), 8))
        ]
        mean_ms, p95_ms, provider_bench = _benchmark_docseg_latency(
            onnx_path, sess, in_name, bench_xs, warmup=cfg.warmup, runs=cfg.runs
        )

        white_ious: list[float] = []
        all_ious: list[float] = []
        finger_tp, finger_fn = 0.0, 0.0
        corner_errs_px: list[float] = []

        for entry in val_items_or_paths:
            item = _get_item(entry)
            raw_outs = sess.run(None, {in_name: item["x"][None, ...].astype(np.uint8)})
            p_doc_pred = np.asarray(raw_outs[0], dtype=np.float32)
            d_edge_pred = np.asarray(raw_outs[1], dtype=np.float32)
            p_fng_pred = np.asarray(raw_outs[2], dtype=np.float32)
            if not (
                np.all(np.isfinite(p_doc_pred))
                and np.all(np.isfinite(d_edge_pred))
                and np.all(np.isfinite(p_fng_pred))
            ):
                raise RuntimeError("Non-finite ONNX inference output in DocSeg-320")
            iou, tp, fn, c_err = score_docseg_prediction(
                item, p_doc_pred[0, 0], d_edge_pred[0, 0], p_fng_pred[0, 0]
            )
            all_ious.append(iou)
            if item["is_white_negative"]:
                white_ious.append(iou)
            finger_tp += tp
            finger_fn += fn
            if c_err is not None:
                corner_errs_px.append(c_err)
    finally:
        reader.close()

    has_white_val = bool(white_ious)
    has_finger_val = (finger_tp + finger_fn) > 0.0
    has_corner_val = bool(corner_errs_px)
    white_iou = float(np.mean(white_ious)) if has_white_val else 0.0
    finger_recall = (finger_tp / (finger_tp + finger_fn)) if has_finger_val else 0.0
    corner_err = float(np.mean(corner_errs_px)) if has_corner_val else 160.0

    return {
        "model": "MobileNetV4-DocSeg-320",
        "precision": eff_precision,
        "input_channels": eff_ch,
        "input_name": str(contract["input_name"]),
        "cloud_gates": cfg.cloud_gates,
        "onnx_path": str(onnx_path),
        "size_bytes": size_bytes,
        "size_limit_bytes": size_limit,
        "ort_level3_mean_ms": round(mean_ms, 3),
        "ort_level3_p95_ms": round(p95_ms, 3),
        "provider_latency": provider_bench,
        "val_count": len(val_items_or_paths),
        "mean_iou": round(float(np.mean(all_ious)), 4) if all_ious else 0.0,
        "white_on_white_iou": round(white_iou, 4),
        "p_finger_recall": round(finger_recall, 4),
        "corner_error_px": round(corner_err, 3),
        "finite_outputs": True,
        "contract_ok": contract_ok,
        "size_ok": size_bytes <= size_limit,
        "latency_ok": mean_ms <= contract["max_ort_level3_ms"],
        "accuracy_ok": (
            has_white_val
            and has_finger_val
            and has_corner_val
            and white_iou >= gates["white_on_white_iou_min"]
            and finger_recall >= gates["p_finger_recall_min"]
            and corner_err <= gates["corner_err_px_max"]
        ),
    }


def evaluate_docseg_val_probe(
    model: nn.Module,
    val_paths: Sequence[pathlib.Path | ShardRef],
    device: torch.device,
    max_val: int = 128,
    *,
    label_override: LabelOverrideStore | None = None,
    use_amp: bool = False,
    input_channels: int = 4,
) -> dict[str, float]:
    torch, _, _ = require_torch_model()

    if not val_paths:
        return {"mean_iou": 0.0, "white_iou": 0.0, "finger_recall": 1.0, "corner_err_px": 0.0}
    step = max(1, len(val_paths) // max_val)
    subset = val_paths[::step][:max_val]
    reader = ShardReader(max_open_fds=128, label_override=label_override)
    all_ious: list[float] = []
    white_ious: list[float] = []
    finger_tp, finger_fn = 0.0, 0.0
    corner_errs: list[float] = []
    raw_model = getattr(model, "_orig_mod", model)
    raw_model.eval()
    eval_bs = 32 if device.type == "cuda" else 8
    try:
        with torch.inference_mode():
            for b0 in range(0, len(subset), eval_bs):
                batch_items = [
                    load_shard_item(
                        entry,
                        reader,
                        label_override=label_override,
                        input_channels=input_channels,
                    )
                    for entry in subset[b0 : b0 + eval_bs]
                ]
                xb = torch.from_numpy(np.stack([it["x"] for it in batch_items], axis=0)).to(
                    device, non_blocking=True
                )
                ctx = (
                    torch.amp.autocast("cuda", dtype=torch.bfloat16)
                    if use_amp
                    else contextlib.nullcontext()
                )
                with ctx:
                    p_doc_t, d_edge_t, p_fng_t = raw_model(xb)
                p_doc_np_b = p_doc_t[:, 0].float().cpu().numpy()
                d_edge_np_b = d_edge_t[:, 0].float().cpu().numpy()
                p_fng_np_b = p_fng_t[:, 0].float().cpu().numpy()
                for i, item in enumerate(batch_items):
                    iou, tp, fn, c_err = score_docseg_prediction(
                        item, p_doc_np_b[i], d_edge_np_b[i], p_fng_np_b[i]
                    )
                    all_ious.append(iou)
                    if item["is_white_negative"]:
                        white_ious.append(iou)
                    finger_tp += tp
                    finger_fn += fn
                    if c_err is not None:
                        corner_errs.append(c_err)
    finally:
        reader.close()
    white_iou = float(np.mean(white_ious)) if white_ious else float(np.mean(all_ious))
    finger_rec = (finger_tp / (finger_tp + finger_fn)) if (finger_tp + finger_fn) > 0 else 1.0
    return {
        "mean_iou": round(float(np.mean(all_ious)), 4),
        "white_iou": round(white_iou, 4),
        "finger_recall": round(finger_rec, 4),
        "corner_err_px": round(float(np.mean(corner_errs)) if corner_errs else 0.0, 3),
    }


def _precision_summary(onnx_path: pathlib.Path, rep: dict[str, Any]) -> dict[str, Any]:
    return {
        "onnx_path": str(onnx_path),
        "size_bytes": rep["size_bytes"],
        "mean_iou": rep["mean_iou"],
        "white_on_white_iou": rep["white_on_white_iou"],
        "corner_error_px": rep["corner_error_px"],
        "provider_latency": rep.get("provider_latency"),
    }


def export_and_evaluate_docseg(
    ctx: DocSegRunCtx, model: nn.Module, qat_act_ranges: dict[str, float] | None
) -> dict[str, Any]:
    calib_reader = ShardReader(label_override=ctx.label_override)
    try:
        calib_step = max(1, len(ctx.train_paths) // 64)
        calib = [
            load_shard_item(
                p, calib_reader, label_override=ctx.label_override, input_channels=ctx.in_ch
            )["x"]
            for p in ctx.train_paths[::calib_step][:64]
        ]
    finally:
        calib_reader.close()

    ctx.cfg.out_onnx.parent.mkdir(parents=True, exist_ok=True)
    fp32_tmp = ctx.cfg.out_onnx.with_name(f".{ctx.cfg.out_onnx.stem}.fp32.tmp.{os.getpid()}.onnx")
    export_fp32_onnx(model, fp32_tmp, input_channels=ctx.in_ch)
    precision_comparison: dict[str, Any] = {}
    try:
        if ctx.cfg.export_precision == "fp16":
            convert_fp32_to_fp16_io32(fp32_tmp, ctx.cfg.out_onnx)
            report = measure_and_validate_onnx(
                ctx.cfg.out_onnx,
                ctx.val_paths,
                DocSegEvalConfig(
                    cloud_gates=ctx.cfg.cloud_gates,
                    label_override=ctx.label_override,
                    input_channels=ctx.in_ch,
                    precision="fp16",
                ),
            )
            precision_comparison["fp16"] = _precision_summary(ctx.cfg.out_onnx, report)
        else:
            export_static_qdq_int8(
                model,
                calib,
                ctx.cfg.out_onnx,
                input_channels=ctx.in_ch,
                fp32_preexported=fp32_tmp,
                qat_act_abs_max=qat_act_ranges,
            )
            report = measure_and_validate_onnx(
                ctx.cfg.out_onnx,
                ctx.val_paths,
                DocSegEvalConfig(
                    cloud_gates=ctx.cfg.cloud_gates,
                    label_override=ctx.label_override,
                    input_channels=ctx.in_ch,
                    precision="int8",
                ),
            )
            precision_comparison["int8"] = _precision_summary(ctx.cfg.out_onnx, report)
            if ctx.cfg.export_precision == "both":
                fp16_sibling = ctx.cfg.out_onnx.with_name(f"{ctx.cfg.out_onnx.stem}_fp16.onnx")
                convert_fp32_to_fp16_io32(fp32_tmp, fp16_sibling)
                fp16_rep = measure_and_validate_onnx(
                    fp16_sibling,
                    ctx.val_paths,
                    DocSegEvalConfig(
                        cloud_gates=ctx.cfg.cloud_gates,
                        label_override=ctx.label_override,
                        input_channels=ctx.in_ch,
                        precision="fp16",
                    ),
                )
                precision_comparison["fp16"] = _precision_summary(fp16_sibling, fp16_rep)
    finally:
        fp32_tmp.unlink(missing_ok=True)

    report["mode"] = "smoke" if ctx.cfg.smoke else "full"
    report["device"] = ctx.device.type
    report["epochs"] = ctx.epochs
    report["distill_teacher"] = ctx.cfg.distill_teacher
    report["qat"] = ctx.cfg.qat
    report["export_precision"] = ctx.cfg.export_precision
    if precision_comparison:
        report["precision_comparison"] = precision_comparison
    if ctx.ckpt_path is not None:
        gates_ok, gate_reasons = evaluate_model_gates(
            "docseg",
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
                    "student_state": {k: v.detach().cpu() for k, v in model.state_dict().items()},
                },
            )
            ctx.emit_hb(
                "done",
                ctx.epochs,
                ctx.epochs,
                0.0,
                val_probe={
                    "white_iou": report["white_on_white_iou"],
                    "corner_err_px": report["corner_error_px"],
                },
            )
        else:
            print(
                f"[DocSeg-320] WARN: model gates failed ({'; '.join(gate_reasons)}); "
                "NOT marking checkpoint stage='done'.",
                flush=True,
            )
    return report


def write_validation_report(out_onnx: pathlib.Path, docseg_report: dict[str, Any]) -> pathlib.Path:
    report_path = out_onnx.parent / "validation_report.json"
    existing: dict[str, Any] = {}
    if report_path.is_file():
        try:
            existing = json.loads(report_path.read_text(encoding="utf-8"))
        except (OSError, json.JSONDecodeError) as exc:
            print(
                f"[DocSeg-320] WARN: resetting unreadable validation report {report_path}: {exc}",
                flush=True,
            )
            existing = {}
    existing["schema_version"] = 1
    existing["docseg_320"] = docseg_report
    atomic_write_json(report_path, existing)
    return report_path
