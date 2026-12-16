# SPDX-License-Identifier: MPL-2.0
"""PyTorch training utilities and fixed-stride packed NVMe tensor cache."""

from __future__ import annotations

import contextlib
import copy
import json
import os
import shutil
import threading
import time
import warnings
from collections.abc import Callable
from concurrent.futures import ThreadPoolExecutor
from dataclasses import dataclass
from pathlib import Path
from typing import TYPE_CHECKING, Any

import numpy as np

from macrodoc_dev.cleanroom.core.ml_storage import (
    LabelOverrideStore,
    ShardReader,
    atomic_write_json,
    compute_record_layout,
    pread_all,
    pwrite_all,
)

if TYPE_CHECKING:
    import torch
    from torch import nn

try:
    import torch as _torch
    from torch import nn as _torch_nn
except ImportError:
    _torch = None
    _torch_nn = None


def _require_torch():
    if _torch is None:
        raise RuntimeError("PyTorch is required for training utilities; run via .direnv/ml-venv")
    return _torch


def _require_torch_nn():
    if _torch_nn is None:
        raise RuntimeError("PyTorch is required for training utilities; run via .direnv/ml-venv")
    return _torch_nn


@dataclass(frozen=True)
class PackedTensorSpec:
    cache_dir: Path
    name: str
    refs: list[Any]
    field_specs: tuple[tuple[str, tuple[int, ...], Any], ...]
    extract_fn: Callable[[Any, ShardReader], dict[str, Any]]
    source_sig: dict[str, Any]
    min_free_gb: float = 16.0
    num_threads: int = 8
    label_override: LabelOverrideStore | None = None


def _try_open_cached_packed(
    bin_path: Path,
    meta_path: Path,
    *,
    source_sig: dict[str, Any],
    count: int,
    record_bytes: int,
    total_bytes: int,
) -> bool:
    if not (bin_path.is_file() and meta_path.is_file()):
        return False
    try:
        meta = json.loads(meta_path.read_text(encoding="utf-8"))
        return bool(
            meta.get("source_sig") == source_sig
            and int(meta.get("count", -1)) == count
            and int(meta.get("record_bytes", -1)) == record_bytes
            and int(bin_path.stat().st_size) == total_bytes
        )
    except (OSError, json.JSONDecodeError, KeyError, TypeError, ValueError) as exc:
        print(f"[packed-cache] WARN: ignoring corrupt metadata {meta_path.name}: {exc}", flush=True)
        return False


def _pack_record_bytes(
    item: dict[str, Any],
    record_bytes: int,
    layout: dict[str, tuple[int, int, tuple[int, ...], np.dtype]],
) -> bytes:
    buf = bytearray(record_bytes)
    mv = memoryview(buf)
    for fname, (foff, fnbytes, shape, dt) in layout.items():
        arr = np.ascontiguousarray(item[fname], dtype=dt)
        if shape and arr.shape != shape:
            raise ValueError(f"Packed field '{fname}' expected {shape}, got {arr.shape}")
        raw_b = arr.tobytes()
        if len(raw_b) != fnbytes:
            raise ValueError(f"Packed field '{fname}' byte len {len(raw_b)} != {fnbytes}")
        mv[foff : foff + fnbytes] = raw_b
    return bytes(buf)


