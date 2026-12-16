#!/usr/bin/env python3
# SPDX-License-Identifier: MPL-2.0
"""Hardware probing, runtime telemetry, and storage re-exports for clean-room ML pipelines.

Storage primitives live in `ml_storage.py`. Heavy PyTorch and ONNX Runtime utilities live in
`macrodoc_dev.cleanroom.train.{ml_train_utils,ml_ort_utils}` so Blender's bundled Python 3.11
and pure-Nix CLI checks import this module without touching PyTorch or ORT.
"""

from __future__ import annotations

import contextlib
import json
import os
import platform
import shutil
import subprocess
import threading
import time
from dataclasses import dataclass
from pathlib import Path
from typing import Any

from macrodoc_dev.cleanroom.core.ml_storage import (
    BANNED_PROVENANCE_TOKENS,
    CHUNK_MANIFEST_SCHEMA_VERSION,
    LABEL_OVERRIDE_SCHEMA_VERSION,
    SOURCE_MTIME,
    SOURCE_ZIP_DATETIME,
    ChunkBlockSampler,
    ChunkTarSpec,
    ChunkTarWriter,
    LabelOverrideStore,
    ShardDatasetIndex,
    ShardMetadata,
    ShardReader,
    ShardRef,
    _compute_record_layout,
    atomic_write_bytes,
    atomic_write_json,
    atomic_write_text,
    cleanup_stale_tmps,
    compute_record_layout,
    derive_seed,
    encode_npz_bytes,
    pread_all,
    pwrite_all,
    repo_root,
    sha256_file,
    verify_chunk_complete,
)

# Single authoritative fallback CU/hr table shared by TelemetryLogger and ColabSupervisor.
# Live server-reported rates from `colab usage` override this table when available.
GPU_CU_PER_HOUR: dict[str, float] = {
    "NONE": 0.07,
    "CPU": 0.07,
    "T4": 1.96,
    "L4": 3.5,
    "G4": 9.5,
    "A100": 11.77,
    "H100": 19.0,
}

__all__ = [
    "BANNED_PROVENANCE_TOKENS",
    "CHUNK_MANIFEST_SCHEMA_VERSION",
    "GPU_CU_PER_HOUR",
    "LABEL_OVERRIDE_SCHEMA_VERSION",
    "SOURCE_MTIME",
    "SOURCE_ZIP_DATETIME",
    "ChunkBlockSampler",
    "ChunkTarSpec",
    "ChunkTarWriter",
    "LabelOverrideStore",
    "ShardDatasetIndex",
    "ShardMetadata",
    "ShardReader",
    "ShardRef",
    "TelemetryEvent",
    "TelemetryLogger",
    "_compute_record_layout",
    "atomic_write_bytes",
    "atomic_write_json",
    "atomic_write_text",
    "cleanup_stale_tmps",
    "compute_record_layout",
    "derive_seed",
    "encode_npz_bytes",
    "pread_all",
    "probe_hardware",
    "pwrite_all",
    "query_runtime_telemetry",
    "repo_root",
    "resolve_auto_workers",
    "sha256_file",
    "verify_chunk_complete",
    "write_heartbeat",
]


def _linux_shm_dir() -> Path:
    return Path(os.sep, "dev", "shm")


def _query_shm_free_gb() -> tuple[float, bool]:
    shm_path = _linux_shm_dir()
    if not (shm_path.is_dir() and os.access(shm_path, os.W_OK)):
        return 0.0, False
    try:
        free_gb = shutil.disk_usage(shm_path).free / float(1024**3)
    except OSError:
        return 0.0, False
    return free_gb, free_gb >= 0.25


