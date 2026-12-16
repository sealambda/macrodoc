# SPDX-License-Identifier: MPL-2.0
"""Shard loading, GPU augmentation, packed NVMe caching, and FP16 teacher target precompute for UVDoc."""

from __future__ import annotations

import contextlib
import gc
import json
import multiprocessing as mp
import os
import pathlib
import tempfile
import time
from collections.abc import Callable, Mapping, Sequence
from dataclasses import dataclass
from typing import TYPE_CHECKING, Any

import numpy as np

from macrodoc_dev.cleanroom.core.ml_pipeline_common import (
    LabelOverrideStore,
    ShardDatasetIndex,
    ShardReader,
    ShardRef,
    atomic_write_json,
    compute_record_layout,
)
from macrodoc_dev.cleanroom.core.origami_sensor_ops import compute_projective_decomposition
from macrodoc_dev.cleanroom.train.ml_train_utils import (
    PackedTensorFile,
    PackedTensorSpec,
    maybe_compile_method,
)
from macrodoc_dev.cleanroom.train.uvdoc_model import UVDocTrainConfig, require_torch_uvdoc

if TYPE_CHECKING:
    import torch
    from torch import nn

UVDOC_SHARD_KEYS: tuple[str, ...] = (
    "rgb_736x512",
    "rgb_736x512_u8",
    "unshaded_rgb_u8",
    "w_3d",
    "g0_uv",
    "delta_uv",
    "c_crease",
    "split",
)

UVDOC_PACKED_SPEC: tuple[tuple[str, tuple[int, ...], Any], ...] = (
    ("rgb_u8", (3, 736, 512), np.uint8),
    ("unshaded_u8", (3, 256, 192), np.uint8),
    ("has_unshaded", (), np.uint8),
    ("w_3d", (3, 65, 45), np.float32),
    ("g0_uv", (2, 65, 45), np.float32),
    ("delta_uv", (2, 65, 45), np.float32),
    ("c_crease", (2, 65, 45), np.float32),
)

TEACHER_TARGET_SPEC: tuple[tuple[str, tuple[int, ...], Any], ...] = (
    ("t_packed", (7, 65, 45), np.float16),
)


def _read_shard_rgb_u8(d: Mapping[str, np.ndarray]) -> np.ndarray:
    if "rgb_736x512_u8" in d:
        return np.ascontiguousarray(d["rgb_736x512_u8"], dtype=np.uint8)
    return np.clip(d["rgb_736x512"].astype(np.float32) * 255.0 + 0.5, 0.0, 255.0).astype(np.uint8)


def _read_shard_rgb_f32(d: Mapping[str, np.ndarray]) -> np.ndarray:
    if "rgb_736x512" in d:
        return d["rgb_736x512"].astype(np.float32)
    return d["rgb_736x512_u8"].astype(np.float32) * (1.0 / 255.0)


def _read_shard_unshaded_u8(d: Mapping[str, np.ndarray]) -> np.ndarray:
    if "unshaded_rgb_u8" in d:
        return d["unshaded_rgb_u8"].astype(np.uint8)
    return np.zeros((3, 256, 192), dtype=np.uint8)


def _read_shard_has_unshaded(d: Mapping[str, np.ndarray]) -> bool:
    return "unshaded_rgb_u8" in d


def discover_shard_paths(
    data_dir: pathlib.Path,
    allow_tiny_overlap: bool = False,
) -> tuple[list[ShardRef], list[ShardRef]]:
    return ShardDatasetIndex.discover_shards(data_dir, allow_tiny_overlap=allow_tiny_overlap)


def _decode_shard_dict(d: Mapping[str, np.ndarray], key_name: str) -> dict[str, Any]:
    g0_uv = d["g0_uv"].astype(np.float32)
    if "delta_uv" in d:
        delta_uv = d["delta_uv"].astype(np.float32)
    else:
        delta_uv = compute_projective_decomposition(g0_uv)["delta_uv"].astype(np.float32)
    return {
        "path": key_name,
        "rgb": _read_shard_rgb_f32(d),
        "rgb_u8": _read_shard_rgb_u8(d),
        "unshaded_u8": _read_shard_unshaded_u8(d),
        "has_unshaded": _read_shard_has_unshaded(d),
        "w_3d": d["w_3d"].astype(np.float32),
        "g0_uv": g0_uv,
        "delta_uv": delta_uv,
        "c_crease": d["c_crease"].astype(np.float32),
        "split": str(d["split"]),
    }


