#!/usr/bin/env python3
# SPDX-License-Identifier: MPL-2.0
"""Auto-tuned parallel Blender Cycles worker pool with O(1) resumable chunk manifests."""

from __future__ import annotations

import argparse
import codecs
import contextlib
import json
import os
import queue
import select
import signal
import subprocess
import sys
import threading
import time
from collections.abc import Callable
from dataclasses import dataclass, field
from pathlib import Path
from types import FrameType
from typing import Any

from macrodoc_dev.blender import resolve_blender_bin as _resolve_blender_path, scrubbed_blender_env
from macrodoc_dev.cleanroom.core.ml_pipeline_common import (
    TelemetryEvent,
    TelemetryLogger,
    atomic_write_json,
    cleanup_stale_tmps,
    probe_hardware,
    query_runtime_telemetry,
    repo_root,
    resolve_auto_workers,
    verify_chunk_complete,
)


@dataclass(frozen=True)
class RenderPoolConfig:
    blender_bin: str
    scene_dir: Path
    corpus_dir: Path
    assets_dir: Path
    start: int
    count: int
    seed: int
    samples: int
    physics_level: str
    compact_shards: bool
    storage_format: str
    chunk_size: int
    workers: str
    compress_level: int
    require_gpu: bool
    allow_cpu: bool
    resume: bool
    max_hours: float | None
    gpu_tier: str
    telemetry_jsonl: Path | None
    summary_out: Path | None
    abort_file: Path | None = None
    heartbeat_json: Path | None = None
    chunk_start: int | None = None
    chunk_end: int | None = None
    cu_rate: float | None = None


@dataclass
class _WorkerStreamState:
    pending: str = ""
    decoder: codecs.IncrementalDecoder = field(
        default_factory=lambda: codecs.getincrementaldecoder("utf-8")("replace")
    )
    tail_lines: list[str] = field(default_factory=list)

    def reset(self) -> None:
        self.pending = ""
        self.decoder = codecs.getincrementaldecoder("utf-8")("replace")
        self.tail_lines.clear()

    def push_tail(self, line: str) -> None:
        self.tail_lines.append(line)
        if len(self.tail_lines) > 40:
            self.tail_lines.pop(0)


def resolve_blender_bin(explicit: str | None = None) -> str:
    found = _resolve_blender_path(explicit)
    if found is not None:
        return str(found)
    raise FileNotFoundError("Blender binary not found; pass --blender-bin or run 'm-train setup'")