def _read_linux_meminfo_gb() -> tuple[float, float]:
    total_gb = 0.0
    avail_gb = 0.0
    meminfo = Path("/proc/meminfo")
    if not meminfo.is_file():
        return total_gb, avail_gb
    for line in meminfo.read_text(encoding="utf-8", errors="ignore").splitlines():
        if line.startswith("MemTotal:"):
            kb = int(line.split()[1])
            total_gb = kb / (1024.0 * 1024.0)
        elif line.startswith("MemAvailable:"):
            kb = int(line.split()[1])
            avail_gb = kb / (1024.0 * 1024.0)
    return total_gb, avail_gb


def _read_darwin_mem_gb() -> tuple[float, float]:
    try:
        total_b = int(
            subprocess.check_output(["/usr/sbin/sysctl", "-n", "hw.memsize"], text=True).strip()
        )
        total_gb = total_b / float(1024**3)
        avail_gb = max(4.0, total_gb * 0.5)
    except (OSError, ValueError, subprocess.SubprocessError):
        return 16.0, 8.0
    else:
        return total_gb, avail_gb


def _query_nvidia_gpu_info() -> tuple[str, float]:
    if platform.system() != "Linux" or not shutil.which("nvidia-smi"):
        return ("Apple-Metal" if platform.system() == "Darwin" else "unknown"), 0.0
    try:
        out = subprocess.check_output(
            ["nvidia-smi", "--query-gpu=name,memory.total", "--format=csv,noheader,nounits"],
            text=True,
            timeout=5,
        ).strip()
        if out:
            parts = [p.strip() for p in out.splitlines()[0].split(",")]
            if len(parts) >= 2:
                return parts[0], float(parts[1]) / 1024.0
    except (OSError, ValueError, subprocess.SubprocessError):
        return "unknown", 0.0
    return "unknown", 0.0


def probe_hardware(work_dir: Path | None = None) -> dict[str, Any]:
    """Probe CPU cores, free RAM, `/dev/shm`, disk headroom, and NVIDIA GPU VRAM."""
    work = Path(work_dir) if work_dir is not None else Path.cwd()
    work.mkdir(parents=True, exist_ok=True)
    sys_name = platform.system()
    cpu_count = int(os.cpu_count() or 2)
    if sys_name == "Linux":
        ram_total_gb, ram_avail_gb = _read_linux_meminfo_gb()
    elif sys_name == "Darwin":
        ram_total_gb, ram_avail_gb = _read_darwin_mem_gb()
    else:
        ram_total_gb, ram_avail_gb = 16.0, 8.0

    shm_free_gb, shm_writable = _query_shm_free_gb()
    disk_free_gb = shutil.disk_usage(work).free / float(1024**3)
    gpu_name, gpu_vram_gb = _query_nvidia_gpu_info()

    return {
        "platform": sys_name,
        "arch": platform.machine(),
        "cpu_count": cpu_count,
        "ram_total_gb": round(ram_total_gb, 2),
        "ram_avail_gb": round(ram_avail_gb, 2),
        "shm_free_gb": round(shm_free_gb, 2),
        "shm_writable": shm_writable,
        "disk_free_gb": round(disk_free_gb, 2),
        "gpu_name": gpu_name,
        "gpu_vram_gb": round(gpu_vram_gb, 2),
    }


