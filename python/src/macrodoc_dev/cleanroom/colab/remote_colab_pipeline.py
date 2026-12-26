#!/usr/bin/env python3
# SPDX-License-Identifier: MPL-2.0
"""Remote Google Colab GPU pipeline runner for MacroDoc-Synth3D-CC0 rendering & training.

Executes inside a Linux x86_64 Colab GPU container after receiving the clean-room source
tarball (`macrodoc_dev/cleanroom/` package only). Enforces:
  1. NVIDIA GPU (`OPTIX` / `CUDA`) presence for Cycles and PyTorch BF16 (never silent CPU render).
  2. Pinned Blender Linux x64 & Typst SHA-256 verification.
  3. Clean-room SIL OFL-1.1 Noto Sans CJK fonts + 2k Poly Haven CC0-1.0 assets.
  4. Auto-tuned parallel Blender worker pool -> indexed tar chunks -> O(1) resume verification.
  5. Modern PyTorch BF16 teacher distillation + QAT + dynamo ONNX export + ORT quant_pre_process.
"""

from __future__ import annotations

import argparse
import os
import shutil
import subprocess
import sys
import time
import urllib.parse
import urllib.request
from pathlib import Path
from typing import Any

from macrodoc_dev.cleanroom.colab.colab_pipeline_stages import (
    ColabContext,
    build_cloud_manifest,
    build_val_holdout,
    run_corpus_only_stage,
    run_patch_labels_stage,
    run_render_stage,
    run_train_and_finalize,
)
from macrodoc_dev.cleanroom.core.ml_pipeline_common import (
    TelemetryLogger,
    atomic_write_json,
    cleanup_stale_tmps,
    probe_hardware,
    sha256_file,
)
from macrodoc_dev.paths import python_src_root

# renovate: datasource=custom.endoflife-lts depName=blender versioning=semver
BLENDER_VERSION = "5.2.5"
BLENDER_ARCHIVE = f"blender-{BLENDER_VERSION}-linux-x64.tar.xz"
BLENDER_URL = (
    "https://download.blender.org/release/"
    f"Blender{BLENDER_VERSION.rpartition('.')[0]}/{BLENDER_ARCHIVE}"
)
BLENDER_SHA256 = "6a93f1316ea794dec3027129fbc05f48b368184be25a8f993dd0301a6020a204"

# renovate: datasource=github-releases depName=typst/typst
TYPST_VERSION = "v0.15.1"
TYPST_URL = (
    "https://github.com/typst/typst/releases/download/"
    f"{TYPST_VERSION}/typst-x86_64-unknown-linux-musl.tar.xz"
)
TYPST_SHA256 = "a6d077d0a95eed5a2eba715b2dae06be954f624ccbf85758a03f389ded33118c"

BLENDER_GPU_PROBE = """import bpy
prefs = bpy.context.preferences.addons['cycles'].preferences
chosen = None
for b in ('OPTIX', 'CUDA'):
    try:
        prefs.compute_device_type = b
        prefs.get_devices()
        devs = [d for d in prefs.devices if d.type == b]
        if devs:
            chosen = (b, len(devs))
            break
    except Exception:
        pass
assert chosen is not None, 'No OPTIX or CUDA Cycles device found'
print('BLENDER_GPU_OK', bpy.app.version_string, chosen, flush=True)
"""


def _run_quiet_on_success(cmd: list[str], *, env: dict[str, str] | None = None, label: str) -> None:
    proc = subprocess.run(cmd, env=env, capture_output=True, text=True, check=False)
    if proc.returncode != 0:
        sys.stderr.write(f"FAIL: {label} exited {proc.returncode}\n")
        if proc.stdout:
            sys.stderr.write(proc.stdout[-4000:] + "\n")
        if proc.stderr:
            sys.stderr.write(proc.stderr[-4000:] + "\n")
        raise subprocess.CalledProcessError(proc.returncode, cmd, proc.stdout, proc.stderr)


