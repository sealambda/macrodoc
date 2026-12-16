#!/usr/bin/env python3
# SPDX-License-Identifier: MPL-2.0
"""Real-Photo Holdout A/B Evaluator (100 dev / 100 untouched test) for Wave-B1 vs Wave-B2 ONNX models.

Enforces strict stratified split hygiene (disjoint sample_id, photo_path, sheet_id, capture_session_id
across `dev` and untouched `test`), evaluates DocSeg (3-ch RGB or 4-ch YCbCr+HP auto-detected) and
UVDoc (projective det J_G / det J_H >= 0.15, boundary injectivity, EPE, crease F1, flatbed dewarp),
and benchmarks ORT CPU vs CoreML and INT8 vs FP16 latencies side-by-side.
"""

from __future__ import annotations

import argparse
import json
import sys
import tempfile
from collections.abc import Callable
from pathlib import Path
from typing import Any

import numpy as np
import onnx
from onnx import TensorProto

from macrodoc_dev.cleanroom.core.ml_pipeline_common import atomic_write_json
from macrodoc_dev.cleanroom.core.origami_sensor_ops import (
    check_boundary_injectivity,
    compute_min_mesh_det_j,
)
from macrodoc_dev.cleanroom.train.ml_ort_utils import benchmark_ort_providers
from macrodoc_dev.cleanroom.train.train_docseg_320 import extract_projective_quad_corners
from macrodoc_dev.cleanroom.train.train_uvdoc_crease_65x45 import (
    invoke_rust_validate_mesh,
    python_fallback_validate_mesh,
)
from macrodoc_dev.verify.holdout_metrics import (
    DocsegHoldoutAccum,
    UvdocHoldoutAccum,
    format_ab_comparison,
    load_photo_rgb_u8,
    prepare_photo_inputs,
    rasterize_quad_mask,
    score_docseg_sample,
    score_uvdoc_sample,
    validate_holdout_manifest,
)

try:
    import onnxruntime as _ort
except ImportError:
    _ort = None


def _require_ort():
    if _ort is None:
        raise RuntimeError(
            "onnxruntime is required for holdout evaluation; run via .direnv/ml-venv"
        )
    return _ort


def _infer_precision_tag(onnx_path: Path) -> str:
    stem = onnx_path.stem.lower()
    if stem.endswith("_fp16"):
        return "fp16"
    if stem.endswith("_int8"):
        return "int8"
    try:
        m = onnx.load(str(onnx_path), load_external_data=False)
        if any(init.data_type == TensorProto.FLOAT16 for init in m.graph.initializer):
            return "fp16"
    except (OSError, ValueError, RuntimeError) as exc:
        print(
            f"[holdout] WARN: failed to inspect precision for {onnx_path.name}: {exc}",
            file=sys.stderr,
        )
    return "int8"


def _discover_arm_models(
    arm_dir: Path | None,
    explicit_docseg: Path | None,
    explicit_uvdoc: Path | None,
) -> dict[str, Any]:
    docseg_main = explicit_docseg or (arm_dir / "mobilenetv4_docseg_320.onnx" if arm_dir else None)
    uvdoc_main = explicit_uvdoc or (arm_dir / "uvdoc_crease_65x45.onnx" if arm_dir else None)

    def _siblings(primary: Path | None, base_stem: str) -> list[Path]:
        cands: list[Path] = []
        if primary is not None and primary.is_file():
            cands.append(primary)
        search_dir = primary.parent if primary is not None else arm_dir
        if search_dir is not None and search_dir.is_dir():
            for suffix in (f"{base_stem}.onnx", f"{base_stem}_int8.onnx", f"{base_stem}_fp16.onnx"):
                p = search_dir / suffix
                if p.is_file() and p not in cands:
                    cands.append(p)
        return cands

    return {
        "docseg_primary": docseg_main if (docseg_main and docseg_main.is_file()) else None,
        "uvdoc_primary": uvdoc_main if (uvdoc_main and uvdoc_main.is_file()) else None,
        "docseg_variants": _siblings(docseg_main, "mobilenetv4_docseg_320"),
        "uvdoc_variants": _siblings(uvdoc_main, "uvdoc_crease_65x45"),
    }