def load_shard_item(
    entry: pathlib.Path | ShardRef,
    reader: ShardReader | None = None,
    label_override: LabelOverrideStore | None = None,
) -> dict[str, Any]:
    if isinstance(entry, ShardRef):
        if reader is not None:
            return _decode_shard_dict(
                reader.load_dict(entry, keys=UVDOC_SHARD_KEYS),
                f"{entry.path}#shard_{entry.scene_idx:06d}",
            )
        local_reader = ShardReader(max_open_fds=8, label_override=label_override)
        try:
            return _decode_shard_dict(
                local_reader.load_dict(entry, keys=UVDOC_SHARD_KEYS),
                f"{entry.path}#shard_{entry.scene_idx:06d}",
            )
        finally:
            local_reader.close()
    with np.load(entry, allow_pickle=False) as d:
        raw: dict[str, np.ndarray] = {k: d[k] for k in UVDOC_SHARD_KEYS if k in d.files}
        if label_override is not None and "scene_idx" in d.files:
            ov = label_override.read_labels(int(d["scene_idx"]), keys=UVDOC_SHARD_KEYS)
            if ov:
                raw.update(ov)
        return _decode_shard_dict(raw, str(entry))


def build_uvdoc_shard_dataset(
    paths: Sequence[ShardRef | pathlib.Path],
    seed: int,
    train: bool = True,
    *,
    packed_cache: PackedTensorFile | None = None,
    teacher_cache: PackedTensorFile | None = None,
    label_override: LabelOverrideStore | None = None,
    return_u8: bool = True,
):
    _, _, _, _, dataset_cls = require_torch_uvdoc()

    class UvDocShardDataset(dataset_cls):
        def __init__(self) -> None:
            self.paths = list(paths)
            self.seed = seed
            self.train = train
            self.packed_cache = packed_cache
            self.teacher_cache = teacher_cache
            self.label_override = label_override
            self.return_u8 = return_u8
            self._epoch = mp.Value("i", 0)
            self._reader: ShardReader | None = None

        def set_epoch(self, epoch: int) -> None:
            self._epoch.value = int(epoch)

        def __len__(self) -> int:
            return len(self.paths)

        def __getitem__(self, index: int):
            if self.packed_cache is not None:
                rec = self.packed_cache.read_record(index)
                rgb_out = (
                    rec["rgb_u8"]
                    if self.return_u8
                    else rec["rgb_u8"].astype(np.float32) * np.float32(1.0 / 255.0)
                )
                uns_u8 = rec["unshaded_u8"]
                has_uns = np.bool_(int(rec["has_unshaded"]) != 0)
                w_3d = rec["w_3d"]
                g0_uv = rec["g0_uv"]
                delta_uv = rec["delta_uv"]
                c_crease = rec["c_crease"]
            else:
                if self._reader is None:
                    self._reader = ShardReader(max_open_fds=512, label_override=self.label_override)
                item = load_shard_item(
                    self.paths[index], self._reader, label_override=self.label_override
                )
                rgb_out = item["rgb_u8"] if self.return_u8 else item["rgb"]
                uns_u8 = item["unshaded_u8"]
                has_uns = np.bool_(item["has_unshaded"])
                w_3d = item["w_3d"]
                g0_uv = item["g0_uv"]
                delta_uv = item["delta_uv"]
                c_crease = item["c_crease"]

            if self.teacher_cache is not None:
                t_packed = self.teacher_cache.read_record(index)["t_packed"]
                return (rgb_out, uns_u8, has_uns, w_3d, g0_uv, delta_uv, c_crease, t_packed)
            return (rgb_out, uns_u8, has_uns, w_3d, g0_uv, delta_uv, c_crease)

    return UvDocShardDataset()


def augment_uvdoc_gpu(xb_f32: torch.Tensor) -> torch.Tensor:
    """Vectorized zero-sync GPU photometric, white-balance, gamma, and sensor-noise augmentation."""
    torch, _, _, _, _ = require_torch_uvdoc()
    bsz = xb_f32.shape[0]
    dev = xb_f32.device
    out = xb_f32
    wb_mask = (torch.rand((bsz, 1, 1, 1), device=dev) < 0.7).float()
    wb_gain = torch.empty((bsz, 3, 1, 1), device=dev).uniform_(0.88, 1.12)
    wb_bias = torch.empty((bsz, 1, 1, 1), device=dev).uniform_(-0.04, 0.04)
    out = torch.where(wb_mask > 0.5, (out * wb_gain + wb_bias).clamp_(0.0, 1.0), out)
    gam_mask = (torch.rand((bsz, 1, 1, 1), device=dev) < 0.5).float()
    gamma = torch.empty((bsz, 1, 1, 1), device=dev).uniform_(0.82, 1.22)
    out = torch.where(gam_mask > 0.5, out.clamp(min=1e-4, max=1.0).pow(gamma), out)
    n_mask = (torch.rand((bsz, 1, 1, 1), device=dev) < 0.25).float()
    noise = torch.randn_like(out).mul_(0.012)
    return (out + noise * n_mask).clamp_(0.0, 1.0)