def download_verified(url: str, expected_sha256: str, dest: Path) -> Path:
    parsed = urllib.parse.urlsplit(url)
    if parsed.scheme not in ("https", "http"):
        raise ValueError(f"Refusing download with disallowed URL scheme {parsed.scheme!r}: {url}")
    dest.parent.mkdir(parents=True, exist_ok=True)
    if dest.is_file() and sha256_file(dest) == expected_sha256:
        return dest
    tmp = dest.with_name(f".{dest.name}.tmp.{os.getpid()}")
    try:
        if shutil.which("curl"):
            subprocess.run(["curl", "-fsSL", "-o", str(tmp), url], check=True)
        else:
            opener = urllib.request.build_opener(
                urllib.request.HTTPHandler(),
                urllib.request.HTTPSHandler(),
            )
            with opener.open(url, timeout=120) as resp, tmp.open("wb") as out:
                shutil.copyfileobj(resp, out)
        got = sha256_file(tmp)
        if got != expected_sha256:
            raise RuntimeError(f"SHA-256 mismatch for {url}: expected {expected_sha256}, got {got}")
        os.replace(tmp, dest)
        return dest
    finally:
        tmp.unlink(missing_ok=True)


def ensure_nvidia_cuda() -> str:
    if not shutil.which("nvidia-smi"):
        raise RuntimeError("FAIL: nvidia-smi not found; refusing non-GPU Colab execution")
    gpu_info = subprocess.check_output(
        ["nvidia-smi", "--query-gpu=name,memory.total,driver_version", "--format=csv,noheader"],
        text=True,
    ).strip()
    if not gpu_info:
        raise RuntimeError("FAIL: nvidia-smi reported no GPU")
    print(f"[colab] NVIDIA GPU: {gpu_info}", flush=True)

    subprocess.run(
        [
            sys.executable,
            "-c",
            "import torch; assert torch.cuda.is_available(), 'CUDA unavailable in PyTorch'; "
            "print('[colab] PyTorch:', torch.__version__, 'CUDA:', torch.cuda.get_device_name(0), "
            "'bf16=', torch.cuda.is_bf16_supported(), flush=True)",
        ],
        check=True,
    )
    return gpu_info


def ensure_python_packages() -> None:
    required = ["onnx", "onnxscript", "onnxruntime", "numpy", "PIL", "yaml"]
    missing = []
    for mod in required:
        rc = subprocess.run(
            [sys.executable, "-c", f"import {mod}"], capture_output=True, check=False
        ).returncode
        if rc != 0:
            missing.append("pillow" if mod == "PIL" else ("pyyaml" if mod == "yaml" else mod))
    if missing:
        print(f"[colab] Installing Python deps: {missing}", flush=True)
        _run_quiet_on_success(
            [sys.executable, "-m", "pip", "install", "-q", *missing],
            label="pip install",
        )