def evaluate_docseg_on_holdout(
    onnx_path: Path,
    samples: list[dict[str, Any]],
    manifest_dir: Path,
    *,
    warmup: int = 5,
    runs: int = 25,
) -> dict[str, Any]:
    ort = _require_ort()

    opts = ort.SessionOptions()
    opts.graph_optimization_level = ort.GraphOptimizationLevel.ORT_ENABLE_ALL
    opts.intra_op_num_threads = 4
    sess = ort.InferenceSession(
        str(onnx_path), sess_options=opts, providers=["CPUExecutionProvider"]
    )
    in_meta = sess.get_inputs()[0]
    in_name = in_meta.name
    in_ch = (
        int(in_meta.shape[-1])
        if len(in_meta.shape) == 4 and isinstance(in_meta.shape[-1], int)
        else 4
    )

    acc = DocsegHoldoutAccum()
    bench_feeds: list[dict[str, np.ndarray]] = []

    for sample in samples:
        photo_rgb = load_photo_rgb_u8(manifest_dir / str(sample["photo_path"]))
        qc_raw = (
            np.asarray(sample["quad_corners_px"], dtype=np.float64)
            if sample.get("quad_corners_px") is not None
            else None
        )
        prep = prepare_photo_inputs(photo_rgb, quad_corners_px=qc_raw, docseg_channels=in_ch)
        feed = {in_name: prep["docseg_x"][None, ...].astype(np.uint8)}
        if len(bench_feeds) < 8:
            bench_feeds.append(feed)

        raw_outs = sess.run(None, feed)
        p_doc_pred = np.asarray(raw_outs[0], dtype=np.float32)
        d_edge_pred = np.asarray(raw_outs[1], dtype=np.float32)
        p_fng_pred = np.asarray(raw_outs[2], dtype=np.float32)
        for arr in (p_doc_pred, d_edge_pred, p_fng_pred):
            if not np.all(np.isfinite(arr)):
                raise RuntimeError(f"Non-finite DocSeg output on sample {sample['sample_id']}")
        score_docseg_sample(sample, manifest_dir, prep, (p_doc_pred, d_edge_pred, p_fng_pred), acc)

    latency = (
        benchmark_ort_providers(
            onnx_path, bench_feeds, warmup=warmup, runs=runs, intra_threads=4, include_coreml=True
        )
        if bench_feeds
        else {}
    )
    fng_denom = acc.finger_tp + acc.finger_fn
    return {
        "onnx_path": str(onnx_path),
        "precision": _infer_precision_tag(onnx_path),
        "input_channels": in_ch,
        "input_name": in_name,
        "size_bytes": onnx_path.stat().st_size,
        "sample_count": len(samples),
        "mean_iou": round(float(np.mean(acc.all_ious)), 4) if acc.all_ious else None,
        "white_on_white_iou": round(float(np.mean(acc.white_ious)), 4) if acc.white_ious else None,
        "corner_error_px": round(float(np.mean(acc.corner_errs)), 3) if acc.corner_errs else None,
        "p_finger_recall": round(acc.finger_tp / fng_denom, 4) if fng_denom > 0 else None,
        "iou_by_category": {
            k: round(float(np.mean(v)), 4) for k, v in sorted(acc.by_category.items())
        },
        "iou_by_surface": {
            k: round(float(np.mean(v)), 4) for k, v in sorted(acc.by_surface.items())
        },
        "provider_latency": latency,
    }