def open_uvdoc_packed_cache(
    cfg: UVDocTrainConfig,
    train_paths: list[ShardRef],
    label_override: LabelOverrideStore | None,
    source_sig: dict[str, Any],
    *,
    ckpt_state: dict[str, Any] | None,
    workers: int,
) -> tuple[PackedTensorFile | None, pathlib.Path | None, bool]:
    need_train_cache = not (ckpt_state is not None and ckpt_state.get("stage") == "done")
    want_packed = (
        cfg.use_packed_cache and need_train_cache and (not cfg.smoke) and len(train_paths) >= 256
    )
    want_teacher_cache = cfg.distill_teacher and (
        ckpt_state is None or ckpt_state.get("stage") not in ("qat", "done")
    )
    if not (want_packed or want_teacher_cache):
        return None, None, False
    if cfg.checkpoint_dir is None:
        cfg.out_onnx.parent.mkdir(parents=True, exist_ok=True)
    cache_root = (
        (cfg.checkpoint_dir / "cache")
        if cfg.checkpoint_dir is not None
        else pathlib.Path(
            tempfile.mkdtemp(prefix="macrodoc_uvdoc_cache_", dir=str(cfg.out_onnx.parent))
        )
    )
    ephemeral_cache_root = cfg.checkpoint_dir is None
    cache_root.mkdir(parents=True, exist_ok=True)
    if not want_packed:
        return None, cache_root, ephemeral_cache_root

    def _extract_uvdoc(ref: ShardRef | pathlib.Path, reader: ShardReader) -> dict[str, Any]:
        item = load_shard_item(ref, reader, label_override=label_override)
        return {
            "rgb_u8": item["rgb_u8"],
            "unshaded_u8": item["unshaded_u8"],
            "has_unshaded": np.uint8(1 if item["has_unshaded"] else 0),
            "w_3d": item["w_3d"],
            "g0_uv": item["g0_uv"],
            "delta_uv": item["delta_uv"],
            "c_crease": item["c_crease"],
        }

    packed = PackedTensorFile.build_or_open(
        PackedTensorSpec(
            cache_dir=cache_root,
            name="uvdoc_train",
            refs=train_paths,
            field_specs=UVDOC_PACKED_SPEC,
            extract_fn=_extract_uvdoc,
            source_sig=source_sig,
            min_free_gb=18.0,
            num_threads=min(8, max(2, workers or 4)),
            label_override=label_override,
        )
    )
    return packed, cache_root, ephemeral_cache_root


@dataclass(frozen=True)
class TeacherPrecomputeConfig:
    cache_dir: pathlib.Path
    packed_cache: PackedTensorFile | None
    label_override: LabelOverrideStore | None
    device: torch.device
    batch_size: int
    num_workers: int
    use_channels_last: bool
    use_amp: bool
    source_sig: dict[str, Any]


def _infer_teacher_batch_with_oom(
    xb_u8: torch.Tensor,
    raw_teacher_fn: Callable[[torch.Tensor], tuple[torch.Tensor, ...]],
    cfg: TeacherPrecomputeConfig,
    infer_chunks: int,
) -> tuple[np.ndarray, int]:
    torch, _, _, _, _ = require_torch_uvdoc()
    oom_exc = getattr(torch, "OutOfMemoryError", torch.cuda.OutOfMemoryError)
    bs_cur = int(xb_u8.shape[0])

    def _infer_once(cur_chunks: int) -> np.ndarray:
        mb = (bs_cur + cur_chunks - 1) // cur_chunks
        parts: list[np.ndarray] = []
        for s0 in range(0, bs_cur, mb):
            s1 = min(bs_cur, s0 + mb)
            xb = xb_u8[s0:s1].to(cfg.device, non_blocking=True).float().mul_(1.0 / 255.0)
            if cfg.use_channels_last:
                xb = xb.to(memory_format=torch.channels_last)
            ctx = (
                torch.amp.autocast("cuda", dtype=torch.bfloat16)
                if cfg.use_amp
                else contextlib.nullcontext()
            )
            with ctx:
                tw, tuv, tc_logits = raw_teacher_fn(xb)
            parts.append(
                torch.cat([tw.float(), tuv.float(), tc_logits.float()], dim=1)
                .to(dtype=torch.float16)
                .cpu()
                .numpy()
            )
        return parts[0] if len(parts) == 1 else np.concatenate(parts, axis=0)

    while True:
        oom_hit = False
        try:
            return _infer_once(infer_chunks), infer_chunks
        except oom_exc:
            if infer_chunks >= bs_cur:
                if cfg.device.type == "cuda":
                    torch.cuda.empty_cache()
                raise
            oom_hit = True
        if oom_hit:
            gc.collect()
            if cfg.device.type == "cuda":
                torch.cuda.empty_cache()
            infer_chunks = min(bs_cur, infer_chunks * 2)
            print(
                f"[UVDoc-Teacher] WARN: CUDA OOM precomputing teacher targets (bs={bs_cur}); "
                f"retrying with infer_chunks={infer_chunks}.",
                flush=True,
            )