def ensure_typst_and_cjk_fonts(tools_dir: Path) -> tuple[Path, str]:
    typst_bin = tools_dir / "typst" / "typst"
    if not (typst_bin.is_file() and os.access(typst_bin, os.X_OK)):
        archive = download_verified(TYPST_URL, TYPST_SHA256, tools_dir / "typst-linux-x64.tar.xz")
        unpack = tools_dir / "typst-unpack"
        shutil.rmtree(unpack, ignore_errors=True)
        unpack.mkdir(parents=True, exist_ok=True)
        subprocess.run(["tar", "-xJf", str(archive), "-C", str(unpack)], check=True)
        cand = next(unpack.rglob("typst"), None)
        if not cand or not cand.is_file():
            raise RuntimeError("FAIL: unpacked typst archive missing typst binary")
        typst_bin.parent.mkdir(parents=True, exist_ok=True)
        shutil.move(str(cand), str(typst_bin))
        typst_bin.chmod(0o755)
        shutil.rmtree(unpack, ignore_errors=True)

    cjk_dir = Path("/usr/share/fonts/opentype/noto")
    if not (cjk_dir.is_dir() and any(cjk_dir.glob("*CJK*"))):
        print("[colab] Installing SIL OFL-1.1 fonts-noto-cjk...", flush=True)
        apt_env = {**os.environ, "DEBIAN_FRONTEND": "noninteractive"}
        _run_quiet_on_success(
            ["apt-get", "update", "-qq"], env=apt_env, label="apt-get update (noto-cjk)"
        )
        _run_quiet_on_success(
            ["apt-get", "install", "-y", "-qq", "--no-install-recommends", "fonts-noto-cjk"],
            env=apt_env,
            label="apt-get install fonts-noto-cjk",
        )

    font_path = "/usr/share/fonts"
    out = subprocess.check_output(
        [str(typst_bin), "fonts", "--ignore-system-fonts", "--font-path", font_path],
        text=True,
    )
    for req_font in ("Noto Sans CJK SC", "Noto Sans CJK JP", "Noto Sans CJK KR"):
        if req_font not in out:
            raise RuntimeError(f"FAIL: Typst missing {req_font} under {font_path}")
    print(f"[colab] Typst + CJK fonts verified ({typst_bin})", flush=True)
    return typst_bin, font_path


def ensure_blender_5_2_gpu(tools_dir: Path) -> Path:
    blender_bin = tools_dir / f"blender-{BLENDER_VERSION}" / "blender"
    if not (blender_bin.is_file() and os.access(blender_bin, os.X_OK)):
        archive = download_verified(BLENDER_URL, BLENDER_SHA256, tools_dir / BLENDER_ARCHIVE)
        target = tools_dir / f"blender-{BLENDER_VERSION}"
        tmp_dir = tools_dir / "blender-unpack"
        shutil.rmtree(tmp_dir, ignore_errors=True)
        tmp_dir.mkdir(parents=True, exist_ok=True)
        subprocess.run(["tar", "-xJf", str(archive), "-C", str(tmp_dir)], check=True)
        roots = [p for p in tmp_dir.iterdir() if p.is_dir()]
        if len(roots) != 1:
            raise RuntimeError(f"Unexpected Blender archive layout under {tmp_dir}: {roots}")
        shutil.rmtree(target, ignore_errors=True)
        roots[0].replace(target)
        shutil.rmtree(tmp_dir, ignore_errors=True)

    if shutil.which("ldd"):
        ldd_out = subprocess.run(
            ["ldd", str(blender_bin)], capture_output=True, text=True, check=False
        ).stdout
        if "not found" in ldd_out:
            print(
                "[colab] Installing Blender runtime X11/GL shared library dependencies...",
                flush=True,
            )
            apt_env = {**os.environ, "DEBIAN_FRONTEND": "noninteractive"}
            _run_quiet_on_success(
                ["apt-get", "update", "-qq"], env=apt_env, label="apt-get update (blender deps)"
            )
            _run_quiet_on_success(
                [
                    "apt-get",
                    "install",
                    "-y",
                    "-qq",
                    "--no-install-recommends",
                    "libxkbcommon0",
                    "libxxf86vm1",
                    "libxfixes3",
                    "libxi6",
                    "libsm6",
                    "libgl1",
                    "libegl1",
                ],
                env=apt_env,
                label="apt-get install blender GL deps",
            )

    subprocess.run(
        [str(blender_bin), "--background", "--factory-startup", "--python-expr", BLENDER_GPU_PROBE],
        check=True,
    )
    return blender_bin