def _plan_chunks(
    cfg: RenderPoolConfig, chunks_dir: Path
) -> tuple[int, list[tuple[int, int, int]], list[tuple[int, int, int]], list[tuple[int, int, int]]]:
    effective_chunk_size = max(1, int(cfg.chunk_size))
    full_specs: list[tuple[int, int, int]] = []
    aligned = (cfg.start % effective_chunk_size) == 0
    for idx_in_range, c_start in enumerate(
        range(cfg.start, cfg.start + cfg.count, effective_chunk_size)
    ):
        c_cnt = min(effective_chunk_size, (cfg.start + cfg.count) - c_start)
        cid = (c_start // effective_chunk_size) if aligned else idx_in_range
        full_specs.append((cid, c_start, c_cnt))

    if cfg.chunk_start is not None or cfg.chunk_end is not None:
        c_lo = 0 if cfg.chunk_start is None else max(0, int(cfg.chunk_start))
        default_hi = (max(s[0] for s in full_specs) + 1) if full_specs else 0
        c_hi = default_hi if cfg.chunk_end is None else int(cfg.chunk_end)
        chunk_specs = [s for s in full_specs if c_lo <= s[0] < c_hi]
    else:
        chunk_specs = full_specs

    skipped_chunks: list[tuple[int, int, int]] = []
    pending_chunks: list[tuple[int, int, int]] = []
    if cfg.storage_format == "chunks" and cfg.resume:
        for chunk_id, c_start, c_cnt in chunk_specs:
            ok, _ = verify_chunk_complete(
                chunks_dir,
                chunk_id,
                expected_start=c_start,
                expected_count=c_cnt,
                expected_seed=cfg.seed,
                verify_sha256=True,
            )
            if ok:
                skipped_chunks.append((chunk_id, c_start, c_cnt))
            else:
                pending_chunks.append((chunk_id, c_start, c_cnt))
    else:
        pending_chunks = list(chunk_specs)
    return effective_chunk_size, chunk_specs, skipped_chunks, pending_chunks


def _sum_tar_bytes(chunks_dir: Path) -> int:
    if not chunks_dir.is_dir():
        return 0
    return sum(p.stat().st_size for p in chunks_dir.glob("chunk_*.tar") if p.is_file())


class _RenderPoolRunner:
    CHUNK_INACTIVITY_TIMEOUT_SEC = 900.0
    READY_TIMEOUT_SEC = 300.0
    MAX_CHUNK_RETRIES = 2
    MAX_SLOT_RESPAWNS = 3

    def __init__(
        self,
        cfg: RenderPoolConfig,
        *,
        hw: dict[str, Any],
        effective_chunk_size: int,
        chunk_specs: list[tuple[int, int, int]],
        skipped_chunks: list[tuple[int, int, int]],
        pending_chunks: list[tuple[int, int, int]],
        t0: float,
    ) -> None:
        self.cfg = cfg
        self.hw = hw
        self.t0 = t0
        self.scene_dir = Path(cfg.scene_dir)
        self.chunks_dir = self.scene_dir / "chunks"
        self.render_script = (
            Path(__file__).resolve().parents[1] / "blender" / "blender_origami_cloth_render.py"
        )
        self.effective_chunk_size = effective_chunk_size
        self.chunk_specs = chunk_specs
        self.skipped_chunks = skipped_chunks
        self.pending_chunks = pending_chunks
        self.target_scenes_total = sum(c[2] for c in chunk_specs)
        self.scenes_skipped = sum(c[2] for c in skipped_chunks)
        self.scenes_done = self.scenes_skipped
        self.telemetry = TelemetryLogger(
            cfg.telemetry_jsonl, gpu_tier=cfg.gpu_tier, cu_rate=cfg.cu_rate
        )
        self.num_workers = (
            resolve_auto_workers(cfg.workers, hw, len(pending_chunks)) if pending_chunks else 0
        )

        default_bcache = str(repo_root() / ".direnv" / "cache" / "blender" / "config")
        self.base_bcache = Path(os.environ.get("BLENDER_USER_CONFIG", default_bcache)).parent
        self.work_queue: queue.Queue[tuple[int, int, int]] = queue.Queue()
        for spec in pending_chunks:
            self.work_queue.put(spec)

        self.active_procs: set[subprocess.Popen[bytes]] = set()
        self.proc_lock = threading.Lock()
        self.stop_event = threading.Event()
        self.pause_event = threading.Event()
        self.pause_reason: list[str] = []
        self.worker_errors: list[Exception] = []
        self.progress_lock = threading.Lock()
        self.chunk_retries: dict[int, int] = {}
        self.blender_invocations = 0
        self.rendered_scenes = 0
        self.completed_chunks = len(skipped_chunks)
        self.vram_peak_mb = 0.0

    def terminate_active_procs(self) -> None:
        self.stop_event.set()
        with self.proc_lock:
            procs = list(self.active_procs)
        for p in procs:
            if p.poll() is None:
                with contextlib.suppress(OSError):
                    p.terminate()
        deadline = time.monotonic() + 3.0
        for p in procs:
            while p.poll() is None and time.monotonic() < deadline:
                time.sleep(0.05)
            if p.poll() is None:
                with contextlib.suppress(OSError):
                    p.kill()

    def _should_pause(self) -> bool:
        if self.pause_event.is_set() or self.stop_event.is_set():
            return True
        if self.cfg.abort_file is not None and self.cfg.abort_file.exists():
            with self.progress_lock:
                if not self.pause_reason:
                    self.pause_reason.append("abort_file")
            self.pause_event.set()
            return True
        if self.cfg.max_hours is not None and (time.monotonic() - self.t0) > (
            float(self.cfg.max_hours) * 3600.0
        ):
            with self.progress_lock:
                if not self.pause_reason:
                    self.pause_reason.append("max_hours")
            self.pause_event.set()
            return True
        return False

    def _spawn_persistent_worker(self, slot: int) -> subprocess.Popen[bytes]:
        wcache = self.base_bcache / f"worker_{slot}"
        extra_env: dict[str, str] = {}
        for k, sub in (
            ("BLENDER_USER_CONFIG", "config"),
            ("BLENDER_USER_SCRIPTS", "scripts"),
            ("BLENDER_USER_DATAFILES", "datafiles"),
            ("BLENDER_USER_EXTENSIONS", "extensions"),
            ("BLENDER_USER_RESOURCES", "resources"),
            ("TMPDIR", "tmp"),
        ):
            p = wcache / sub
            p.mkdir(parents=True, exist_ok=True)
            extra_env[k] = str(p)
        env = scrubbed_blender_env(extra_env=extra_env)

        cmd = [
            self.cfg.blender_bin,
            "--background",
            "--factory-startup",
            "--python-use-system-env",
            "-P",
            str(self.render_script),
            "--",
            "--scene-out",
            str(self.scene_dir),
            "--corpus-dir",
            str(self.cfg.corpus_dir),
            "--assets-dir",
            str(self.cfg.assets_dir),
            "--seed",
            str(self.cfg.seed),
            "--samples",
            str(self.cfg.samples),
            "--physics-level",
            self.cfg.physics_level,
            "--storage-format",
            self.cfg.storage_format,
            "--compress-level",
            str(self.cfg.compress_level),
            "--worker-loop",
        ]
        if self.cfg.compact_shards:
            cmd.append("--compact-shards")
        if self.cfg.require_gpu:
            cmd.append("--require-gpu")
        if self.cfg.allow_cpu:
            cmd.append("--allow-cpu")

        proc = subprocess.Popen(
            cmd,
            env=env,
            stdin=subprocess.PIPE,
            stdout=subprocess.PIPE,
            stderr=subprocess.STDOUT,
            bufsize=0,
        )
        with self.proc_lock:
            self.active_procs.add(proc)
        with self.progress_lock:
            self.blender_invocations += 1
        return proc

    def _close_proc(self, p: subprocess.Popen[bytes] | None) -> None:
        if p is None:
            return
        try:
            if p.stdin and not p.stdin.closed:
                with contextlib.suppress(OSError):
                    p.stdin.write((json.dumps({"cmd": "shutdown"}) + "\n").encode("utf-8"))
                    p.stdin.flush()
                with contextlib.suppress(OSError):
                    p.stdin.close()
            p.wait(timeout=15)
        except (OSError, subprocess.SubprocessError):
            try:
                p.terminate()
                p.wait(timeout=3)
            except (OSError, subprocess.SubprocessError):
                with contextlib.suppress(OSError):
                    p.kill()
        finally:
            with self.proc_lock:
                self.active_procs.discard(p)

    def _read_lines_until(
        self,
        p: subprocess.Popen[bytes],
        state: _WorkerStreamState,
        *,
        inactivity_timeout_sec: float,
        on_line: Callable[[str], bool],
        abort_immediately: bool = False,
    ) -> str:
        """Non-blocking select() reader over raw unbuffered stdout pipe."""
        if p.stdout is None:
            raise RuntimeError("Worker subprocess has no stdout pipe")
        fd = p.stdout.fileno()
        pending = state.pending
        last_io = time.monotonic()
        while True:
            while "\n" in pending:
                ln, pending = pending.split("\n", 1)
                if on_line(ln.rstrip("\r")):
                    state.pending = pending
                    return "matched"
            if abort_immediately and (
                self.stop_event.is_set()
                or (self.cfg.abort_file is not None and self.cfg.abort_file.exists())
            ):
                self._should_pause()
                state.pending = pending
                return "aborted"
            if (time.monotonic() - last_io) > inactivity_timeout_sec:
                state.pending = pending
                return "timeout"
            ready, _, _ = select.select([fd], [], [], 2.0)
            if not ready:
                continue
            try:
                raw = os.read(fd, 8192)
            except OSError:
                raw = b""
            if not raw:
                tail = pending + state.decoder.decode(b"", final=True)
                state.pending = ""
                if tail:
                    for ln in tail.splitlines():
                        if on_line(ln):
                            return "matched"
                return "eof"
            last_io = time.monotonic()
            pending += state.decoder.decode(raw, final=False)

    def _wait_for_ready(
        self, slot: int, p: subprocess.Popen[bytes], state: _WorkerStreamState
    ) -> None:
        def _handle_ready(line_s: str) -> bool:
            if not line_s:
                return False
            state.push_tail(line_s)
            if line_s.startswith("WORKER_READY:"):
                print(f"[w{slot}] {line_s}", flush=True)
                return True
            if "[Cycles]" in line_s or "Error" in line_s or "Traceback" in line_s:
                print(f"[w{slot}] {line_s}", flush=True)
            return False

        status = self._read_lines_until(
            p,
            state,
            inactivity_timeout_sec=self.READY_TIMEOUT_SEC,
            on_line=_handle_ready,
            abort_immediately=True,
        )
        if status == "matched":
            return
        if status == "aborted":
            self._close_proc(p)
            return
        if status == "timeout":
            self._close_proc(p)
            raise RuntimeError(
                f"Persistent Blender worker slot={slot} timed out waiting for WORKER_READY "
                f"after {self.READY_TIMEOUT_SEC:.0f}s"
            )
        rc = p.wait()
        dump = "\n".join(state.tail_lines[-20:])
        raise RuntimeError(
            f"Persistent Blender worker slot={slot} exited before WORKER_READY (rc={rc}):\n{dump}"
        )

    def _dispatch_chunk(
        self,
        slot: int,
        proc: subprocess.Popen[bytes],
        state: _WorkerStreamState,
        chunk_spec: tuple[int, int, int],
    ) -> tuple[str, dict[str, Any] | None]:
        chunk_id, c_start, c_cnt = chunk_spec
        if proc.stdin is None or proc.stdout is None:
            raise RuntimeError(f"Persistent Blender worker slot={slot} missing stdio pipes")
        req = json.dumps(
            {"cmd": "render_chunk", "chunk_id": chunk_id, "start": c_start, "count": c_cnt}
        )
        done_payload: dict[str, Any] | None = None
        try:
            proc.stdin.write((req + "\n").encode("utf-8"))
            proc.stdin.flush()
        except OSError:
            return "eof", None

        def _handle_chunk_line(line_s: str) -> bool:
            nonlocal done_payload
            if not line_s:
                return False
            state.push_tail(line_s)
            if line_s.startswith("CHUNK_DONE:"):
                done_payload = json.loads(line_s[len("CHUNK_DONE:") :])
                return True
            if (
                "[Cycles]" in line_s
                or "Rendered shard_" in line_s
                or "[render]" in line_s
                or "Error" in line_s
                or "Traceback" in line_s
            ):
                print(f"[w{slot}:c{chunk_id:04d}] {line_s}", flush=True)
            return False

        read_status = self._read_lines_until(
            proc,
            state,
            inactivity_timeout_sec=self.CHUNK_INACTIVITY_TIMEOUT_SEC,
            on_line=_handle_chunk_line,
            abort_immediately=True,
        )
        return read_status, done_payload

    def _record_chunk_done(self, chunk_id: int, c_cnt: int, chunk_sec: float) -> None:
        rt = query_runtime_telemetry(self.scene_dir)
        tar_bytes_now = _sum_tar_bytes(self.chunks_dir)
        with self.progress_lock:
            self.rendered_scenes += c_cnt
            self.scenes_done += c_cnt
            self.completed_chunks += 1
            self.vram_peak_mb = max(self.vram_peak_mb, float(rt["vram_used_mb"]))
            with self.proc_lock:
                cur_active = len(self.active_procs)
            rec = self.telemetry.emit(
                TelemetryEvent(
                    event="chunk_done",
                    stage="render_pool",
                    scenes_done=self.scenes_done,
                    scenes_total=self.target_scenes_total,
                    session_scenes_done=self.rendered_scenes,
                    active_workers=cur_active,
                    work_dir=self.scene_dir,
                    extra={
                        "chunk_id": chunk_id,
                        "chunk_scenes": c_cnt,
                        "chunk_sec": round(chunk_sec, 2),
                        "chunks_done": self.completed_chunks,
                        "chunks_total": len(self.chunk_specs),
                        "total_tar_bytes": tar_bytes_now,
                        "gpu_util_pct": rt["gpu_util_pct"],
                        "gpu_vram_peak_mb": round(self.vram_peak_mb, 1),
                        "cpu_load_1m": rt["cpu_load_1m"],
                    },
                )
            )
            if self.cfg.heartbeat_json is not None:
                atomic_write_json(
                    self.cfg.heartbeat_json,
                    {
                        "ts": rec["ts"],
                        "status": "paused" if self.pause_event.is_set() else "running",
                        "stage": "render",
                        "chunks_done": self.completed_chunks,
                        "chunks_total": len(self.chunk_specs),
                        "scenes_done": self.scenes_done,
                        "scenes_total": self.target_scenes_total,
                        "scenes_per_sec": rec["scenes_per_sec"],
                        "eta_sec": rec["eta_sec"],
                        "active_workers": cur_active,
                        "disk_free_gb": rt["disk_free_gb"],
                        "disk_free_bytes": rt["disk_free_bytes"],
                        "shm_free_gb": rt["shm_free_gb"],
                        "total_tar_bytes": tar_bytes_now,
                        "gpu_util_pct": rt["gpu_util_pct"],
                        "gpu_vram_peak_mb": round(self.vram_peak_mb, 1),
                        "cpu_load_1m": rt["cpu_load_1m"],
                        "est_cu_burn": rec["est_cu_burn"],
                    },
                )

    def _try_requeue_failed_chunk(
        self,
        slot: int,
        proc: subprocess.Popen[bytes],
        state: _WorkerStreamState,
        chunk_spec: tuple[int, int, int],
        read_status: str,
        respawns: int,
    ) -> tuple[subprocess.Popen[bytes], int]:
        chunk_id, c_start, c_cnt = chunk_spec
        if read_status == "timeout":
            print(
                f"[render-pool] WARN: persistent worker slot={slot} hung on chunk={chunk_id} "
                f"(no output for {self.CHUNK_INACTIVITY_TIMEOUT_SEC:.0f}s); terminating.",
                flush=True,
            )
            self._close_proc(proc)
            rc = -9
        else:
            rc = proc.wait()

        with self.progress_lock:
            retries_used = self.chunk_retries.get(chunk_id, 0)
            can_retry = (
                (not self.stop_event.is_set())
                and (not self.pause_event.is_set())
                and retries_used < self.MAX_CHUNK_RETRIES
                and respawns < self.MAX_SLOT_RESPAWNS
            )
            if can_retry:
                self.chunk_retries[chunk_id] = retries_used + 1

        if not can_retry:
            dump = "\n".join(state.tail_lines[-20:])
            raise RuntimeError(
                f"Persistent Blender worker slot={slot} crashed on chunk={chunk_id} (rc={rc}):\n{dump}"
            )

        next_respawns = respawns + 1
        print(
            f"[render-pool] WARN: persistent worker slot={slot} crashed on chunk={chunk_id} "
            f"(rc={rc}); requeuing chunk (attempt {retries_used + 1}/{self.MAX_CHUNK_RETRIES}) "
            f"and respawning slot ({next_respawns}/{self.MAX_SLOT_RESPAWNS})...",
            flush=True,
        )
        self._close_proc(proc)
        cleanup_stale_tmps(self.chunks_dir)
        self.work_queue.put((chunk_id, c_start, c_cnt))
        time.sleep(min(5.0, 1.0 * next_respawns))
        state.reset()
        new_proc = self._spawn_persistent_worker(slot)
        self._wait_for_ready(slot, new_proc, state)
        return new_proc, next_respawns

    def _run_worker_loop(self, slot: int) -> None:
        proc: subprocess.Popen[bytes] | None = None
        state = _WorkerStreamState()
        respawns = 0
        try:
            proc = self._spawn_persistent_worker(slot)
            self._wait_for_ready(slot, proc, state)

            while not self._should_pause():
                try:
                    chunk_spec = self.work_queue.get_nowait()
                except queue.Empty:
                    break

                chunk_id, _c_start, c_cnt = chunk_spec
                t_c0 = time.monotonic()
                read_status, done_payload = self._dispatch_chunk(slot, proc, state, chunk_spec)
                if read_status == "aborted":
                    print(
                        f"[render-pool] Cooperative abort detected during slot={slot} chunk={chunk_id}; "
                        "stopping worker cleanly.",
                        flush=True,
                    )
                    self._close_proc(proc)
                    proc = None
                    cleanup_stale_tmps(self.chunks_dir)
                    break

                if done_payload is None:
                    proc, respawns = self._try_requeue_failed_chunk(
                        slot, proc, state, chunk_spec, read_status, respawns
                    )
                    continue

                respawns = 0
                self._record_chunk_done(chunk_id, c_cnt, time.monotonic() - t_c0)
        except (OSError, RuntimeError, ValueError, subprocess.SubprocessError) as exc:
            with self.progress_lock:
                self.worker_errors.append(exc)
            self.terminate_active_procs()
        finally:
            self._close_proc(proc)

    def _emit_resume_skip_summary(self) -> dict[str, Any]:
        elapsed = max(1e-6, time.monotonic() - self.t0)
        rt = query_runtime_telemetry(self.scene_dir)
        total_tar_bytes = _sum_tar_bytes(self.chunks_dir)
        self.telemetry.emit(
            TelemetryEvent(
                event="resume_skip",
                stage="render_pool",
                scenes_done=self.scenes_done,
                scenes_total=self.target_scenes_total,
                active_workers=0,
                work_dir=self.scene_dir,
                extra={
                    "skipped_chunks": len(self.skipped_chunks),
                    "pending_chunks": 0,
                    "blender_invocations": 0,
                },
            )
        )
        summary = {
            "schema_version": 1,
            "hardware": self.hw,
            "storage_format": self.cfg.storage_format,
            "chunk_size": self.effective_chunk_size,
            "workers_requested": str(self.cfg.workers),
            "workers_used": 0,
            "total_scenes": self.target_scenes_total,
            "rendered_scenes": 0,
            "skipped_scenes": self.scenes_skipped,
            "total_chunks": len(self.chunk_specs),
            "skipped_chunks": len(self.skipped_chunks),
            "pending_chunks": 0,
            "blender_invocations": 0,
            "elapsed_sec": round(elapsed, 4),
            "scenes_per_sec": 0.0,
            "total_tar_bytes": total_tar_bytes,
            "disk_free_bytes": rt["disk_free_bytes"],
            "disk_free_gb": rt["disk_free_gb"],
            "shm_free_gb": rt["shm_free_gb"],
            "gpu_vram_peak_mb": rt["vram_used_mb"],
            "cpu_load_1m": rt["cpu_load_1m"],
            "paused": False,
            "paused_reason": None,
        }
        if self.cfg.summary_out is not None:
            atomic_write_json(self.cfg.summary_out, summary)
        return summary

    def _join_workers(self) -> None:
        threads = [
            threading.Thread(
                target=self._run_worker_loop, args=(slot,), name=f"blender-w{slot}", daemon=False
            )
            for slot in range(self.num_workers)
        ]
        for th in threads:
            th.start()
        for th in threads:
            th.join()

    def execute(self) -> dict[str, Any]:
        print(
            f"[render-pool] gpu={self.hw['gpu_name']} ({self.hw['gpu_vram_gb']}GiB) "
            f"vcpu={self.hw['cpu_count']} ram_avail={self.hw['ram_avail_gb']}GiB "
            f"shm_free={self.hw['shm_free_gb']}GiB disk_free={self.hw['disk_free_gb']}GiB | "
            f"chunks_total={len(self.chunk_specs)} skipped={len(self.skipped_chunks)} "
            f"pending={len(self.pending_chunks)} persistent_workers={self.num_workers} "
            f"format={self.cfg.storage_format} chunk_size={self.effective_chunk_size} "
            f"samples={self.cfg.samples}",
            flush=True,
        )
        if not self.pending_chunks:
            return self._emit_resume_skip_summary()

        prev_sigint = signal.getsignal(signal.SIGINT)
        prev_sigterm = signal.getsignal(signal.SIGTERM)

        def _sig_handler(signum: int, _frame: FrameType | None) -> None:
            self.terminate_active_procs()
            raise SystemExit(128 + signum)

        signal.signal(signal.SIGINT, _sig_handler)
        signal.signal(signal.SIGTERM, _sig_handler)
        try:
            self._join_workers()
        except Exception:
            self.terminate_active_procs()
            raise
        finally:
            signal.signal(signal.SIGINT, prev_sigint)
            signal.signal(signal.SIGTERM, prev_sigterm)

        if self.worker_errors:
            self.terminate_active_procs()
            raise self.worker_errors[0]

        elapsed = max(1e-6, time.monotonic() - self.t0)
        sps = float(self.rendered_scenes) / elapsed
        rt_end = query_runtime_telemetry(self.scene_dir)
        self.vram_peak_mb = max(self.vram_peak_mb, float(rt_end["vram_used_mb"]))
        total_tar_bytes = _sum_tar_bytes(self.chunks_dir)
        paused = self.pause_event.is_set()
        why_paused = self.pause_reason[0] if self.pause_reason else None
        summary = {
            "schema_version": 1,
            "hardware": self.hw,
            "storage_format": self.cfg.storage_format,
            "chunk_size": self.effective_chunk_size,
            "workers_requested": str(self.cfg.workers),
            "workers_used": self.num_workers,
            "total_scenes": self.target_scenes_total,
            "rendered_scenes": self.rendered_scenes,
            "skipped_scenes": self.scenes_skipped,
            "total_chunks": len(self.chunk_specs),
            "skipped_chunks": len(self.skipped_chunks),
            "completed_chunks": self.completed_chunks,
            "pending_chunks": len(self.chunk_specs) - self.completed_chunks,
            "blender_invocations": self.blender_invocations,
            "elapsed_sec": round(elapsed, 3),
            "scenes_per_sec": round(sps, 3),
            "total_tar_bytes": total_tar_bytes,
            "disk_free_bytes": rt_end["disk_free_bytes"],
            "disk_free_gb": rt_end["disk_free_gb"],
            "shm_free_gb": rt_end["shm_free_gb"],
            "gpu_vram_peak_mb": round(self.vram_peak_mb, 1),
            "cpu_load_1m": rt_end["cpu_load_1m"],
            "paused": paused,
            "paused_reason": why_paused,
        }
        if self.cfg.summary_out is not None:
            atomic_write_json(self.cfg.summary_out, summary)
        print(
            f"[render-pool] {'PAUSED' if paused else 'COMPLETE'}: rendered={self.rendered_scenes} "
            f"skipped={self.scenes_skipped} workers={self.num_workers} elapsed={elapsed:.2f}s "
            f"throughput={sps:.3f} scenes/s tar_mb={total_tar_bytes / (1024.0**2):.1f} "
            f"disk_free_gb={rt_end['disk_free_gb']} vram_peak_mb={self.vram_peak_mb:.0f} "
            f"cpu_load={rt_end['cpu_load_1m']}",
            flush=True,
        )
        return summary


def run_render_pool(cfg: RenderPoolConfig) -> dict[str, Any]:
    t0 = time.monotonic()
    scene_dir = Path(cfg.scene_dir)
    chunks_dir = scene_dir / "chunks"
    scene_dir.mkdir(parents=True, exist_ok=True)
    cleanup_stale_tmps(scene_dir)

    hw = probe_hardware(scene_dir)
    effective_chunk_size, chunk_specs, skipped_chunks, pending_chunks = _plan_chunks(
        cfg, chunks_dir
    )
    runner = _RenderPoolRunner(
        cfg,
        hw=hw,
        effective_chunk_size=effective_chunk_size,
        chunk_specs=chunk_specs,
        skipped_chunks=skipped_chunks,
        pending_chunks=pending_chunks,
        t0=t0,
    )
    return runner.execute()


def main() -> int:
    parser = argparse.ArgumentParser(
        description="Auto-tuned parallel Blender Cycles render worker pool"
    )
    parser.add_argument("--blender-bin", type=str, default=None)
    parser.add_argument(
        "--scene-out",
        "--out-dir",
        dest="scene_out",
        type=Path,
        default=repo_root() / ".direnv" / "datasets" / "MacroDoc-Synth3D-CC0",
    )
    parser.add_argument(
        "--corpus-dir",
        type=Path,
        default=repo_root() / ".direnv" / "datasets" / "typst-corpus",
    )
    parser.add_argument(
        "--assets-dir",
        type=Path,
        default=repo_root() / ".direnv" / "datasets" / "cc0-assets",
    )
    parser.add_argument("--start", type=int, default=0)
    parser.add_argument("--count", type=int, default=32)
    parser.add_argument("--seed", type=int, default=20261213)
    parser.add_argument("--samples", type=int, default=16)
    parser.add_argument("--physics-level", choices=("fast", "full"), default="fast")
    parser.add_argument("--compact-shards", action="store_true")
    parser.add_argument("--storage-format", choices=("chunks", "loose"), default="chunks")
    parser.add_argument("--chunk-size", type=int, default=256)
    parser.add_argument("--chunk-start", type=int, default=None)
    parser.add_argument("--chunk-end", type=int, default=None)
    parser.add_argument("--workers", type=str, default="auto")
    parser.add_argument("--compress-level", type=int, default=1)
    parser.add_argument("--require-gpu", action="store_true")
    parser.add_argument("--allow-cpu", action="store_true")
    parser.add_argument("--resume", dest="resume", action="store_true", default=True)
    parser.add_argument("--no-resume", dest="resume", action="store_false")
    parser.add_argument("--max-hours", type=float, default=None)
    parser.add_argument("--gpu-tier", type=str, default="L4")
    parser.add_argument("--cu-rate", type=float, default=None)
    parser.add_argument("--telemetry-jsonl", type=Path, default=None)
    parser.add_argument("--summary-out", type=Path, default=None)
    args = parser.parse_args()

    blender_bin = resolve_blender_bin(args.blender_bin)
    require_gpu = args.require_gpu or (sys.platform.startswith("linux") and not args.allow_cpu)
    run_render_pool(
        RenderPoolConfig(
            blender_bin=blender_bin,
            scene_dir=args.scene_out,
            corpus_dir=args.corpus_dir,
            assets_dir=args.assets_dir,
            start=args.start,
            count=args.count,
            seed=args.seed,
            samples=args.samples,
            physics_level=args.physics_level,
            compact_shards=args.compact_shards,
            storage_format=args.storage_format,
            chunk_size=args.chunk_size,
            workers=args.workers,
            compress_level=args.compress_level,
            require_gpu=require_gpu,
            allow_cpu=args.allow_cpu,
            resume=args.resume,
            max_hours=args.max_hours,
            gpu_tier=args.gpu_tier,
            cu_rate=args.cu_rate,
            telemetry_jsonl=args.telemetry_jsonl,
            summary_out=args.summary_out,
            chunk_start=args.chunk_start,
            chunk_end=args.chunk_end,
        )
    )
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
