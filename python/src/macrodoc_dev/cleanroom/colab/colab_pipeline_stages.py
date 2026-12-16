# SPDX-License-Identifier: MPL-2.0
"""Stage execution, stratified holdout packing, and manifest helpers for Colab training runs."""

from __future__ import annotations

import argparse
import os
import shutil
import subprocess
import sys
import tarfile
import time
from collections.abc import Callable
from dataclasses import dataclass
from pathlib import Path
from typing import Any

from macrodoc_dev.cleanroom.core.ml_pipeline_common import (
    ChunkTarSpec,
    ChunkTarWriter,
    LabelOverrideStore,
    ShardDatasetIndex,
    ShardMetadata,
    ShardReader,
    TelemetryEvent,
    TelemetryLogger,
    atomic_write_json,
    encode_npz_bytes,
    query_runtime_telemetry,
    sha256_file,
    write_heartbeat,
)
from macrodoc_dev.cleanroom.core.render_pool import RenderPoolConfig, run_render_pool


def build_val_holdout(
    scene_dir: Path,
    holdout_dir: Path,
    *,
    max_shards: int,
    seed: int,
    samples: int,
    docs_count: int | None = None,
) -> dict[str, Any]:
    """Extract a compact stratified chunk of real `split=='val'` shards for local M5 Pro verification."""
    _, val_refs = ShardDatasetIndex.discover_shards(scene_dir, allow_tiny_overlap=True)
    if not val_refs:
        return {"count": 0, "white_count": 0, "skipped": True}
    white_vals = [r for r in val_refs if r.is_white_negative]
    other_vals = [r for r in val_refs if not r.is_white_negative]

    def _pick(items: list[Any], cap: int) -> list[Any]:
        if cap <= 0 or not items:
            return []
        if len(items) <= cap:
            return list(items)
        step = len(items) / float(cap)
        return [items[min(len(items) - 1, int(i * step))] for i in range(cap)]

    target_white = min(len(white_vals), max_shards // 2)
    picked = _pick(white_vals, target_white) + _pick(other_vals, max_shards - target_white)
    picked.sort(key=lambda r: r.scene_idx)

    chunks_dir = holdout_dir / "chunks"
    if holdout_dir.exists():
        shutil.rmtree(holdout_dir, ignore_errors=True)
    writer = ChunkTarWriter(
        chunks_dir,
        chunk_id=0,
        spec=ChunkTarSpec(
            start=0,
            count=len(picked),
            seed=seed,
            physics_level="full",
            samples=samples,
            compact_shards=True,
            docs_count=docs_count,
        ),
    )
    label_ov = LabelOverrideStore.discover(scene_dir)
    reader = ShardReader(label_override=label_ov)
    try:
        for ref in picked:
            raw = reader.load_dict(ref)
            raw_bytes = encode_npz_bytes(raw, compresslevel=1)
            writer.add_shard(
                raw_bytes,
                ShardMetadata(
                    scene_idx=ref.scene_idx,
                    split="val",
                    is_white_negative=ref.is_white_negative,
                    det_j_min=float(raw["det_j_min"]) if "det_j_min" in raw else 1.0,
                    doc_idx=int(raw["doc_idx"]) if "doc_idx" in raw else ref.scene_idx,
                    deform_mode=str(raw["deform_mode"]) if "deform_mode" in raw else "unknown",
                    hdri_id=str(raw["hdri_id"]) if "hdri_id" in raw else "unknown",
                    surface_id=str(raw["surface_id"]) if "surface_id" in raw else "unknown",
                ),
            )
        manifest = writer.commit()
    except Exception:
        writer.abort()
        raise
    finally:
        reader.close()
        if label_ov is not None:
            label_ov.close()
    return {
        "count": len(picked),
        "white_count": sum(1 for r in picked if r.is_white_negative),
        "tar_bytes": int(manifest["tar_bytes"]),
        "tar_sha256": str(manifest["tar_sha256"]),
    }


def pack_corpus_tar(corpus_dir: Path, dest_tar: Path) -> dict[str, Any]:
    """Pack a Typst corpus directory into an uncompressed tar archive atomically for GPU-free reuse."""
    dest_tar.parent.mkdir(parents=True, exist_ok=True)
    tmp = dest_tar.with_name(f".{dest_tar.name}.tmp.{os.getpid()}")
    file_count = 0
    try:
        with tarfile.open(tmp, mode="w") as tf:
            for p in sorted(corpus_dir.rglob("*")):
                if p.is_file() and not p.name.startswith("."):
                    tf.add(p, arcname=p.relative_to(corpus_dir).as_posix())
                    file_count += 1
        with tmp.open("rb") as f:
            os.fsync(f.fileno())
        os.replace(tmp, dest_tar)
    finally:
        tmp.unlink(missing_ok=True)
    return {
        "path": str(dest_tar),
        "files": file_count,
        "bytes": int(dest_tar.stat().st_size),
        "sha256": sha256_file(dest_tar),
    }


def select_vram_batch_and_lr(gpu_vram_gb: float, *, model: str) -> tuple[int, float]:
    """Select empirically VRAM-safe batch size and sqrt-scaled LR for Tensor Core saturation.

    Measured BF16 autograd saved-activation footprints:
      - DocSeg teacher: ~122.3 MiB/sample (L4 22.5 GiB -> B=64 ~7.6 GiB saved; A100/G4 -> B=128; H100 -> B=192)
      - UVDoc  teacher: ~112.5 MiB/sample (L4 22.5 GiB -> B=32 ~3.5 GiB saved; A100/G4 -> B=64;  H100 -> B=96)
    Both trainers also auto-split into gradient-accumulated micro-batches on any CUDA OOM.
    """
    tiers = (
        ((64.0, 192, 2.6e-3), (36.0, 128, 2.2e-3), (20.0, 64, 1.8e-3), (0.0, 48, 1.6e-3))
        if model == "docseg"
        else ((64.0, 96, 2.4e-3), (36.0, 64, 2.0e-3), (20.0, 32, 1.6e-3), (0.0, 24, 1.5e-3))
    )
    for min_gb, batch_size, lr in tiers:
        if gpu_vram_gb >= min_gb:
            return batch_size, lr
    return tiers[-1][1], tiers[-1][2]


@dataclass
class ColabContext:
    args: argparse.Namespace
    t_pipe0: float
    work_dir: Path
    out_dir: Path
    state_dir: Path
    abort_file: Path
    heartbeat_json: Path
    scripts_dir: Path
    tools_dir: Path
    datasets_dir: Path
    assets_dir: Path
    corpus_dir: Path
    scene_dir: Path
    ckpt_dir: Path
    bcache: Path
    telemetry_path: Path
    docs_count: int
    scenes_count: int
    samples: int
    effective_chunk_size: int
    gpu_info: str
    hw: dict[str, Any]
    env: dict[str, str]
    telemetry: TelemetryLogger
    ckpt_seq: int = 0

    def hb(self, status: str, stage: str, extra: dict[str, Any] | None = None) -> None:
        rt = query_runtime_telemetry(self.work_dir)
        payload: dict[str, Any] = {
            "status": status,
            "stage": stage,
            "elapsed_sec": round(time.monotonic() - self.t_pipe0, 2),
            "ckpt_seq": self.ckpt_seq,
            **rt,
        }
        if extra:
            payload.update(extra)
        write_heartbeat(self.state_dir, payload)

    def remaining_hours(self) -> float:
        elapsed_h = (time.monotonic() - self.t_pipe0) / 3600.0
        return float(self.args.max_hours) - elapsed_h

    def check_pause(self, stage_name: str) -> bool:
        if self.abort_file.exists():
            self.hb("paused", stage_name, {"paused_reason": "abort_file"})
            return True
        if self.remaining_hours() <= 0.0:
            self.hb("paused", stage_name, {"paused_reason": "max_hours"})
            return True
        return False


def run_corpus_only_stage(
    ctx: ColabContext,
    ensure_typst_fn: Callable[[Path], tuple[Path, str]],
) -> int:
    ctx.hb("running", "tools")
    typst_bin, font_path = ensure_typst_fn(ctx.tools_dir)
    ctx.env["PATH"] = f"{typst_bin.parent}:{ctx.env.get('PATH', '')}"
    ctx.env["TYPST_FONT_PATHS"] = font_path
    os.environ.update(ctx.env)
    if ctx.check_pause("corpus"):
        return 42
    ctx.hb("running", "corpus")
    t_corp0 = time.monotonic()
    corpus_cmd = [
        sys.executable,
        "-m",
        "macrodoc_dev.cleanroom.core.generate_typst_corpus",
        "--out",
        str(ctx.corpus_dir),
        "--count",
        str(ctx.docs_count),
        "--seed",
        str(ctx.args.seed),
        "--font-path",
        font_path,
        "--resume" if ctx.args.resume else "--no-resume",
    ]
    subprocess.run(corpus_cmd, env=ctx.env, check=True)
    corpus_tar_info = pack_corpus_tar(ctx.corpus_dir, ctx.datasets_dir / "typst_corpus.tar")
    total_sec = round(time.monotonic() - ctx.t_pipe0, 2)
    cloud_manifest = {
        "schema_version": 2,
        "stage": "corpus",
        "requested_gpu": ctx.args.gpu,
        "nvidia_gpu": ctx.gpu_info,
        "hardware": ctx.hw,
        "docs_count": ctx.docs_count,
        "seed": ctx.args.seed,
        "corpus_elapsed_sec": round(time.monotonic() - t_corp0, 2),
        "corpus_archive": corpus_tar_info,
        "total_pipeline_sec": total_sec,
        "smoke": ctx.args.smoke,
    }
    atomic_write_json(ctx.out_dir / "cloud_run_manifest.json", cloud_manifest)
    ctx.hb("complete", "corpus_complete")
    print(f"[colab] CPU-only corpus stage COMPLETE -> {corpus_tar_info}", flush=True)
    return 0


def run_patch_labels_stage(ctx: ColabContext) -> int:
    ctx.hb("running", "patch_labels")
    t_patch0 = time.monotonic()
    patch_cmd = [
        sys.executable,
        "-m",
        "macrodoc_dev.cleanroom.blender.patch_shard_labels",
        "--scene-dir",
        str(ctx.scene_dir),
        "--mode",
        "sidecar",
        "--docs-count",
        str(ctx.docs_count),
        "--seed",
        str(ctx.args.seed),
        "--physics-level",
        "full",
    ]
    subprocess.run(patch_cmd, env=ctx.env, check=True)
    ctx.hb(
        "complete",
        "patch_labels_complete",
        {"patch_elapsed_sec": round(time.monotonic() - t_patch0, 2)},
    )
    print(
        f"[colab] Zero-re-render label sidecar patch COMPLETE -> {ctx.scene_dir / 'labels_override.json'}",
        flush=True,
    )
    return 0


def run_render_stage(
    ctx: ColabContext,
    ensure_typst_fn: Callable[[Path], tuple[Path, str]],
    ensure_blender_fn: Callable[[Path], Path],
) -> tuple[int | None, dict[str, Any] | None, dict[str, Any] | None]:
    ctx.hb("running", "tools")
    typst_bin, font_path = ensure_typst_fn(ctx.tools_dir)
    blender_bin = ensure_blender_fn(ctx.tools_dir)

    ctx.env["PATH"] = f"{typst_bin.parent}:{ctx.env.get('PATH', '')}"
    ctx.env["TYPST_FONT_PATHS"] = font_path
    ctx.env["BLENDER_USER_CONFIG"] = str(ctx.bcache / "config")
    ctx.env["BLENDER_USER_SCRIPTS"] = str(ctx.bcache / "scripts")
    ctx.env["BLENDER_USER_DATAFILES"] = str(ctx.bcache / "datafiles")
    ctx.env["BLENDER_USER_EXTENSIONS"] = str(ctx.bcache / "extensions")
    ctx.env["BLENDER_USER_RESOURCES"] = str(ctx.bcache / "resources")
    ctx.env["TMPDIR"] = str(ctx.bcache / "tmp")
    os.environ.update(ctx.env)

    if ctx.check_pause("assets"):
        return 42, None, None
    ctx.hb("running", "assets")
    subprocess.run(
        [
            sys.executable,
            "-m",
            "macrodoc_dev.cleanroom.core.fetch_cc0_assets",
            "--res",
            "2k",
            "--catalog",
            str(ctx.args.asset_catalog),
            "--out-dir",
            str(ctx.assets_dir),
        ],
        env=ctx.env,
        check=True,
    )

    if ctx.check_pause("corpus"):
        return 42, None, None
    ctx.hb("running", "corpus")
    subprocess.run(
        [
            sys.executable,
            "-m",
            "macrodoc_dev.cleanroom.core.generate_typst_corpus",
            "--out",
            str(ctx.corpus_dir),
            "--count",
            str(ctx.docs_count),
            "--seed",
            str(ctx.args.seed),
            "--font-path",
            font_path,
            "--resume" if ctx.args.resume else "--no-resume",
        ],
        env=ctx.env,
        check=True,
    )

    if ctx.check_pause("render"):
        return 42, None, None
    ctx.hb("running", "render", {"scenes_total": ctx.scenes_count})
    pool_cfg = RenderPoolConfig(
        blender_bin=str(blender_bin),
        scene_dir=ctx.scene_dir,
        corpus_dir=ctx.corpus_dir,
        assets_dir=ctx.assets_dir,
        start=0,
        count=ctx.scenes_count,
        seed=ctx.args.seed,
        samples=ctx.samples,
        physics_level="full",
        compact_shards=True,
        storage_format="chunks",
        chunk_size=ctx.effective_chunk_size,
        chunk_start=ctx.args.chunk_start,
        chunk_end=ctx.args.chunk_end,
        workers=ctx.args.workers,
        compress_level=ctx.args.compress_level,
        require_gpu=True,
        allow_cpu=False,
        resume=ctx.args.resume,
        max_hours=max(0.01, ctx.remaining_hours()),
        gpu_tier=ctx.args.gpu,
        cu_rate=ctx.args.cu_rate,
        telemetry_jsonl=ctx.telemetry_path,
        summary_out=ctx.out_dir / "render_summary.json",
        abort_file=ctx.abort_file,
        heartbeat_json=ctx.heartbeat_json,
    )
    render_summary = run_render_pool(pool_cfg)
    ctx.ckpt_seq += 1
    if render_summary.get("paused"):
        ctx.hb(
            "paused", "render", {"paused_reason": render_summary.get("paused_reason", "max_hours")}
        )
        return 42, render_summary, None

    resume_self_check: dict[str, Any] | None = None
    if ctx.args.smoke:
        resume_summary = run_render_pool(
            RenderPoolConfig(
                blender_bin=str(blender_bin),
                scene_dir=ctx.scene_dir,
                corpus_dir=ctx.corpus_dir,
                assets_dir=ctx.assets_dir,
                start=0,
                count=ctx.scenes_count,
                seed=ctx.args.seed,
                samples=ctx.samples,
                physics_level="full",
                compact_shards=True,
                storage_format="chunks",
                chunk_size=ctx.effective_chunk_size,
                chunk_start=ctx.args.chunk_start,
                chunk_end=ctx.args.chunk_end,
                workers=ctx.args.workers,
                compress_level=ctx.args.compress_level,
                require_gpu=True,
                allow_cpu=False,
                resume=True,
                max_hours=max(0.01, ctx.remaining_hours()),
                gpu_tier=ctx.args.gpu,
                cu_rate=ctx.args.cu_rate,
                telemetry_jsonl=ctx.telemetry_path,
                summary_out=None,
            )
        )
        if resume_summary["pending_chunks"] != 0:
            raise RuntimeError(f"Expected 0 pending on O(1) resume: {resume_summary}")
        if resume_summary["blender_invocations"] != 0:
            raise RuntimeError(f"Expected 0 blender invocations: {resume_summary}")
        if resume_summary["skipped_chunks"] != resume_summary["total_chunks"]:
            raise RuntimeError(f"Expected all chunks skipped on O(1) resume: {resume_summary}")
        resume_self_check = {
            "passed": True,
            "skipped_chunks": resume_summary["skipped_chunks"],
            "pending_chunks": resume_summary["pending_chunks"],
            "blender_invocations": resume_summary["blender_invocations"],
            "elapsed_sec": resume_summary["elapsed_sec"],
        }
        print(f"[colab] In-session O(1) resume self-check PASSED: {resume_self_check}", flush=True)
    return None, render_summary, resume_self_check


def run_model_trainer(
    ctx: ColabContext,
    *,
    model: str,
    script_name: str,
    out_onnx: Path,
    stage_tag: str,
    extra_flags: list[str],
    train_loader_workers: int,
) -> tuple[int | None, float]:
    if ctx.check_pause(stage_tag):
        return 42, 0.0
    ctx.hb("running", stage_tag)
    t0 = time.monotonic()

    args = ctx.args
    large_scale = (not args.smoke) and ctx.scenes_count >= 50000
    medium_scale = (not args.smoke) and 4000 <= ctx.scenes_count < 50000
    scale_vram_batch = (not args.smoke) and ctx.scenes_count >= 512
    use_cloud_gates = bool(args.cloud_gates or (not args.smoke))
    gpu_vram_gb = float(ctx.hw.get("gpu_vram_gb") or 0.0)
    use_compile = bool(args.compile_model) if args.compile_model is not None else (not args.smoke)

    cmd = [
        sys.executable,
        "-m",
        script_name,
        "--data-dir",
        str(ctx.scene_dir),
        "--out-onnx",
        str(out_onnx),
        "--checkpoint-dir",
        str(ctx.ckpt_dir),
        "--num-workers",
        str(train_loader_workers),
        *extra_flags,
        "--skip-latency-gate",
        "--heartbeat-json",
        str(ctx.heartbeat_json),
        "--abort-file",
        str(ctx.abort_file),
        "--max-hours",
        str(max(0.01, ctx.remaining_hours())),
        "--stage-tag",
        stage_tag,
        "--resume" if args.resume else "--no-resume",
    ]
    if args.distill_teacher:
        cmd.append("--distill-teacher")
    if args.qat:
        cmd.append("--qat")
    if args.smoke:
        cmd.append("--smoke")
    if use_cloud_gates:
        cmd.append("--cloud-gates")
    if use_compile:
        cmd.append("--compile")
    cmd.append("--packed-cache" if args.packed_cache else "--no-packed-cache")

    auto_bs, auto_lr = select_vram_batch_and_lr(gpu_vram_gb, model=model)
    cli_bs = args.docseg_batch_size if model == "docseg" else args.uvdoc_batch_size
    cli_lr = args.docseg_lr if model == "docseg" else args.uvdoc_lr
    cli_tep = args.docseg_teacher_epochs if model == "docseg" else args.uvdoc_teacher_epochs
    cli_ep = args.docseg_epochs if model == "docseg" else args.uvdoc_epochs
    cli_qep = args.docseg_qat_epochs if model == "docseg" else args.uvdoc_qat_epochs

    batch = cli_bs if cli_bs is not None else (auto_bs if scale_vram_batch else None)
    lr = cli_lr if cli_lr is not None else (auto_lr if scale_vram_batch else None)
    default_tep = (
        (8 if large_scale else (12 if medium_scale else None))
        if model == "docseg"
        else (10 if large_scale else (14 if medium_scale else None))
    )
    default_ep = (
        (20 if large_scale else (40 if medium_scale else None))
        if model == "docseg"
        else (24 if large_scale else (50 if medium_scale else None))
    )
    default_qep = 4 if large_scale else (6 if medium_scale else None)
    tep = cli_tep if cli_tep is not None else default_tep
    ep = cli_ep if cli_ep is not None else default_ep
    qep = cli_qep if cli_qep is not None else default_qep

    for flag, val in (
        ("--batch-size", batch),
        ("--lr", lr),
        ("--teacher-epochs", tep),
        ("--epochs", ep),
        ("--qat-epochs", qep),
    ):
        if val is not None:
            cmd.extend([flag, str(val)])

    rc = subprocess.run(cmd, env=ctx.env, check=False).returncode
    if rc == 42:
        ctx.hb("paused", stage_tag, {"paused_reason": "abort_or_max_hours"})
        return 42, 0.0
    if rc != 0:
        raise subprocess.CalledProcessError(rc, cmd)
    elapsed = round(time.monotonic() - t0, 2)
    ctx.ckpt_seq += 1
    return None, elapsed


def build_cloud_manifest(
    ctx: ColabContext,
    *,
    stage: str,
    render_summary: dict[str, Any] | None,
    resume_self_check: dict[str, Any] | None,
    holdout_info: dict[str, Any] | None,
    extra: dict[str, Any] | None = None,
) -> dict[str, Any]:
    manifest: dict[str, Any] = {
        "schema_version": 2,
        "stage": stage,
        "requested_gpu": ctx.args.gpu,
        "nvidia_gpu": ctx.gpu_info,
        "hardware": ctx.hw,
        "docs_count": ctx.docs_count,
        "scenes_count": ctx.scenes_count,
        "samples": ctx.samples,
        "seed": ctx.args.seed,
        "chunk_size": ctx.effective_chunk_size,
        "compress_level": ctx.args.compress_level,
        "workers_requested": ctx.args.workers,
        "workers_used": render_summary["workers_used"] if render_summary else 0,
        "render_elapsed_sec": render_summary["elapsed_sec"] if render_summary else 0.0,
        "render_scenes_per_sec": render_summary["scenes_per_sec"] if render_summary else 0.0,
        "resume_self_check": resume_self_check,
        "val_holdout": holdout_info,
        "total_pipeline_sec": round(time.monotonic() - ctx.t_pipe0, 2),
        "smoke": ctx.args.smoke,
        "asset_resolution": "2k",
        "license_policy": "Apache-2.0 weights on MacroDoc-Synth3D-CC0 (CC0-1.0 + SIL OFL-1.1)",
    }
    if extra:
        manifest.update(extra)
    return manifest


def run_train_and_finalize(
    ctx: ColabContext,
    *,
    render_summary: dict[str, Any] | None,
    resume_self_check: dict[str, Any] | None,
    holdout_info: dict[str, Any],
) -> int:
    args = ctx.args
    train_loader_workers = min(8, max(2, int(ctx.hw.get("cpu_count", 4)) // 2))
    docseg_export_prec = "int8" if args.export_precision == "auto" else args.export_precision
    ds_rc, ds_sec = run_model_trainer(
        ctx,
        model="docseg",
        script_name="macrodoc_dev.cleanroom.train.train_docseg_320",
        out_onnx=ctx.out_dir / "mobilenetv4_docseg_320.onnx",
        stage_tag="docseg_train",
        extra_flags=[
            "--input-channels",
            str(args.docseg_input_channels),
            "--export-precision",
            str(docseg_export_prec),
        ],
        train_loader_workers=train_loader_workers,
    )
    if ds_rc is not None:
        return ds_rc

    uv_rc, uv_sec = run_model_trainer(
        ctx,
        model="uvdoc",
        script_name="macrodoc_dev.cleanroom.train.train_uvdoc_crease_65x45",
        out_onnx=ctx.out_dir / "uvdoc_crease_65x45.onnx",
        stage_tag="uvdoc_train",
        extra_flags=[
            "--export-precision",
            str(args.export_precision),
            "--allow-python-mesh-fallback",
        ],
        train_loader_workers=train_loader_workers,
    )
    if uv_rc is not None:
        return uv_rc

    ctx.telemetry.emit(
        TelemetryEvent(
            event="pipeline_complete",
            stage="colab_pipeline",
            scenes_done=ctx.scenes_count,
            scenes_total=ctx.scenes_count,
            active_workers=0,
            work_dir=ctx.work_dir,
            extra={"docseg_train_sec": ds_sec, "uvdoc_train_sec": uv_sec},
        )
    )
    print(
        "[colab] GPU training & ONNX export succeeded; local M5 Pro `m-train verify` enforces ARM64 ORT Level3 latency.",
        flush=True,
    )
    manifest = build_cloud_manifest(
        ctx,
        stage=args.stage,
        render_summary=render_summary,
        resume_self_check=resume_self_check,
        holdout_info=holdout_info,
        extra={
            "docseg_train_sec": ds_sec,
            "uvdoc_train_sec": uv_sec,
            "cloud_gates": bool(args.cloud_gates or (not args.smoke)),
            "distill_teacher": bool(args.distill_teacher),
            "qat": bool(args.qat),
            "docseg_input_channels": int(args.docseg_input_channels),
            "export_precision": str(args.export_precision),
            "asset_catalog": str(args.asset_catalog),
        },
    )
    atomic_write_json(ctx.out_dir / "cloud_run_manifest.json", manifest)
    ctx.hb("complete", "complete")
    print(f"[colab] Cloud pipeline COMPLETE -> {ctx.out_dir}", flush=True)
    return 0
