#!/usr/bin/env python3
# SPDX-License-Identifier: MPL-2.0
"""Random-init UVDoc-Crease-65x45 trainer, QDQ INT8 / FP16-pivot ONNX exporter & validator.

Input shape: static (1, 3, 736, 512) float32 RGB proxy.
Outputs (65x45): w_3d (3x65x45), g0_uv (2x65x45 in [-1, 1]), c_crease (2x65x45 C0 crease hinges).
Target budgets: <= 8,000,000 B INT8 (or automatic pivot to FP16 <= 15,000,000 B),
M5 Pro ORT Level3 mean latency <= 25.0 ms, 100% post-ARAP det(J) >= 0.15 and boundary_simple.
License: Apache-2.0 trained from random init on MacroDoc-Synth3D-CC0 (CC0-1.0).
"""

from __future__ import annotations

import argparse
import json
import pathlib
import shutil
import time
from typing import TYPE_CHECKING, Any

from macrodoc_dev.cleanroom.core.ml_pipeline_common import (
    LabelOverrideStore,
    ShardRef,
    cleanup_stale_tmps,
    repo_root,
)
from macrodoc_dev.cleanroom.train.ml_ort_utils import (
    convert_fp32_to_fp16_io32,
    evaluate_model_gates,
)
from macrodoc_dev.cleanroom.train.ml_train_utils import PackedTensorFile
from macrodoc_dev.cleanroom.train.uvdoc_data import (
    UVDOC_SHARD_KEYS,
    augment_uvdoc_gpu,
    build_uvdoc_shard_dataset,
    discover_shard_paths,
    load_shard_item,
    open_uvdoc_packed_cache,
)
from macrodoc_dev.cleanroom.train.uvdoc_export import (
    UVDocEvalConfig,
    compute_crease_f1,
    evaluate_onnx,
    evaluate_uvdoc_val_probe,
    export_and_evaluate_uvdoc,
    export_fp32_onnx,
    find_validate_mesh_bin,
    infer_uvdoc_onnx_precision,
    invoke_rust_validate_mesh,
    python_fallback_validate_mesh,
    quantize_to_qdq_int8,
    write_validation_report,
)
from macrodoc_dev.cleanroom.train.uvdoc_losses import (
    UVDocLossInputs,
    UVDocOomStep,
    compute_torch_det_j,
    compute_uvdoc_loss as _compute_uvdoc_loss,
    sobel_edges_loss_per_sample,
    uvdoc_backward_with_oom_recovery as _uvdoc_backward_with_oom_recovery,
)
from macrodoc_dev.cleanroom.train.uvdoc_model import (
    UVDOC_CONTRACT,
    UVDocRunCtx,
    UVDocTrainConfig,
    build_torch_uvdoc_model,
    export_pure_onnx_init,
    require_torch_uvdoc,
    select_torch_device,
)
from macrodoc_dev.cleanroom.train.uvdoc_stages import (
    run_uvdoc_qat_stage,
    run_uvdoc_student_stage,
    run_uvdoc_teacher_stage,
)

if TYPE_CHECKING:
    import torch

__all__ = [
    "UVDOC_CONTRACT",
    "UVDOC_SHARD_KEYS",
    "UVDocEvalConfig",
    "UVDocLossInputs",
    "UVDocOomStep",
    "UVDocTrainConfig",
    "_compute_uvdoc_loss",
    "_uvdoc_backward_with_oom_recovery",
    "augment_uvdoc_gpu",
    "build_torch_uvdoc_model",
    "build_uvdoc_shard_dataset",
    "compute_crease_f1",
    "compute_torch_det_j",
    "convert_fp32_to_fp16_io32",
    "discover_shard_paths",
    "evaluate_onnx",
    "evaluate_uvdoc_val_probe",
    "export_fp32_onnx",
    "export_pure_onnx_init",
    "find_validate_mesh_bin",
    "invoke_rust_validate_mesh",
    "load_shard_item",
    "main",
    "python_fallback_validate_mesh",
    "quantize_to_qdq_int8",
    "sobel_edges_loss_per_sample",
    "train_and_export",
    "write_validation_report",
]