class PackedTensorFile:
    """Fixed-stride uncompressed binary NVMe cache accessed via fork-safe `os.pread`.

    Built once before epoch 1 from `.tar` chunks so all training epochs avoid repeated
    `zipfile`/Deflate decompression with zero `mmap` RSS bloat.
    """

    def __init__(
        self,
        bin_path: Path,
        field_specs: tuple[tuple[str, tuple[int, ...], Any], ...],
        count: int,
    ) -> None:
        self.bin_path = Path(bin_path)
        self.field_specs = field_specs
        self.count = int(count)
        self.record_bytes, self.layout = compute_record_layout(field_specs, align=64)
        self._fd: int | None = None
        self._pid = os.getpid()
        self._lock = threading.Lock()

    def _get_fd(self) -> int:
        cur = os.getpid()
        fd = self._fd
        if fd is not None and cur == self._pid:
            return fd
        with self._lock:
            if cur != self._pid:
                self._fd = None
                self._pid = cur
            if self._fd is None:
                self._fd = os.open(self.bin_path, os.O_RDONLY)
            return self._fd

    def read_record(self, idx: int) -> dict[str, np.ndarray]:
        if idx < 0 or idx >= self.count:
            raise IndexError(f"PackedTensorFile index {idx} out of range [0, {self.count})")
        fd = self._get_fd()
        raw = pread_all(fd, self.record_bytes, idx * self.record_bytes, label=str(self.bin_path))
        out: dict[str, np.ndarray] = {}
        for name, (foff, fnbytes, shape, dt) in self.layout.items():
            arr = np.frombuffer(raw, dtype=dt, count=fnbytes // dt.itemsize, offset=foff)
            out[name] = arr.reshape(shape).copy() if shape else np.array(arr[0], dtype=dt)
        return out

    def close(self) -> None:
        with self._lock:
            if self._fd is not None:
                with contextlib.suppress(OSError):
                    os.close(self._fd)
                self._fd = None

    def unlink(self) -> None:
        self.close()
        self.bin_path.unlink(missing_ok=True)
        self.bin_path.with_suffix(".meta.json").unlink(missing_ok=True)

    def __del__(self) -> None:
        self.close()

    @classmethod
    def build_or_open(cls, spec: PackedTensorSpec) -> PackedTensorFile | None:
        n = len(spec.refs)
        if n <= 0:
            return None
        record_bytes, layout = compute_record_layout(spec.field_specs, align=64)
        total_bytes = n * record_bytes
        cache_dir = Path(spec.cache_dir)
        cache_dir.mkdir(parents=True, exist_ok=True)
        bin_path = cache_dir / f"{spec.name}.bin"
        meta_path = bin_path.with_suffix(".meta.json")

        if _try_open_cached_packed(
            bin_path,
            meta_path,
            source_sig=spec.source_sig,
            count=n,
            record_bytes=record_bytes,
            total_bytes=total_bytes,
        ):
            return cls(bin_path, spec.field_specs, n)

        bin_path.unlink(missing_ok=True)
        meta_path.unlink(missing_ok=True)

        free_bytes = shutil.disk_usage(cache_dir).free
        required_bytes = total_bytes + int(spec.min_free_gb * (1024**3))
        if free_bytes < required_bytes:
            print(
                f"[packed-cache] Skipping {spec.name} cache ({total_bytes / (1024**3):.2f} GiB needed + "
                f"{spec.min_free_gb:.0f} GiB headroom, {free_bytes / (1024**3):.2f} GiB free)",
                flush=True,
            )
            return None

        t0 = time.monotonic()
        tmp_path = cache_dir / f".{spec.name}.bin.tmp.{os.getpid()}"
        tls = threading.local()
        created_readers: list[ShardReader] = []
        readers_lock = threading.Lock()

        def _pack_one(idx: int) -> tuple[int, bytes]:
            r = getattr(tls, "reader", None)
            if r is None:
                r = ShardReader(max_open_fds=128, label_override=spec.label_override)
                tls.reader = r
                with readers_lock:
                    created_readers.append(r)
            item = spec.extract_fn(spec.refs[idx], r)
            return idx, _pack_record_bytes(item, record_bytes, layout)

        try:
            fd_out = os.open(tmp_path, os.O_CREAT | os.O_TRUNC | os.O_RDWR, 0o600)
            try:
                os.ftruncate(fd_out, total_bytes)
                workers = max(1, min(int(spec.num_threads), os.cpu_count() or 4, n))
                if workers == 1:
                    for i in range(n):
                        idx, rec_b = _pack_one(i)
                        pwrite_all(fd_out, rec_b, idx * record_bytes)
                else:
                    batch = max(64, workers * 16)
                    with ThreadPoolExecutor(max_workers=workers) as pool:
                        for b0 in range(0, n, batch):
                            b1 = min(n, b0 + batch)
                            for idx, rec_b in pool.map(_pack_one, range(b0, b1)):
                                pwrite_all(fd_out, rec_b, idx * record_bytes)
            finally:
                os.close(fd_out)
                for r in created_readers:
                    r.close()
            os.replace(tmp_path, bin_path)
            atomic_write_json(
                meta_path,
                {
                    "count": n,
                    "record_bytes": record_bytes,
                    "source_sig": spec.source_sig,
                },
            )
            dt = max(1e-6, time.monotonic() - t0)
            print(
                f"[packed-cache] Built {bin_path.name} ({n} records, {total_bytes / (1024**3):.2f} GiB) "
                f"in {dt:.1f}s ({n / dt:.0f} shards/s)",
                flush=True,
            )
            return cls(bin_path, spec.field_specs, n)
        finally:
            tmp_path.unlink(missing_ok=True)


def build_decoupled_param_groups(
    model: nn.Module, weight_decay: float = 1e-4
) -> list[dict[str, Any]]:
    """Split model parameters into decay (Conv/Linear weights) vs no-decay (BN/bias/1D)."""
    decay: list[torch.nn.Parameter] = []
    no_decay: list[torch.nn.Parameter] = []
    for name, p in model.named_parameters():
        if not p.requires_grad:
            continue
        if p.ndim < 2 or name.endswith(".bias") or "bn" in name or "norm" in name:
            no_decay.append(p)
        else:
            decay.append(p)
    groups: list[dict[str, Any]] = []
    if decay:
        groups.append({"params": decay, "weight_decay": float(weight_decay)})
    if no_decay:
        groups.append({"params": no_decay, "weight_decay": 0.0})
    return groups


class ModelEMA:
    """Zero-sync GPU Exponential Moving Average tracker for PyTorch dense regression/segmentation."""

    def __init__(self, model: nn.Module, decay: float = 0.999) -> None:
        torch = _require_torch()
        raw: nn.Module = getattr(model, "_orig_mod", model)
        self.ema: nn.Module = copy.deepcopy(raw).eval()
        for p in self.ema.parameters():
            p.requires_grad_(False)
        self.decay = float(decay)
        self.updates = 0
        self._torch = torch

    def update(self, model: nn.Module) -> None:
        raw: nn.Module = getattr(model, "_orig_mod", model)
        self.updates += 1
        d = min(self.decay, (1.0 + self.updates) / (10.0 + self.updates))
        with self._torch.no_grad():
            for ema_p, p in zip(self.ema.parameters(), raw.parameters(), strict=True):
                ema_p.mul_(d).add_(p.detach(), alpha=1.0 - d)
            for ema_b, b in zip(self.ema.buffers(), raw.buffers(), strict=True):
                ema_b.copy_(b.detach())

    def state_dict(self) -> dict[str, Any]:
        return {k: v.detach().cpu() for k, v in self.ema.state_dict().items()}

    def load_state_dict(self, state: dict[str, Any], *, updates: int | None = None) -> None:
        self.ema.load_state_dict(state, strict=False)
        if updates is not None and int(updates) >= 0:
            self.updates = int(updates)


def save_torch_ckpt(ckpt_path: Path, payload: dict[str, Any]) -> None:
    """Atomically write a PyTorch checkpoint via `.tmp.<pid>` + fsync + os.replace."""
    torch = _require_torch()

    ckpt_path = Path(ckpt_path)
    ckpt_path.parent.mkdir(parents=True, exist_ok=True)
    tmp_path = ckpt_path.with_name(f".{ckpt_path.name}.tmp.{os.getpid()}")
    try:
        with tmp_path.open("wb") as f:
            torch.save(payload, f)
            f.flush()
            os.fsync(f.fileno())
        os.replace(tmp_path, ckpt_path)
    finally:
        tmp_path.unlink(missing_ok=True)


def should_pause_training(
    abort_file: Path | None, t_start: float, max_hours: float | None
) -> str | None:
    if abort_file is not None and abort_file.exists():
        return "abort_file"
    if max_hours is not None and ((time.monotonic() - t_start) / 3600.0) >= float(max_hours):
        return "max_hours"
    return None


def make_adamw(
    model: nn.Module, lr: float, device: torch.device, weight_decay: float = 1e-4
) -> torch.optim.AdamW:
    torch = _require_torch()

    groups = build_decoupled_param_groups(model, weight_decay=weight_decay)
    kwargs: dict[str, Any] = {"lr": lr}
    if device.type == "cuda":
        kwargs["fused"] = True
    try:
        return torch.optim.AdamW(groups, **kwargs)
    except (TypeError, RuntimeError):
        kwargs.pop("fused", None)
        return torch.optim.AdamW(groups, **kwargs)


def make_lr_scheduler(
    optimizer: torch.optim.Optimizer, lr: float, epochs: int, steps_per_epoch: int
) -> tuple[torch.optim.lr_scheduler.LRScheduler, bool, int]:
    torch = _require_torch()

    total_steps = max(1, int(epochs) * max(1, int(steps_per_epoch)))
    if total_steps >= 4:
        return (
            torch.optim.lr_scheduler.OneCycleLR(
                optimizer,
                max_lr=lr,
                total_steps=total_steps,
                pct_start=0.10,
                div_factor=10.0,
                final_div_factor=100.0,
            ),
            True,
            total_steps,
        )
    return (
        torch.optim.lr_scheduler.CosineAnnealingLR(
            optimizer, T_max=max(epochs, 1), eta_min=lr * 0.01
        ),
        False,
        max(epochs, 1),
    )


def restore_scheduler_safe(
    scheduler: torch.optim.lr_scheduler.LRScheduler,
    step_per_batch: bool,
    total_steps: int,
    ckpt_state: dict[str, Any],
    *,
    start_epoch: int,
    steps_per_epoch: int,
) -> None:
    expected_type = "onecycle" if step_per_batch else "cosine"
    saved = ckpt_state.get("sched_state")
    saved_type = ckpt_state.get("sched_type")
    saved_total = ckpt_state.get("sched_total_steps")
    if saved is not None and saved_type == expected_type and saved_total == total_steps:
        try:
            scheduler.load_state_dict(saved)
        except (KeyError, RuntimeError, TypeError, ValueError) as exc:
            print(
                f"[scheduler] WARN: falling back to step replay after restore failure: {exc}",
                flush=True,
            )
        else:
            return
    target_steps = (start_epoch * steps_per_epoch) if step_per_batch else start_epoch
    max_advance = max(0, total_steps - 1) if step_per_batch else max(0, total_steps)
    with warnings.catch_warnings():
        warnings.filterwarnings("ignore", message=".*lr_scheduler.step.*before.*optimizer.step.*")
        for _ in range(min(max(0, int(target_steps)), max_advance)):
            scheduler.step()


def step_scheduler_safe(
    scheduler: torch.optim.lr_scheduler.LRScheduler, step_per_batch: bool
) -> None:
    if step_per_batch:
        tot = getattr(scheduler, "total_steps", None)
        if tot is not None and getattr(scheduler, "last_epoch", 0) >= int(tot) - 1:
            return
    scheduler.step()


def maybe_compile_method(
    model: nn.Module,
    enable: bool,
    device: torch.device,
    method_name: str,
    *,
    log_tag: str = "Trainer",
) -> Callable[[torch.Tensor], tuple[torch.Tensor, ...]]:
    torch = _require_torch()
    nn_mod = _require_torch_nn()

    class _MethodForwardAdapter(nn_mod.Module):
        def __init__(self, mod: nn.Module, mname: str) -> None:
            super().__init__()
            self.mod = mod
            self._mname = mname

        def forward(self, x: torch.Tensor) -> tuple[torch.Tensor, ...]:
            out: tuple[torch.Tensor, ...] = getattr(self.mod, self._mname)(x)
            return out

    adapter = _MethodForwardAdapter(model, method_name)
    if not enable or device.type != "cuda":
        return adapter
    try:
        compiled: Callable[[torch.Tensor], tuple[torch.Tensor, ...]] = torch.compile(
            adapter, mode="default"
        )
    except (RuntimeError, TypeError, ValueError, OSError, AttributeError) as exc:
        print(f"[{log_tag}] WARN: torch.compile disabled after init failure: {exc}", flush=True)
        return adapter

    class _SafeCompiledRunner:
        def __init__(
            self,
            compiled_fn: Callable[[torch.Tensor], tuple[torch.Tensor, ...]],
            fallback_fn: Callable[[torch.Tensor], tuple[torch.Tensor, ...]],
        ) -> None:
            self._fn = compiled_fn
            self._fallback = fallback_fn
            self._verified = False

        def __call__(self, x: torch.Tensor) -> tuple[torch.Tensor, ...]:
            if self._verified:
                return self._fn(x)
            try:
                out = self._fn(x)
            except (RuntimeError, TypeError, ValueError, OSError, AttributeError) as exc:
                print(
                    f"[{log_tag}] WARN: torch.compile runtime failure on step 1; falling back to eager: {exc}",
                    flush=True,
                )
                self._fn = self._fallback
                self._verified = True
                return self._fallback(x)
            else:
                self._verified = True
                return out

    return _SafeCompiledRunner(compiled, adapter)