def _parse_colab_args() -> argparse.Namespace:
    parser = argparse.ArgumentParser(
        description="Remote Colab Cycles+PyTorch clean-room training orchestrator"
    )
    parser.add_argument("--work-dir", type=Path, default=Path("/content/macrodoc-cleanroom"))
    parser.add_argument("--out-dir", type=Path, default=Path("/content/macrodoc-cleanroom/out"))
    parser.add_argument("--state-dir", type=Path, default=None)
    parser.add_argument("--gpu", default="L4")
    parser.add_argument("--cu-rate", type=float, default=None)
    parser.add_argument("--docs", type=int, default=4000)
    parser.add_argument("--scenes", type=int, default=12000)
    parser.add_argument("--samples", type=int, default=24)
    parser.add_argument("--seed", type=int, default=20261213)
    parser.add_argument("--workers", type=str, default="auto")
    parser.add_argument("--chunk-size", type=int, default=256)
    parser.add_argument("--chunk-start", type=int, default=None)
    parser.add_argument("--chunk-end", type=int, default=None)
    parser.add_argument("--compress-level", type=int, default=1)
    parser.add_argument("--resume", dest="resume", action="store_true", default=True)
    parser.add_argument("--no-resume", dest="resume", action="store_false")
    parser.add_argument("--max-hours", type=float, default=22.0)
    parser.add_argument("--telemetry-jsonl", type=Path, default=None)
    parser.add_argument("--smoke", action="store_true")
    parser.add_argument("--cloud-gates", action="store_true")
    parser.add_argument("--respect-counts", action="store_true")
    parser.add_argument(
        "--stage", choices=("all", "corpus", "render", "train", "patch-labels"), default="all"
    )
    parser.add_argument("--compile", dest="compile_model", action="store_true", default=None)
    parser.add_argument("--no-compile", dest="compile_model", action="store_false")
    parser.add_argument("--packed-cache", dest="packed_cache", action="store_true", default=True)
    parser.add_argument("--no-packed-cache", dest="packed_cache", action="store_false")
    parser.add_argument(
        "--distill-teacher", dest="distill_teacher", action="store_true", default=False
    )
    parser.add_argument("--no-distill-teacher", dest="distill_teacher", action="store_false")
    parser.add_argument("--qat", dest="qat", action="store_true", default=False)
    parser.add_argument("--no-qat", dest="qat", action="store_false")
    parser.add_argument("--docseg-input-channels", type=int, choices=(3, 4), default=4)
    parser.add_argument(
        "--export-precision", choices=("auto", "int8", "fp16", "both"), default="both"
    )
    parser.add_argument("--asset-catalog", choices=("core", "expanded"), default="core")
    parser.add_argument("--docseg-epochs", type=int, default=None)
    parser.add_argument("--docseg-teacher-epochs", type=int, default=None)
    parser.add_argument("--docseg-qat-epochs", type=int, default=None)
    parser.add_argument("--docseg-batch-size", type=int, default=None)
    parser.add_argument("--docseg-lr", type=float, default=None)
    parser.add_argument("--uvdoc-epochs", type=int, default=None)
    parser.add_argument("--uvdoc-teacher-epochs", type=int, default=None)
    parser.add_argument("--uvdoc-qat-epochs", type=int, default=None)
    parser.add_argument("--uvdoc-batch-size", type=int, default=None)
    parser.add_argument("--uvdoc-lr", type=float, default=None)
    return parser.parse_args()


