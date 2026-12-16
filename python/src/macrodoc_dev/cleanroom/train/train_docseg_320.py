#!/usr/bin/env python3
# SPDX-License-Identifier: MPL-2.0
"""Random-init MobileNetV4-DocSeg-320 trainer, QDQ INT8 exporter & ORT Level3 validator.

Input shape: static (1, 240, 320, 4) uint8 (Y, Cb, Cr, LocalHighPass).
Outputs (160x120): p_doc (foreground mask), d_edge (SDF + gutter curve), p_finger (margin occlusion).
Target INT8 artifact budget: <= 1,500,000 B. M5 Pro ORT Level3 mean latency: <= 8.0 ms.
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
from macrodoc_dev.cleanroom.train.docseg_data import (
    DOCSEG_SHARD_FIELDS,
    DOCSEG_SHARD_FIELDS_RGB3,
    augment_docseg_batch,
    build_docseg_shard_dataset,
    build_docseg_train_loader,
    discover_shard_paths,
    load_shard_item,
    open_docseg_packed_cache,
)
from macrodoc_dev.cleanroom.train.docseg_export import (
    DocSegEvalConfig,
    evaluate_docseg_val_probe,
    export_and_evaluate_docseg,
    export_fp32_onnx,
    export_static_qdq_int8,
    extract_projective_quad_corners,
    measure_and_validate_onnx,
    score_docseg_prediction,
    write_validation_report,
)
from macrodoc_dev.cleanroom.train.docseg_model import (
    DOCSEG_CONTRACT,
    DocSegLossInputs,
    DocSegOomStep,
    DocSegRunCtx,
    DocSegTrainConfig,
    build_torch_docseg_model,
    compute_docseg_loss,
    docseg_backward_with_oom_recovery as _docseg_backward_with_oom_recovery,
    docseg_contract_for_channels,
    export_pure_onnx_init,
    require_torch_model,
    select_torch_device,
)
from macrodoc_dev.cleanroom.train.docseg_stages import (
    run_docseg_qat_stage,
    run_docseg_student_stage,
    run_docseg_teacher_stage,
)
from macrodoc_dev.cleanroom.train.ml_ort_utils import evaluate_model_gates
from macrodoc_dev.cleanroom.train.ml_train_utils import (
    PackedTensorFile,
    make_lr_scheduler as _make_scheduler,
    step_scheduler_safe as _step_scheduler_safe,
)

if TYPE_CHECKING:
    import torch

__all__ = [
    "DOCSEG_CONTRACT",
    "DOCSEG_SHARD_FIELDS",
    "DOCSEG_SHARD_FIELDS_RGB3",
    "DocSegEvalConfig",
    "DocSegLossInputs",
    "DocSegOomStep",
    "DocSegTrainConfig",
    "_docseg_backward_with_oom_recovery",
    "_make_scheduler",
    "_step_scheduler_safe",
    "augment_docseg_batch",
    "build_docseg_shard_dataset",
    "build_torch_docseg_model",
    "compute_docseg_loss",
    "discover_shard_paths",
    "docseg_contract_for_channels",
    "evaluate_docseg_val_probe",
    "export_fp32_onnx",
    "export_pure_onnx_init",
    "export_static_qdq_int8",
    "extract_projective_quad_corners",
    "load_shard_item",
    "main",
    "measure_and_validate_onnx",
    "score_docseg_prediction",
    "train_and_export",
    "write_validation_report",
]


def _try_resume_docseg_checkpoint(
    cfg: DocSegTrainConfig,
    ckpt_path: pathlib.Path | None,
    cfg_sig: dict[str, Any],
    val_paths: list[ShardRef],
    *,
    train_count: int,
    label_override: LabelOverrideStore | None,
    device: torch.device,
) -> tuple[dict[str, Any] | None, dict[str, Any] | None]:
    """Return `(ckpt_state, early_done_report)` from existing checkpoint if resumable."""
    torch, _, _ = require_torch_model()
    if not (cfg.resume and ckpt_path is not None and ckpt_path.is_file()):
        return None, None
    try:
        loaded = torch.load(ckpt_path, map_location="cpu", weights_only=True)
    except (OSError, RuntimeError, ValueError, EOFError) as exc:
        raise RuntimeError(
            f"[DocSeg-320] Corrupt or unreadable checkpoint {ckpt_path}; "
            f"pass --no-resume or delete it before retrying: {exc}"
        ) from exc
    loaded_cfg = loaded.get("config")
    cur_override_sha = label_override.meta.get("bin_sha256") if label_override is not None else None
    in_ch = int(cfg.input_channels)
    if (
        loaded.get("stage") == "done"
        and isinstance(loaded_cfg, dict)
        and int(loaded_cfg.get("train_count", -1)) == train_count
        and int(loaded_cfg.get("input_channels", 4)) == in_ch
        and bool(loaded_cfg.get("distill_teacher", False)) == bool(cfg.distill_teacher)
        and bool(loaded_cfg.get("qat", False)) == bool(cfg.qat)
        and loaded_cfg.get("override_sha") == cur_override_sha
        and cfg.out_onnx.is_file()
    ):
        print(
            f"[DocSeg-320] Checkpoint already stage=done (train_count={train_count}, "
            f"input_channels={in_ch}, saved_epochs={loaded_cfg.get('epochs')}) with existing ONNX; "
            "skipping packed cache build and running O(1) validation.",
            flush=True,
        )
        report = measure_and_validate_onnx(
            cfg.out_onnx,
            val_paths,
            DocSegEvalConfig(
                cloud_gates=cfg.cloud_gates,
                label_override=label_override,
                input_channels=in_ch,
            ),
        )
        report["mode"] = "smoke" if cfg.smoke else "full"
        report["device"] = device.type
        report["epochs"] = int(loaded.get("epoch", loaded_cfg.get("epochs", cfg.epochs)))
        report["distill_teacher"] = bool(loaded_cfg.get("distill_teacher", cfg.distill_teacher))
        report["qat"] = bool(loaded_cfg.get("qat", cfg.qat))
        report["resumed_done"] = True
        return None, report
    if loaded_cfg == cfg_sig:
        print(
            f"[DocSeg-320] Resuming from checkpoint stage={loaded.get('stage')} epoch={loaded.get('epoch')}",
            flush=True,
        )
        return loaded, None
    if loaded.get("stage") in ("teacher", "student", "qat"):
        raise RuntimeError(
            f"[DocSeg-320] In-progress checkpoint config mismatch at {ckpt_path} "
            f"(stage={loaded.get('stage')}, epoch={loaded.get('epoch')}, "
            f"saved={loaded_cfg}, current={cfg_sig}); "
            "pass --no-resume to discard and restart from scratch."
        )
    print(
        f"[DocSeg-320] INFO: existing stage={loaded.get('stage')} checkpoint invalidated "
        f"(saved={loaded_cfg} vs current={cfg_sig}, onnx_exists={cfg.out_onnx.is_file()}); retraining.",
        flush=True,
    )
    return None, None


def train_and_export(cfg: DocSegTrainConfig) -> dict[str, Any]:
    torch, _, _ = require_torch_model()
    t_train0 = time.monotonic()
    torch.manual_seed(20261213)
    train_paths, val_paths = discover_shard_paths(
        cfg.data_dir, allow_tiny_overlap=cfg.allow_tiny_overlap
    )
    label_override = LabelOverrideStore.discover(cfg.data_dir)

    epochs = min(cfg.epochs, 5) if cfg.smoke else cfg.epochs
    teacher_epochs = min(cfg.teacher_epochs, 1) if cfg.smoke else cfg.teacher_epochs
    qat_epochs = min(cfg.qat_epochs, 1) if cfg.smoke else cfg.qat_epochs
    batch_size = min(cfg.batch_size, 8, max(2, len(train_paths))) if cfg.smoke else cfg.batch_size
    device = select_torch_device()
    workers = 0 if cfg.smoke or len(train_paths) < 16 else min(8, max(2, cfg.num_workers))

    cache_root: pathlib.Path | None = None
    ephemeral_cache_root = False
    packed_cache: PackedTensorFile | None = None
    try:
        ckpt_path = (
            (cfg.checkpoint_dir / "docseg_ckpt.pt") if cfg.checkpoint_dir is not None else None
        )
        teacher_ckpt_path = (
            (cfg.checkpoint_dir / "docseg_teacher.pt") if cfg.checkpoint_dir is not None else None
        )
        cur_override_sha = (
            label_override.meta.get("bin_sha256") if label_override is not None else None
        )
        in_ch = int(cfg.input_channels)
        cfg_sig: dict[str, Any] = {
            "train_count": len(train_paths),
            "epochs": epochs,
            "teacher_epochs": teacher_epochs if cfg.distill_teacher else 0,
            "qat_epochs": qat_epochs if cfg.qat else 0,
            "distill_teacher": bool(cfg.distill_teacher),
            "qat": bool(cfg.qat),
            "input_channels": in_ch,
        }
        if cur_override_sha is not None:
            cfg_sig["override_sha"] = cur_override_sha
        if cfg.checkpoint_dir is not None:
            cleanup_stale_tmps(cfg.checkpoint_dir)

        ckpt_state, early_report = _try_resume_docseg_checkpoint(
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

        need_train_cache = not (ckpt_state is not None and ckpt_state.get("stage") == "done")
        packed_cache, cache_root, ephemeral_cache_root = open_docseg_packed_cache(
            cfg, train_paths, label_override, workers, need_train_cache=need_train_cache
        )
        train_ds, sampler, loader = build_docseg_train_loader(
            train_paths,
            packed_cache=packed_cache,
            label_override=label_override,
            in_ch=in_ch,
            batch_size=batch_size,
            workers=workers,
            device=device,
        )
        ctx = DocSegRunCtx(
            cfg=cfg,
            epochs=epochs,
            teacher_epochs=teacher_epochs,
            qat_epochs=qat_epochs,
            batch_size=batch_size,
            in_ch=in_ch,
            device=device,
            use_amp=(device.type == "cuda"),
            use_channels_last=(device.type == "cuda"),
            train_paths=train_paths,
            val_paths=val_paths,
            label_override=label_override,
            ckpt_path=ckpt_path,
            teacher_ckpt_path=teacher_ckpt_path,
            cfg_sig=cfg_sig,
            ckpt_state=ckpt_state,
            ckpt_seq=int(ckpt_state.get("ckpt_seq", 0)) if ckpt_state is not None else 0,
            t_train0=t_train0,
            pos_w=torch.tensor([24.0], dtype=torch.float32, device=device),
            train_ds=train_ds,
            sampler=sampler,
            loader=loader,
        )

        teacher_model, paused = run_docseg_teacher_stage(ctx)
        if paused is not None:
            return paused
        model, paused = run_docseg_student_stage(ctx, teacher_model)
        if paused is not None:
            return paused
        if teacher_model is not None:
            del teacher_model
            if device.type == "cuda":
                torch.cuda.empty_cache()
        model, qat_act_ranges, paused = run_docseg_qat_stage(ctx, model)
        if paused is not None:
            return paused

        ctx.loader = None
        del loader
        return export_and_evaluate_docseg(ctx, model, qat_act_ranges)
    finally:
        if label_override is not None:
            label_override.close()
        if packed_cache is not None:
            packed_cache.unlink()
        if ephemeral_cache_root and cache_root is not None:
            shutil.rmtree(cache_root, ignore_errors=True)


def _parse_args() -> argparse.Namespace:
    parser = argparse.ArgumentParser(description="Clean-room MobileNetV4-DocSeg-320 trainer")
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
        / "mobilenetv4_docseg_320.onnx",
    )
    parser.add_argument("--epochs", type=int, default=80)
    parser.add_argument("--batch-size", type=int, default=16)
    parser.add_argument("--lr", type=float, default=1.5e-3)
    parser.add_argument("--smoke", action="store_true")
    parser.add_argument("--verify", action="store_true")
    parser.add_argument("--distill-teacher", action="store_true")
    parser.add_argument("--teacher-epochs", type=int, default=30)
    parser.add_argument("--qat", action="store_true")
    parser.add_argument("--qat-epochs", type=int, default=12)
    parser.add_argument(
        "--input-channels",
        type=int,
        choices=(3, 4),
        default=4,
        help="Input tensor channels: 4=YCbCr+HP (Rust default), 3=RGB opt-in ablation",
    )
    parser.add_argument(
        "--export-precision",
        choices=("int8", "fp16", "both"),
        default="int8",
        help="Precision export mode (int8=QDQ INT8, fp16=FP16 with uint8/fp32 IO, both=export & benchmark both)",
    )
    parser.add_argument("--cloud-gates", action="store_true")
    parser.add_argument("--skip-latency-gate", action="store_true")
    parser.add_argument("--num-workers", type=int, default=4)
    parser.add_argument("--checkpoint-dir", type=pathlib.Path, default=None)
    parser.add_argument("--resume", dest="resume", action="store_true", default=True)
    parser.add_argument("--no-resume", dest="resume", action="store_false")
    parser.add_argument("--heartbeat-json", type=pathlib.Path, default=None)
    parser.add_argument("--abort-file", type=pathlib.Path, default=None)
    parser.add_argument("--max-hours", type=float, default=None)
    parser.add_argument("--stage-tag", type=str, default="docseg_train")
    parser.add_argument("--compile", dest="compile_model", action="store_true", default=False)
    parser.add_argument("--no-compile", dest="compile_model", action="store_false")
    parser.add_argument(
        "--packed-cache", dest="use_packed_cache", action="store_true", default=True
    )
    parser.add_argument("--no-packed-cache", dest="use_packed_cache", action="store_false")
    return parser.parse_args()


def _finalize_docseg_report(
    args: argparse.Namespace, report: dict[str, Any], *, enforce_latency_gate: bool, verb: str
) -> int:
    report["latency_gate_enforced"] = enforce_latency_gate
    rpath = write_validation_report(args.out_onnx, report)
    print(json.dumps(report, indent=2))
    if not enforce_latency_gate and not report["latency_ok"]:
        print(
            f"[DocSeg-320] NOTE: host ORT CPU latency {report['ort_level3_mean_ms']} ms > "
            f"{DOCSEG_CONTRACT['max_ort_level3_ms']} ms target (deferred to local M5 Pro ARM64 verification)",
            flush=True,
        )
    passed, reasons = evaluate_model_gates(
        "docseg",
        report,
        smoke=args.smoke,
        cloud_gates=args.cloud_gates,
        enforce_latency_gate=enforce_latency_gate,
    )
    if not passed:
        raise SystemExit(f"FAIL: DocSeg-320 gates failed: {'; '.join(reasons)}")
    print(f"DocSeg-320 {verb} -> {rpath}")
    return 0


def main() -> int:
    args = _parse_args()
    enforce_latency_gate = (not args.skip_latency_gate) and (
        args.verify or args.cloud_gates or not args.smoke
    )

    if args.check_contract:
        print(json.dumps(docseg_contract_for_channels(args.input_channels), indent=2))
        return 0

    if args.export_init_onnx:
        export_pure_onnx_init(str(args.out_onnx), input_channels=args.input_channels)
        return 0

    if args.verify:
        if not args.out_onnx.is_file():
            raise SystemExit(f"FAIL: missing ONNX artifact {args.out_onnx}")
        _, val_paths = discover_shard_paths(args.data_dir, allow_tiny_overlap=args.smoke)
        label_ov = LabelOverrideStore.discover(args.data_dir)
        try:
            report = measure_and_validate_onnx(
                args.out_onnx,
                val_paths,
                DocSegEvalConfig(cloud_gates=args.cloud_gates, label_override=label_ov),
            )
        finally:
            if label_ov is not None:
                label_ov.close()
        report["mode"] = "smoke_verify" if args.smoke else "verify"
        return _finalize_docseg_report(
            args, report, enforce_latency_gate=enforce_latency_gate, verb="verification PASSED"
        )

    report = train_and_export(
        DocSegTrainConfig(
            data_dir=args.data_dir,
            out_onnx=args.out_onnx,
            epochs=args.epochs,
            batch_size=args.batch_size,
            lr=args.lr,
            smoke=args.smoke,
            allow_tiny_overlap=args.smoke,
            distill_teacher=args.distill_teacher,
            teacher_epochs=args.teacher_epochs,
            qat=args.qat,
            qat_epochs=args.qat_epochs,
            cloud_gates=args.cloud_gates,
            num_workers=args.num_workers,
            checkpoint_dir=args.checkpoint_dir,
            resume=args.resume,
            heartbeat_json=args.heartbeat_json,
            abort_file=args.abort_file,
            max_hours=args.max_hours,
            stage_tag=args.stage_tag,
            compile_model=args.compile_model,
            use_packed_cache=args.use_packed_cache,
            input_channels=args.input_channels,
            export_precision=args.export_precision,
        )
    )
    if report.get("paused"):
        print(json.dumps(report, indent=2), flush=True)
        return 42
    return _finalize_docseg_report(
        args, report, enforce_latency_gate=enforce_latency_gate, verb="export & report written"
    )


if __name__ == "__main__":
    raise SystemExit(main())