def _try_resume_uvdoc_checkpoint(
    cfg: UVDocTrainConfig,
    ckpt_path: pathlib.Path | None,
    cfg_sig: dict[str, Any],
    val_paths: list[ShardRef],
    *,
    train_count: int,
    label_override: LabelOverrideStore | None,
    device: torch.device,
) -> tuple[dict[str, Any] | None, dict[str, Any] | None]:
    torch, _, _, _, _ = require_torch_uvdoc()
    if not (cfg.resume and ckpt_path is not None and ckpt_path.is_file()):
        return None, None
    try:
        loaded = torch.load(ckpt_path, map_location="cpu", weights_only=True)
    except (OSError, RuntimeError, ValueError, EOFError) as exc:
        raise RuntimeError(
            f"[UVDoc-65x45] Corrupt or unreadable checkpoint {ckpt_path}; "
            f"pass --no-resume or delete it before retrying: {exc}"
        ) from exc
    loaded_cfg = loaded.get("config")
    cur_override_sha = label_override.meta.get("bin_sha256") if label_override is not None else None
    if (
        loaded.get("stage") == "done"
        and isinstance(loaded_cfg, dict)
        and loaded_cfg.get("arch_version") == cfg_sig["arch_version"]
        and int(loaded_cfg.get("train_count", -1)) == train_count
        and bool(loaded_cfg.get("distill_teacher", False)) == bool(cfg.distill_teacher)
        and bool(loaded_cfg.get("qat", False)) == bool(cfg.qat)
        and loaded_cfg.get("override_sha") == cur_override_sha
        and cfg.out_onnx.is_file()
    ):
        print(
            f"[UVDoc-65x45] Checkpoint already stage=done (train_count={train_count}, "
            f"saved_epochs={loaded_cfg.get('epochs')}) with existing ONNX; "
            "skipping packed cache build and running O(1) validation.",
            flush=True,
        )
        prec = infer_uvdoc_onnx_precision(
            cfg.out_onnx, loaded.get("precision"), cfg.force_fp16_pivot
        )
        report = evaluate_onnx(
            cfg.out_onnx,
            val_paths,
            UVDocEvalConfig(
                precision=prec,
                cloud_gates=cfg.cloud_gates,
                allow_python_mesh_fallback=cfg.allow_python_mesh_fallback,
                label_override=label_override,
            ),
        )
        report["mode"] = "smoke" if cfg.smoke else "full"
        report["device"] = device.type
        report["epochs"] = int(loaded.get("epoch", loaded_cfg.get("epochs", cfg.epochs)))
        report["param_count"] = int(loaded.get("param_count", 0))
        report["distill_teacher"] = bool(loaded_cfg.get("distill_teacher", cfg.distill_teacher))
        report["qat"] = bool(loaded_cfg.get("qat", cfg.qat))
        report["resumed_done"] = True
        return None, report
    if loaded_cfg == cfg_sig:
        print(
            f"[UVDoc-65x45] Resuming from checkpoint stage={loaded.get('stage')} epoch={loaded.get('epoch')}",
            flush=True,
        )
        return loaded, None
    if loaded.get("stage") in ("teacher", "student", "qat"):
        raise RuntimeError(
            f"[UVDoc-65x45] In-progress checkpoint config mismatch at {ckpt_path} "
            f"(stage={loaded.get('stage')}, epoch={loaded.get('epoch')}, "
            f"saved={loaded_cfg}, current={cfg_sig}); "
            "pass --no-resume to discard and restart from scratch."
        )
    print(
        f"[UVDoc-65x45] INFO: existing stage={loaded.get('stage')} checkpoint invalidated "
        f"(saved={loaded_cfg} vs current={cfg_sig}, onnx_exists={cfg.out_onnx.is_file()}); retraining.",
        flush=True,
    )
    return None, None