def resolve_auto_workers(
    requested: str | int,
    hw: dict[str, Any],
    num_chunks: int,
) -> int:
    """Auto-tune parallel Blender worker count from CPU, RAM, VRAM, and pending chunks."""
    chunks_cap = max(1, int(num_chunks))
    if isinstance(requested, str):
        req_str = requested.strip().lower()
        if req_str != "auto":
            val = int(req_str)
            if val < 1:
                raise ValueError(f"--workers must be >= 1 or 'auto', got {requested!r}")
            return min(val, chunks_cap)
    else:
        val = int(requested)
        if val < 1:
            raise ValueError(f"--workers must be >= 1 or 'auto', got {requested!r}")
        return min(val, chunks_cap)

    cpu = max(1, int(hw.get("cpu_count", 2)))
    ram_avail = float(hw.get("ram_avail_gb", 8.0))
    gpu_vram = float(hw.get("gpu_vram_gb", 0.0))
    disk_free = float(hw.get("disk_free_gb", 20.0))
    shm_ok = bool(hw.get("shm_writable", False))
    plat = str(hw.get("platform", ""))

    if plat == "Linux":
        if gpu_vram >= 36.0 and ram_avail >= 48.0:
            cpu_cap = max(1, cpu - 1)
            ram_cap = max(1, int(ram_avail // 3.0))
            vram_cap = max(1, int(gpu_vram // 2.6))
            workers = min(12, cpu_cap, ram_cap, vram_cap)
        elif gpu_vram >= 20.0:
            cpu_cap = max(2, int(cpu * 0.75))
            ram_cap = max(1, int(ram_avail // 3.0))
            vram_cap = max(1, int(gpu_vram // 2.4))
            workers = min(8, cpu_cap, ram_cap, vram_cap)
        else:
            cpu_cap = max(1, cpu // 2)
            ram_cap = max(1, int(ram_avail // 3.5))
            vram_cap = max(1, int(gpu_vram // 3.5)) if gpu_vram > 0 else 1
            workers = min(6, cpu_cap, ram_cap, vram_cap)
        if (not shm_ok) and disk_free < 16.0:
            workers = 1
        if gpu_vram >= 20.0 and cpu >= 4 and ram_avail >= 10.0 and chunks_cap >= 2:
            workers = max(2, workers)
        return max(1, min(workers, chunks_cap))

    if plat == "Darwin":
        workers = min(2, max(1, cpu // 4), max(1, int(ram_avail // 4.0)))
        return max(1, min(workers, chunks_cap))

    return 1


def _query_nvidia_telemetry() -> tuple[float, float, float]:
    if platform.system() != "Linux" or not shutil.which("nvidia-smi"):
        return 0.0, 0.0, 0.0
    try:
        out = subprocess.check_output(
            [
                "nvidia-smi",
                "--query-gpu=utilization.gpu,memory.used,memory.total",
                "--format=csv,noheader,nounits",
            ],
            text=True,
            timeout=3,
        ).strip()
        if out:
            parts = [p.strip() for p in out.splitlines()[0].split(",")]
            if len(parts) >= 3:
                return float(parts[0]), float(parts[1]), float(parts[2])
    except (OSError, ValueError, subprocess.SubprocessError):
        return 0.0, 0.0, 0.0
    return 0.0, 0.0, 0.0


def query_runtime_telemetry(work_dir: Path) -> dict[str, Any]:
    """Non-fatal live GPU/CPU/disk/shm telemetry snapshot."""
    work = Path(work_dir)
    disk_free_bytes = 0
    disk_free_gb = 0.0
    if work.exists():
        with contextlib.suppress(OSError):
            du = shutil.disk_usage(work)
            disk_free_bytes = int(du.free)
            disk_free_gb = round(du.free / float(1024**3), 2)
    shm_free_gb, _ = _query_shm_free_gb()
    shm_free_gb = round(shm_free_gb, 2)
    cpu_load_1m = 0.0
    with contextlib.suppress(OSError):
        cpu_load_1m = round(float(os.getloadavg()[0]), 2)
    gpu_util_pct, vram_used_mb, vram_total_mb = _query_nvidia_telemetry()
    return {
        "gpu_util_pct": gpu_util_pct,
        "vram_used_mb": round(vram_used_mb, 1),
        "vram_total_mb": round(vram_total_mb, 1),
        "cpu_load_1m": cpu_load_1m,
        "disk_free_bytes": disk_free_bytes,
        "disk_free_gb": disk_free_gb,
        "shm_free_gb": shm_free_gb,
    }


def write_heartbeat(state_dir: Path, payload: dict[str, Any]) -> None:
    """Atomically write `heartbeat.json` and append one JSONL line to `heartbeat.jsonl`."""
    sdir = Path(state_dir)
    sdir.mkdir(parents=True, exist_ok=True)
    rec = {"ts": time.strftime("%Y-%m-%dT%H:%M:%SZ", time.gmtime()), **payload}
    atomic_write_json(sdir / "heartbeat.json", rec)
    with (sdir / "heartbeat.jsonl").open("a", encoding="utf-8") as f:
        f.write(json.dumps(rec) + "\n")
        f.flush()


@dataclass(frozen=True)
class TelemetryEvent:
    event: str
    stage: str
    scenes_done: int = 0
    scenes_total: int = 0
    session_scenes_done: int | None = None
    active_workers: int = 0
    work_dir: Path | None = None
    extra: dict[str, Any] | None = None


class TelemetryLogger:
    """Appends structured JSONL stage progress and prints single-line human summaries."""

    def __init__(
        self,
        jsonl_path: Path | None = None,
        gpu_tier: str = "L4",
        cu_rate: float | None = None,
    ) -> None:
        self.jsonl_path = Path(jsonl_path) if jsonl_path is not None else None
        self.gpu_tier = gpu_tier.upper()
        self.cu_rate = (
            float(cu_rate)
            if (cu_rate is not None and cu_rate >= 0.0)
            else float(GPU_CU_PER_HOUR.get(self.gpu_tier, 3.5))
        )
        self._lock = threading.Lock()
        self._start = time.monotonic()
        if self.jsonl_path is not None:
            self.jsonl_path.parent.mkdir(parents=True, exist_ok=True)

    def emit(self, ev: TelemetryEvent) -> dict[str, Any]:
        elapsed = max(1e-6, time.monotonic() - self._start)
        rate_scenes = (
            int(ev.scenes_done) if ev.session_scenes_done is None else int(ev.session_scenes_done)
        )
        sps = float(rate_scenes) / elapsed if rate_scenes > 0 else 0.0
        remaining = max(0, int(ev.scenes_total) - int(ev.scenes_done))
        eta_sec = (remaining / sps) if (sps > 0.0 and remaining > 0) else 0.0
        est_cu = (elapsed / 3600.0) * self.cu_rate

        shm_raw, _ = _query_shm_free_gb()
        shm_free_gb = round(shm_raw, 2)
        disk_free_gb = 0.0
        if ev.work_dir is not None and ev.work_dir.exists():
            with contextlib.suppress(OSError):
                disk_free_gb = round(shutil.disk_usage(ev.work_dir).free / float(1024**3), 2)

        rec: dict[str, Any] = {
            "ts": time.strftime("%Y-%m-%dT%H:%M:%SZ", time.gmtime()),
            "event": ev.event,
            "stage": ev.stage,
            "elapsed_sec": round(elapsed, 2),
            "scenes_done": int(ev.scenes_done),
            "scenes_total": int(ev.scenes_total),
            "scenes_per_sec": round(sps, 3),
            "eta_sec": round(eta_sec, 1),
            "active_workers": int(ev.active_workers),
            "shm_free_gb": shm_free_gb,
            "disk_free_gb": disk_free_gb,
            "est_cu_burn": round(est_cu, 4),
        }
        if ev.extra:
            rec.update(ev.extra)

        with self._lock:
            if self.jsonl_path is not None:
                with self.jsonl_path.open("a", encoding="utf-8") as f:
                    f.write(json.dumps(rec) + "\n")
                    f.flush()
            print(
                f"[telemetry] {ev.stage}/{ev.event}: {ev.scenes_done}/{ev.scenes_total} "
                f"({sps:.2f} scenes/s, eta={eta_sec:.0f}s, workers={ev.active_workers}, "
                f"shm={shm_free_gb:.2f}GiB, disk={disk_free_gb:.1f}GiB, est_cu={est_cu:.4f})",
                flush=True,
            )
        return rec