def evaluate_uvdoc_on_holdout(
    onnx_path: Path,
    samples: list[dict[str, Any]],
    manifest_dir: Path,
    *,
    warmup: int = 3,
    runs: int = 15,
    allow_python_mesh_fallback: bool = True,
) -> dict[str, Any]:
    ort = _require_ort()

    opts = ort.SessionOptions()
    opts.graph_optimization_level = ort.GraphOptimizationLevel.ORT_ENABLE_ALL
    opts.intra_op_num_threads = 4
    sess = ort.InferenceSession(
        str(onnx_path), sess_options=opts, providers=["CPUExecutionProvider"]
    )
    in_name = sess.get_inputs()[0].name

    acc = UvdocHoldoutAccum()
    bench_feeds: list[dict[str, np.ndarray]] = []

    for sample in samples:
        photo_rgb = load_photo_rgb_u8(manifest_dir / str(sample["photo_path"]))
        qc_raw = (
            np.asarray(sample["quad_corners_px"], dtype=np.float64)
            if sample.get("quad_corners_px") is not None
            else None
        )
        prep = prepare_photo_inputs(photo_rgb, quad_corners_px=qc_raw, docseg_channels=4)
        feed = {in_name: prep["uvdoc_x"][None, ...].astype(np.float32)}
        if len(bench_feeds) < 8:
            bench_feeds.append(feed)

        raw_outs = sess.run(None, feed)
        w_pred = np.asarray(raw_outs[0], dtype=np.float32)
        g0_pred = np.asarray(raw_outs[1], dtype=np.float32)
        c_pred = np.asarray(raw_outs[2], dtype=np.float32)
        for arr in (w_pred, g0_pred, c_pred):
            if not np.all(np.isfinite(arr)):
                raise RuntimeError(f"Non-finite UVDoc output on sample {sample['sample_id']}")
        score_uvdoc_sample(sample, manifest_dir, prep, (w_pred, g0_pred, c_pred), acc)

    with tempfile.TemporaryDirectory(prefix="macrodoc_real_mesh_") as td:
        mesh_rep = invoke_rust_validate_mesh(
            acc.mesh_samples, Path(td), allow_python_mesh_fallback=allow_python_mesh_fallback
        )
    if mesh_rep is None:
        mesh_rep = python_fallback_validate_mesh(acc.mesh_samples)

    latency = (
        benchmark_ort_providers(
            onnx_path, bench_feeds, warmup=warmup, runs=runs, intra_threads=4, include_coreml=True
        )
        if bench_feeds
        else {}
    )
    return {
        "onnx_path": str(onnx_path),
        "precision": _infer_precision_tag(onnx_path),
        "size_bytes": onnx_path.stat().st_size,
        "sample_count": len(samples),
        "raw_uv_epe_px": round(float(np.mean(acc.epe_px_list)), 3) if acc.epe_px_list else None,
        "raw_crease_f1": round(float(np.mean(acc.f1_list)), 4) if acc.f1_list else None,
        "dewarp_sobel_l1": (
            round(float(np.mean(acc.dewarp_sobel_list)), 4) if acc.dewarp_sobel_list else None
        ),
        "min_det_j": round(float(mesh_rep.get("min_det_j", 0.0)), 4),
        "all_boundaries_simple": bool(mesh_rep.get("all_boundaries_simple", False)),
        "mesh_passed": bool(mesh_rep.get("passed", False)),
        "mesh_pass_rate": round(
            float(mesh_rep.get("passed_count", 0))
            / max(1.0, float(mesh_rep.get("sample_count", 1))),
            4,
        ),
        "mesh_validator": str(mesh_rep.get("validator", "macrodoc-validate-mesh")),
        "provider_latency": latency,
    }