def train_and_export(cfg: UVDocTrainConfig) -> dict[str, Any]:
    torch, _, _, _, _ = require_torch_uvdoc()
    t_train0 = time.monotonic()
    torch.manual_seed(20261213)
    train_paths, val_paths = discover_shard_paths(
        cfg.data_dir, allow_tiny_overlap=cfg.allow_tiny_overlap
    )
    label_override = LabelOverrideStore.discover(cfg.data_dir)
    if label_override is not None:
        print(
            f"[UVDoc-65x45] Layered zero-re-render sidecar labels from {label_override.bin_path}",
            flush=True,
        )

    epochs = min(cfg.epochs, 3) if cfg.smoke else cfg.epochs
    teacher_epochs = min(cfg.teacher_epochs, 1) if cfg.smoke else cfg.teacher_epochs
    qat_epochs = min(cfg.qat_epochs, 1) if cfg.smoke else cfg.qat_epochs
    batch_size = min(cfg.batch_size, max(2, len(train_paths))) if cfg.smoke else cfg.batch_size
    device = select_torch_device()
    workers = 0 if cfg.smoke or len(train_paths) < 16 else min(8, max(2, cfg.num_workers))

    cache_root: pathlib.Path | None = None
    ephemeral_cache_root = False
    packed_cache: PackedTensorFile | None = None
    teacher_cache: PackedTensorFile | None = None
    try:
        ckpt_path = (
            (cfg.checkpoint_dir / "uvdoc_ckpt.pt") if cfg.checkpoint_dir is not None else None
        )
        teacher_ckpt_path = (
            (cfg.checkpoint_dir / "uvdoc_teacher.pt") if cfg.checkpoint_dir is not None else None
        )
        cur_override_sha = (
            label_override.meta.get("bin_sha256") if label_override is not None else None
        )
        effective_export_precision = "fp16" if cfg.force_fp16_pivot else str(cfg.export_precision)
        cfg_sig: dict[str, Any] = {
            "arch_version": "projective_h_delta_v2",
            "train_count": len(train_paths),
            "epochs": epochs,
            "teacher_epochs": teacher_epochs if cfg.distill_teacher else 0,
            "qat_epochs": qat_epochs if cfg.qat else 0,
            "distill_teacher": bool(cfg.distill_teacher),
            "qat": bool(cfg.qat),
        }
        if cur_override_sha is not None:
            cfg_sig["override_sha"] = cur_override_sha
        if cfg.checkpoint_dir is not None:
            cleanup_stale_tmps(cfg.checkpoint_dir)

        ckpt_state, early_report = _try_resume_uvdoc_checkpoint(
            cfg,
            ckpt_path,
            cfg_sig,
            val_paths,
            train_count=len(train_paths),
            label_override=label_override,
            device=device,
        )
        if early_report is not None:
            return early_report

        source_sig = {
            "n": len(train_paths),
            "first": train_paths[0].scene_idx
            if isinstance(train_paths[0], ShardRef)
            else str(train_paths[0]),
            "last": train_paths[-1].scene_idx
            if isinstance(train_paths[-1], ShardRef)
            else str(train_paths[-1]),
            "override_sha": cur_override_sha,
        }
        packed_cache, cache_root, ephemeral_cache_root = open_uvdoc_packed_cache(
            cfg,
            train_paths,
            label_override,
            source_sig,
            ckpt_state=ckpt_state,
            workers=workers,
        )
        ctx = UVDocRunCtx(
            cfg=cfg,
            epochs=epochs,
            teacher_epochs=teacher_epochs,
            qat_epochs=qat_epochs,
            batch_size=batch_size,
            workers=workers,
            effective_export_precision=effective_export_precision,
            device=device,
            use_amp=(device.type == "cuda"),
            use_channels_last=(device.type == "cuda"),
            train_paths=train_paths,
            val_paths=val_paths,
            label_override=label_override,
            packed_cache=packed_cache,
            cache_root=cache_root,
            ckpt_path=ckpt_path,
            teacher_ckpt_path=teacher_ckpt_path,
            cfg_sig=cfg_sig,
            source_sig=source_sig,
            ckpt_state=ckpt_state,
            ckpt_seq=int(ckpt_state.get("ckpt_seq", 0)) if ckpt_state is not None else 0,
            t_train0=t_train0,
        )
        train_ds = build_uvdoc_shard_dataset(
            train_paths,
            seed=20261213,
            train=True,
            packed_cache=packed_cache,
            label_override=label_override,
            return_u8=True,
        )
        teacher_cache, paused = run_uvdoc_teacher_stage(ctx, train_ds)
        if paused is not None:
            return paused
        model, param_count, paused = run_uvdoc_student_stage(ctx, teacher_cache)
        if paused is not None:
            return paused
        model, qat_act_ranges, paused = run_uvdoc_qat_stage(ctx, model, train_ds)
        if paused is not None:
            return paused
        return export_and_evaluate_uvdoc(ctx, model, param_count, qat_act_ranges)
    finally:
        if label_override is not None:
            label_override.close()
        if teacher_cache is not None:
            teacher_cache.unlink()
        if packed_cache is not None:
            packed_cache.unlink()
        if ephemeral_cache_root and cache_root is not None:
            shutil.rmtree(cache_root, ignore_errors=True)