def precompute_teacher_targets(
    teacher_model: nn.Module,
    train_paths: Sequence[pathlib.Path | ShardRef],
    cfg: TeacherPrecomputeConfig,
) -> PackedTensorFile:
    """Run ONE inference pass of the trained teacher over `train_paths` and store compact
    `[N, 7, 65, 45]` FP16 targets (`40 KiB`/scene) so 24-28 student epochs run ZERO teacher forwards."""
    torch, _, _, data_loader_cls, _ = require_torch_uvdoc()

    n = len(train_paths)
    rec_bytes = compute_record_layout(TEACHER_TARGET_SPEC, align=64)[0]
    bin_path = cfg.cache_dir / "uvdoc_teacher_targets.bin"
    meta_path = bin_path.with_suffix(".meta.json")
    if bin_path.is_file() and meta_path.is_file():
        try:
            meta = json.loads(meta_path.read_text(encoding="utf-8"))
            if (
                meta.get("source_sig") == cfg.source_sig
                and int(meta.get("count", -1)) == n
                and int(meta.get("record_bytes", -1)) == rec_bytes
                and int(bin_path.stat().st_size) == n * rec_bytes
            ):
                print(
                    f"[UVDoc-Teacher] Reusing cached FP16 teacher targets ({n} scenes, "
                    f"{bin_path.stat().st_size / (1024**2):.1f} MiB)",
                    flush=True,
                )
                return PackedTensorFile(bin_path, TEACHER_TARGET_SPEC, n)
        except (OSError, json.JSONDecodeError, ValueError) as exc:
            print(f"[UVDoc-Teacher] WARN: rebuilding teacher target cache ({exc})", flush=True)

    t0 = time.monotonic()
    eval_ds = build_uvdoc_shard_dataset(
        train_paths,
        seed=20261213,
        train=False,
        packed_cache=cfg.packed_cache,
        label_override=cfg.label_override,
        return_u8=True,
    )
    eval_bs = (
        max(cfg.batch_size, min(96, cfg.batch_size * 2))
        if cfg.device.type == "cuda"
        else cfg.batch_size
    )
    eval_loader_kwargs: dict[str, Any] = {
        "batch_size": eval_bs,
        "shuffle": False,
        "num_workers": cfg.num_workers,
        "pin_memory": (cfg.device.type == "cuda"),
    }
    if cfg.num_workers > 0:
        eval_loader_kwargs["prefetch_factor"] = 2
    eval_loader = data_loader_cls(eval_ds, **eval_loader_kwargs)

    cfg.cache_dir.mkdir(parents=True, exist_ok=True)
    tmp_path = cfg.cache_dir / f".uvdoc_teacher_targets.bin.tmp.{os.getpid()}"
    raw_teacher: nn.Module = getattr(teacher_model, "_orig_mod", teacher_model)
    raw_teacher.eval()
    raw_teacher_fn = maybe_compile_method(
        raw_teacher, False, cfg.device, "forward_raw", log_tag="UVDoc-Teacher"
    )
    pad_tail = bytes(rec_bytes - (7 * 65 * 45 * 2))
    written = 0
    infer_chunks = 1
    try:
        with tmp_path.open("wb") as out_f, torch.inference_mode():
            for xb_u8, *_rest in eval_loader:
                packed, infer_chunks = _infer_teacher_batch_with_oom(
                    xb_u8, raw_teacher_fn, cfg, infer_chunks
                )
                for i in range(packed.shape[0]):
                    out_f.write(np.ascontiguousarray(packed[i]).tobytes())
                    if pad_tail:
                        out_f.write(pad_tail)
                    written += 1
            out_f.flush()
            os.fsync(out_f.fileno())
        if written != n:
            raise RuntimeError(f"Teacher target cache wrote {written} records, expected {n}")
        os.replace(tmp_path, bin_path)
        atomic_write_json(
            meta_path, {"count": n, "record_bytes": rec_bytes, "source_sig": cfg.source_sig}
        )
        dt = max(1e-6, time.monotonic() - t0)
        print(
            f"[UVDoc-Teacher] Precomputed FP16 teacher targets ({n} scenes, "
            f"{bin_path.stat().st_size / (1024**2):.1f} MiB) in {dt:.1f}s ({n / dt:.0f} scenes/s)",
            flush=True,
        )
        return PackedTensorFile(bin_path, TEACHER_TARGET_SPEC, n)
    finally:
        tmp_path.unlink(missing_ok=True)