def benchmark_arm_variants(
    arm_models: dict[str, Any],
    samples: list[dict[str, Any]],
    manifest_dir: Path,
    *,
    warmup: int = 5,
    runs: int = 20,
) -> dict[str, list[dict[str, Any]]]:
    """Benchmark all discovered INT8 & FP16 ONNX variants across CPU and CoreML providers."""
    ort = _require_ort()

    photos = [load_photo_rgb_u8(manifest_dir / str(s["photo_path"])) for s in samples[:8]]
    out: dict[str, list[dict[str, Any]]] = {"docseg": [], "uvdoc": []}

    for ds_p in arm_models["docseg_variants"]:
        sess = ort.InferenceSession(str(ds_p), providers=["CPUExecutionProvider"])
        in_m = sess.get_inputs()[0]
        ch = int(in_m.shape[-1]) if len(in_m.shape) == 4 and isinstance(in_m.shape[-1], int) else 4
        feeds = [
            {in_m.name: prepare_photo_inputs(ph, docseg_channels=ch)["docseg_x"][None, ...]}
            for ph in photos
        ]
        out["docseg"].append(
            {
                "onnx_path": str(ds_p),
                "precision": _infer_precision_tag(ds_p),
                "input_channels": ch,
                "size_bytes": ds_p.stat().st_size,
                "providers": benchmark_ort_providers(
                    ds_p, feeds, warmup=warmup, runs=runs, include_coreml=True
                ),
            }
        )

    for uv_p in arm_models["uvdoc_variants"]:
        sess = ort.InferenceSession(str(uv_p), providers=["CPUExecutionProvider"])
        in_m = sess.get_inputs()[0]
        feeds = [{in_m.name: prepare_photo_inputs(ph)["uvdoc_x"][None, ...]} for ph in photos]
        out["uvdoc"].append(
            {
                "onnx_path": str(uv_p),
                "precision": _infer_precision_tag(uv_p),
                "size_bytes": uv_p.stat().st_size,
                "providers": benchmark_ort_providers(
                    uv_p,
                    feeds,
                    warmup=max(2, warmup // 2),
                    runs=max(8, runs // 2),
                    include_coreml=True,
                ),
            }
        )
    return out


def _require(condition: bool, message: str) -> None:
    if not condition:
        raise RuntimeError(message)


def _require_value_error(fn: Callable[[], object], expected_substr: str) -> None:
    try:
        fn()
    except ValueError as exc:
        if expected_substr not in str(exc):
            raise RuntimeError(
                f"Expected ValueError containing {expected_substr!r}, got {exc!r}"
            ) from exc
        return
    raise RuntimeError(f"Expected ValueError containing {expected_substr!r}, but no error raised")


def run_self_test() -> dict[str, Any]:
    """Offline self-test verifying schema enforcement, preprocessing parity, quad/homography GT, and A/B diff."""
    cats = (
        "invoice",
        "receipt",
        "dense_prose_book",
        "table_ledger",
        "barcode_qr",
        "light_ink_form",
    )
    deforms = ("flat_tilted_35deg", "single_fold", "multi_fold_crumple", "curl", "book_gutter")
    surfs = ("white_desk_or_sheet", "warm_wood", "dark_matte", "patterned_cloth")
    framings = ("centered", "off_center", "partial_edge", "margin_thumb")

    def _make_manifest(n_each: int = 100) -> dict[str, Any]:
        samples = [
            {
                "sample_id": f"{split}_{i + 1:03d}",
                "split": split,
                "sheet_id": f"HOLDOUT-SHEET-{split_i * 50 + (i % 12) + 1:03d}",
                "capture_session_id": f"session_{split}_{(i // 20) + 1:02d}",
                "category": cats[i % len(cats)],
                "photo_path": f"photos/{split}/{split}_{i + 1:03d}.jpg",
                "surface": surfs[i % len(surfs)],
                "is_white_negative": (i % 5) < 2,  # 40%
                "deformation": deforms[i % len(deforms)],
                "framing": framings[i % len(framings)],
                "quad_corners_px": [
                    [120.0, 90.0],
                    [840.0, 110.0],
                    [100.0, 620.0],
                    [860.0, 600.0],
                ],
            }
            for split_i, split in enumerate(("dev", "test"))
            for i in range(n_each)
        ]
        return {"schema_version": 1, "samples": samples}

    valid = _make_manifest(100)
    summary = validate_holdout_manifest(valid)
    _require(summary["splits"]["dev"]["count"] == 100, "Expected 100 dev samples")
    _require(summary["splits"]["test"]["count"] == 100, "Expected 100 test samples")
    _require(
        summary["splits"]["dev"]["white_on_white_fraction"] == 0.4, "Expected 0.4 white fraction"
    )

    bad_sheet = _make_manifest(100)
    bad_sheet["samples"][100]["sheet_id"] = bad_sheet["samples"][0]["sheet_id"]
    _require_value_error(lambda: validate_holdout_manifest(bad_sheet), "sheet_id")

    bad_sess = _make_manifest(100)
    bad_sess["samples"][100]["capture_session_id"] = bad_sess["samples"][0]["capture_session_id"]
    _require_value_error(lambda: validate_holdout_manifest(bad_sess), "capture_session_id")

    bad_wow = _make_manifest(100)
    for s in bad_wow["samples"][:100]:
        s["is_white_negative"] = False
    _require_value_error(lambda: validate_holdout_manifest(bad_wow), "white_on_white")

    # Verify preprocessing parity (both 4-ch YCbCr+HP and 3-ch RGB) + quad rasterize + projective GT
    rng = np.random.default_rng(20261215)
    synth_land = rng.integers(0, 256, size=(720, 960, 3), dtype=np.uint8)
    qc = np.array([[140.0, 90.0], [820.0, 120.0], [110.0, 630.0], [840.0, 600.0]], dtype=np.float64)
    p4 = prepare_photo_inputs(synth_land, quad_corners_px=qc, docseg_channels=4)
    p3 = prepare_photo_inputs(synth_land, quad_corners_px=qc, docseg_channels=3)
    _require(p4["docseg_x"].shape == (240, 320, 4), "Expected 4-ch docseg shape")
    _require(p4["docseg_x"].dtype == np.uint8, "Expected uint8 docseg_x")
    _require(p3["docseg_x"].shape == (240, 320, 3), "Expected 3-ch docseg shape")
    _require(p3["docseg_x"].dtype == np.uint8, "Expected uint8 3-ch docseg_x")
    _require(p4["uvdoc_x"].shape == (3, 736, 512), "Expected uvdoc_x shape")
    _require(p4["uvdoc_x"].dtype == np.float32, "Expected float32 uvdoc_x")
    _require(p4["gt_planar_g0_uv"] is not None, "Expected non-None planar g0_uv")
    det_gt = compute_min_mesh_det_j(p4["gt_planar_g0_uv"])
    _require(abs(det_gt - 1.0) < 1e-3, f"Expected projective planar GT det_j=1.0, got {det_gt}")
    _require(check_boundary_injectivity(p4["gt_planar_g0_uv"]), "Expected simple boundary")

    gt_c320 = p4["gt_corners_320"]
    _require(gt_c320 is not None, "Expected non-None gt_corners_320")
    mask = rasterize_quad_mask(gt_c320)
    ext_c320 = extract_projective_quad_corners(mask)
    _require(ext_c320 is not None, "Expected non-None extracted corners")
    c_err = float(np.mean(np.linalg.norm(ext_c320 - gt_c320, axis=-1)))
    _require(c_err < 2.0, f"Quad rasterize->extract corner error too high: {c_err:.3f} px")

    arm_a_mock = {
        "docseg": {
            "mean_iou": 0.961,
            "white_on_white_iou": 0.940,
            "corner_error_px": 2.9,
            "provider_latency": {"cpu": {"mean_ms": 4.2}},
        },
        "uvdoc": {
            "raw_uv_epe_px": 2.4,
            "raw_crease_f1": 0.88,
            "min_det_j": 0.12,
            "mesh_pass_rate": 0.94,
            "provider_latency": {"cpu": {"mean_ms": 18.0}},
        },
    }
    arm_b_mock = {
        "docseg": {
            "mean_iou": 0.986,
            "white_on_white_iou": 0.981,
            "corner_error_px": 1.6,
            "provider_latency": {"cpu": {"mean_ms": 4.1}},
        },
        "uvdoc": {
            "raw_uv_epe_px": 1.2,
            "raw_crease_f1": 0.93,
            "min_det_j": 0.24,
            "mesh_pass_rate": 1.0,
            "provider_latency": {"cpu": {"mean_ms": 17.5}},
        },
    }
    comp, table = format_ab_comparison("wave_b1", arm_a_mock, "wave_b2", arm_b_mock)
    _require(len(comp["metrics"]) >= 8, "Expected >= 8 A/B metrics")
    _require(all(m["winner"] == "wave_b2" for m in comp["metrics"]), "Expected wave_b2 to win mock")
    _require("wave_b2" in table, "Expected wave_b2 in formatted table")

    return {
        "self_test_passed": True,
        "manifest_summary": summary,
        "quad_roundtrip_corner_err_px": round(c_err, 3),
        "planar_gt_det_j": round(det_gt, 4),
    }


def _parse_holdout_args() -> argparse.Namespace:
    parser = argparse.ArgumentParser(
        description="Real-Photo Holdout (100 dev / 100 test) A/B Evaluator"
    )
    parser.add_argument(
        "--manifest", type=Path, default=None, help="Path to real_holdout_manifest.json"
    )
    parser.add_argument("--split", choices=("dev", "test", "both"), default="dev")
    parser.add_argument(
        "--confirm-untouched-test",
        action="store_true",
        help="Explicit lock-release required to evaluate the untouched `test` split",
    )
    parser.add_argument(
        "--allow-small-manifest",
        action="store_true",
        help="Allow pilot manifests < 80 samples/split",
    )
    parser.add_argument("--validate-manifest-only", action="store_true")
    parser.add_argument(
        "--self-test", action="store_true", help="Run offline pure-NumPy/PIL self-tests"
    )

    parser.add_argument("--arm-a-name", type=str, default="wave_b1")
    parser.add_argument("--arm-a-dir", type=Path, default=None)
    parser.add_argument("--arm-a-docseg", type=Path, default=None)
    parser.add_argument("--arm-a-uvdoc", type=Path, default=None)

    parser.add_argument("--arm-b-name", type=str, default="wave_b2")
    parser.add_argument("--arm-b-dir", type=Path, default=None)
    parser.add_argument("--arm-b-docseg", type=Path, default=None)
    parser.add_argument("--arm-b-uvdoc", type=Path, default=None)

    parser.add_argument("--warmup", type=int, default=5)
    parser.add_argument("--runs", type=int, default=20)
    parser.add_argument("--out-json", type=Path, default=None)
    return parser.parse_args()


def main() -> int:
    args = _parse_holdout_args()

    if args.self_test:
        res = run_self_test()
        print(json.dumps(res, indent=2))
        return 0

    if args.manifest is None:
        raise SystemExit("FAIL: --manifest is required (or pass --self-test)")

    manifest_path = args.manifest.resolve()
    manifest_dir = manifest_path.parent
    manifest = json.loads(manifest_path.read_text(encoding="utf-8"))
    summary = validate_holdout_manifest(
        manifest,
        allow_small_manifest=args.allow_small_manifest,
        manifest_dir=manifest_dir,
        check_files_exist=not args.validate_manifest_only,
    )
    if args.validate_manifest_only:
        print(json.dumps({"manifest_valid": True, **summary}, indent=2))
        return 0

    if args.split in ("test", "both") and not args.confirm_untouched_test:
        raise SystemExit(
            "FAIL: refusing to evaluate untouched `test` split without --confirm-untouched-test "
            "(iterate on --split dev first; touch `test` only once for final Wave-B1 vs Wave-B2 lock)."
        )

    selected_samples = [
        s for s in manifest["samples"] if args.split == "both" or str(s["split"]) == args.split
    ]
    if not selected_samples:
        raise SystemExit(f"FAIL: no samples matched --split {args.split}")

    arm_a_models = _discover_arm_models(args.arm_a_dir, args.arm_a_docseg, args.arm_a_uvdoc)
    arm_b_models = _discover_arm_models(args.arm_b_dir, args.arm_b_docseg, args.arm_b_uvdoc)
    has_a = bool(arm_a_models["docseg_primary"] or arm_a_models["uvdoc_primary"])
    has_b = bool(arm_b_models["docseg_primary"] or arm_b_models["uvdoc_primary"])
    if not has_a and not has_b:
        raise SystemExit(
            "FAIL: provide at least one model directory (--arm-a-dir / --arm-b-dir) or explicit .onnx path"
        )

    def _eval_arm(models: dict[str, Any]) -> dict[str, Any]:
        res: dict[str, Any] = {}
        if models["docseg_primary"] is not None:
            res["docseg"] = evaluate_docseg_on_holdout(
                models["docseg_primary"],
                selected_samples,
                manifest_dir,
                warmup=args.warmup,
                runs=args.runs,
            )
        if models["uvdoc_primary"] is not None:
            res["uvdoc"] = evaluate_uvdoc_on_holdout(
                models["uvdoc_primary"],
                selected_samples,
                manifest_dir,
                warmup=max(2, args.warmup // 2),
                runs=max(8, args.runs // 2),
            )
        res["precision_provider_matrix"] = benchmark_arm_variants(
            models, selected_samples, manifest_dir, warmup=args.warmup, runs=args.runs
        )
        return res

    report: dict[str, Any] = {
        "schema_version": 1,
        "manifest": str(manifest_path),
        "split_evaluated": args.split,
        "evaluated_sample_count": len(selected_samples),
        "manifest_summary": summary,
        "arms": {},
    }
    if has_a:
        report["arms"][args.arm_a_name] = _eval_arm(arm_a_models)
    if has_b:
        report["arms"][args.arm_b_name] = _eval_arm(arm_b_models)

    if has_a and has_b:
        comp, table = format_ab_comparison(
            args.arm_a_name,
            report["arms"][args.arm_a_name],
            args.arm_b_name,
            report["arms"][args.arm_b_name],
        )
        report["ab_comparison"] = comp
        print("\n=== Real-Photo Holdout A/B Comparison ===")
        print(table)
        print()

    if args.out_json is not None:
        atomic_write_json(args.out_json, report)
        print(f"Report written -> {args.out_json}")
    else:
        print(json.dumps(report, indent=2))
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