def _parse_args() -> argparse.Namespace:
    parser = argparse.ArgumentParser(description="Clean-room UVDoc-Crease-65x45 trainer")
    parser.add_argument("--check-contract", action="store_true")
    parser.add_argument("--export-init-onnx", action="store_true")
    parser.add_argument(
        "--data-dir",
        type=pathlib.Path,
        default=repo_root() / ".direnv" / "datasets" / "MacroDoc-Synth3D-CC0",
    )
    parser.add_argument(
        "--out-onnx",
        type=pathlib.Path,
        default=repo_root()
        / ".direnv"
        / "models"
        / "trained"
        / "core-cv"
        / "uvdoc_crease_65x45.onnx",
    )
    parser.add_argument("--epochs", type=int, default=120)
    parser.add_argument("--batch-size", type=int, default=8)
    parser.add_argument("--lr", type=float, default=1.0e-3)
    parser.add_argument("--smoke", action="store_true")
    parser.add_argument("--verify", action="store_true")
    parser.add_argument("--force-fp16-pivot", action="store_true")
    parser.add_argument(
        "--export-precision",
        choices=("auto", "int8", "fp16", "both"),
        default="auto",
        help="Precision export mode (auto=INT8 with FP16 pivot, both=export & benchmark INT8 + FP16 side-by-side)",
    )
    parser.add_argument("--distill-teacher", action="store_true")
    parser.add_argument("--teacher-epochs", type=int, default=40)
    parser.add_argument("--qat", action="store_true")
    parser.add_argument("--qat-epochs", type=int, default=15)
    parser.add_argument("--cloud-gates", action="store_true")
    parser.add_argument("--skip-latency-gate", action="store_true")
    parser.add_argument("--allow-python-mesh-fallback", action="store_true")
    parser.add_argument("--num-workers", type=int, default=4)
    parser.add_argument("--checkpoint-dir", type=pathlib.Path, default=None)
    parser.add_argument("--resume", dest="resume", action="store_true", default=True)
    parser.add_argument("--no-resume", dest="resume", action="store_false")
    parser.add_argument("--heartbeat-json", type=pathlib.Path, default=None)
    parser.add_argument("--abort-file", type=pathlib.Path, default=None)
    parser.add_argument("--max-hours", type=float, default=None)
    parser.add_argument("--stage-tag", type=str, default="uvdoc_train")
    parser.add_argument("--compile", dest="compile_model", action="store_true", default=False)
    parser.add_argument("--no-compile", dest="compile_model", action="store_false")
    parser.add_argument(
        "--packed-cache", dest="use_packed_cache", action="store_true", default=True
    )
    parser.add_argument("--no-packed-cache", dest="use_packed_cache", action="store_false")
    return parser.parse_args()


def _resolve_verify_precision(out_onnx: pathlib.Path, force_fp16_pivot: bool) -> str:
    if force_fp16_pivot:
        return "fp16"
    saved_prec: object = None
    report_path = out_onnx.parent / "validation_report.json"
    if report_path.is_file():
        try:
            saved = json.loads(report_path.read_text(encoding="utf-8"))
            saved_prec = saved.get("uvdoc_crease_65x45", {}).get("precision")
        except (OSError, json.JSONDecodeError) as exc:
            print(
                f"[UVDoc-65x45] WARN: ignoring unreadable report {report_path}: {exc}", flush=True
            )
    return infer_uvdoc_onnx_precision(out_onnx, saved_prec, force_fp16_pivot=False)