def _init_colab_context(args: argparse.Namespace, t_pipe0: float) -> ColabContext:
    work_dir = args.work_dir.resolve()
    out_dir = args.out_dir.resolve()
    state_dir = (args.state_dir or (work_dir / "state")).resolve()
    tools_dir = work_dir / "tools"
    datasets_dir = work_dir / "datasets"
    assets_dir = datasets_dir / "cc0-assets"
    corpus_dir = datasets_dir / "typst-corpus"
    scene_dir = datasets_dir / "MacroDoc-Synth3D-CC0"
    ckpt_dir = work_dir / "checkpoints"
    bcache = work_dir / "blender-cache"
    telemetry_path = args.telemetry_jsonl or (out_dir / "telemetry.jsonl")

    for d in (
        tools_dir,
        assets_dir,
        corpus_dir,
        scene_dir,
        ckpt_dir,
        out_dir,
        state_dir,
        bcache / "config",
        bcache / "tmp",
    ):
        d.mkdir(parents=True, exist_ok=True)
    cleanup_stale_tmps(work_dir)

    if args.smoke and not args.respect_counts:
        docs_count = min(args.docs, 32)
        scenes_count = min(args.scenes, 32)
        samples = min(args.samples, 8)
        effective_chunk_size = min(args.chunk_size, 8)
    else:
        docs_count = args.docs
        scenes_count = args.scenes
        samples = args.samples
        effective_chunk_size = args.chunk_size

    cpu_only_stage = args.stage in ("corpus", "patch-labels")
    if cpu_only_stage:
        gpu_info = "CPU-only (zero GPU CU burn)"
        print(
            f"[colab] Stage '{args.stage}' does not require CUDA GPU; running on CPU runtime.",
            flush=True,
        )
    else:
        gpu_info = ensure_nvidia_cuda()
        ensure_python_packages()
    hw = probe_hardware(work_dir)
    print(f"[colab] Hardware probe: {hw}", flush=True)

    run_env = os.environ.copy()
    run_env["PYTHONPATH"] = str(python_src_root())
    return ColabContext(
        args=args,
        t_pipe0=t_pipe0,
        work_dir=work_dir,
        out_dir=out_dir,
        state_dir=state_dir,
        abort_file=state_dir / "abort.request",
        heartbeat_json=state_dir / "heartbeat.json",
        scripts_dir=python_src_root(),
        tools_dir=tools_dir,
        datasets_dir=datasets_dir,
        assets_dir=assets_dir,
        corpus_dir=corpus_dir,
        scene_dir=scene_dir,
        ckpt_dir=ckpt_dir,
        bcache=bcache,
        telemetry_path=telemetry_path,
        docs_count=docs_count,
        scenes_count=scenes_count,
        samples=samples,
        effective_chunk_size=effective_chunk_size,
        gpu_info=gpu_info,
        hw=hw,
        env=run_env,
        telemetry=TelemetryLogger(telemetry_path, gpu_tier=args.gpu, cu_rate=args.cu_rate),
    )


def main() -> int:
    t_pipe0 = time.monotonic()
    args = _parse_colab_args()
    ctx = _init_colab_context(args, t_pipe0)
    ctx.hb("running", "init")

    if args.stage == "corpus":
        return run_corpus_only_stage(ctx, ensure_typst_and_cjk_fonts)
    if args.stage == "patch-labels":
        return run_patch_labels_stage(ctx)

    render_summary: dict[str, Any] | None = None
    resume_self_check: dict[str, Any] | None = None
    if args.stage in ("all", "render"):
        rc, render_summary, resume_self_check = run_render_stage(
            ctx, ensure_typst_and_cjk_fonts, ensure_blender_5_2_gpu
        )
        if rc is not None:
            return rc

    if ctx.check_pause("val_holdout"):
        return 42
    ctx.hb("running", "val_holdout")
    holdout_info = build_val_holdout(
        ctx.scene_dir,
        ctx.out_dir / "val_holdout",
        max_shards=16 if args.smoke else 64,
        seed=args.seed,
        samples=ctx.samples,
        docs_count=ctx.docs_count,
    )
    print(f"[colab] Stratified local verification holdout built: {holdout_info}", flush=True)

    if args.stage == "render":
        manifest = build_cloud_manifest(
            ctx,
            stage="render",
            render_summary=render_summary,
            resume_self_check=resume_self_check,
            holdout_info=holdout_info,
        )
        atomic_write_json(ctx.out_dir / "cloud_run_manifest.json", manifest)
        ctx.hb("complete", "render_complete")
        print(f"[colab] Render stage COMPLETE -> {ctx.out_dir}", flush=True)
        return 0

    return run_train_and_finalize(
        ctx,
        render_summary=render_summary,
        resume_self_check=resume_self_check,
        holdout_info=holdout_info,
    )


if __name__ == "__main__":
    raise SystemExit(main())