def _finalize_uvdoc_report(
    args: argparse.Namespace, report: dict[str, Any], *, enforce_latency_gate: bool, verb: str
) -> int:
    report["latency_gate_enforced"] = enforce_latency_gate
    rpath = write_validation_report(args.out_onnx, report)
    print(json.dumps(report, indent=2))
    if not enforce_latency_gate and not report["latency_ok"]:
        print(
            f"[UVDoc-65x45] NOTE: host ORT CPU latency {report['ort_level3_mean_ms']} ms > "
            f"{UVDOC_CONTRACT['max_ort_level3_ms']} ms target (deferred to local M5 Pro ARM64 verification)",
            flush=True,
        )
    passed, reasons = evaluate_model_gates(
        "uvdoc",
        report,
        smoke=args.smoke,
        cloud_gates=args.cloud_gates,
        enforce_latency_gate=enforce_latency_gate,
    )
    if not passed:
        raise SystemExit(f"FAIL: UVDoc-Crease-65x45 gates failed: {'; '.join(reasons)}")
    print(f"UVDoc-Crease-65x45 {verb} -> {rpath}")
    return 0


def main() -> int:
    args = _parse_args()
    enforce_latency_gate = (not args.skip_latency_gate) and (
        args.verify or args.cloud_gates or not args.smoke
    )

    if args.check_contract:
        print(json.dumps(UVDOC_CONTRACT, indent=2))
        return 0

    if args.export_init_onnx:
        export_pure_onnx_init(str(args.out_onnx))
        return 0

    if args.verify:
        if not args.out_onnx.is_file():
            raise SystemExit(f"FAIL: missing ONNX artifact {args.out_onnx}")
        _, val_paths = discover_shard_paths(args.data_dir, allow_tiny_overlap=args.smoke)
        precision = _resolve_verify_precision(args.out_onnx, args.force_fp16_pivot)
        label_ov = LabelOverrideStore.discover(args.data_dir)
        try:
            report = evaluate_onnx(
                args.out_onnx,
                val_paths,
                UVDocEvalConfig(
                    precision=precision,
                    cloud_gates=args.cloud_gates,
                    allow_python_mesh_fallback=args.allow_python_mesh_fallback,
                    label_override=label_ov,
                ),
            )
        finally:
            if label_ov is not None:
                label_ov.close()
        report["mode"] = "smoke_verify" if args.smoke else "verify"
        return _finalize_uvdoc_report(
            args, report, enforce_latency_gate=enforce_latency_gate, verb="verification PASSED"
        )

    report = train_and_export(
        UVDocTrainConfig(
            data_dir=args.data_dir,
            out_onnx=args.out_onnx,
            epochs=args.epochs,
            batch_size=args.batch_size,
            lr=args.lr,
            smoke=args.smoke,
            force_fp16_pivot=args.force_fp16_pivot,
            allow_tiny_overlap=args.smoke,
            distill_teacher=args.distill_teacher,
            teacher_epochs=args.teacher_epochs,
            qat=args.qat,
            qat_epochs=args.qat_epochs,
            cloud_gates=args.cloud_gates,
            allow_python_mesh_fallback=args.allow_python_mesh_fallback,
            skip_latency_gate=args.skip_latency_gate,
            num_workers=args.num_workers,
            checkpoint_dir=args.checkpoint_dir,
            resume=args.resume,
            heartbeat_json=args.heartbeat_json,
            abort_file=args.abort_file,
            max_hours=args.max_hours,
            stage_tag=args.stage_tag,
            compile_model=args.compile_model,
            use_packed_cache=args.use_packed_cache,
            export_precision=args.export_precision,
        )
    )
    if report.get("paused"):
        print(json.dumps(report, indent=2), flush=True)
        return 42
    return _finalize_uvdoc_report(
        args, report, enforce_latency_gate=enforce_latency_gate, verb="export & report written"
    )


if __name__ == "__main__":
    raise SystemExit(main())
