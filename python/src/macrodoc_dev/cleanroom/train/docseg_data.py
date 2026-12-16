# SPDX-License-Identifier: MPL-2.0
"""Dataset shard loading, 240p augmentation, packed NVMe caching, and DataLoader setup for DocSeg-320."""

from __future__ import annotations

import multiprocessing as mp
import pathlib
import tempfile
from collections.abc import Mapping, Sequence
from typing import TYPE_CHECKING, Any

import numpy as np

from macrodoc_dev.cleanroom.core.ml_pipeline_common import (
    ChunkBlockSampler,
    LabelOverrideStore,
    ShardDatasetIndex,
    ShardReader,
    ShardRef,
    derive_seed,
)
from macrodoc_dev.cleanroom.core.origami_sensor_ops import resize_bilinear_rgb_float
from macrodoc_dev.cleanroom.train.docseg_model import DocSegTrainConfig
from macrodoc_dev.cleanroom.train.ml_train_utils import PackedTensorFile, PackedTensorSpec

if TYPE_CHECKING:
    import torch

try:
    from torch.utils.data import DataLoader as _DataLoader, Dataset as _Dataset
except ImportError:
    _DataLoader = None
    _Dataset = None


def _require_torch_data():
    if _DataLoader is None or _Dataset is None:
        raise RuntimeError(
            "PyTorch DataLoader/Dataset is required for DocSeg training; run via .direnv/ml-venv"
        )
    return _DataLoader, _Dataset


DOCSEG_SHARD_FIELDS: tuple[str, ...] = (
    "docseg_input",
    "p_doc",
    "d_edge",
    "p_finger",
    "c_crease",
    "is_white_negative",
    "quad_corners_320",
    "split",
)

DOCSEG_SHARD_FIELDS_RGB3: tuple[str, ...] = (
    *DOCSEG_SHARD_FIELDS,
    "rgb_736x512_u8",
    "rgb_736x512",
)

_DOCSEG_PACKED_SPEC: tuple[tuple[str, tuple[int, ...], Any], ...] = (
    ("x", (240, 320, 4), np.uint8),
    ("p_doc", (120, 160), np.float16),
    ("d_edge", (2, 120, 160), np.float16),
    ("p_finger", (120, 160), np.float16),
    ("weight", (), np.float32),
)


def _docseg_packed_spec(input_channels: int = 4) -> tuple[tuple[str, tuple[int, ...], Any], ...]:
    if int(input_channels) == 4:
        return _DOCSEG_PACKED_SPEC
    return (
        ("x", (240, 320, int(input_channels)), np.uint8),
        ("p_doc", (120, 160), np.float16),
        ("d_edge", (2, 120, 160), np.float16),
        ("p_finger", (120, 160), np.float16),
        ("weight", (), np.float32),
    )


def discover_shard_paths(
    data_dir: pathlib.Path,
    allow_tiny_overlap: bool = False,
) -> tuple[list[ShardRef], list[ShardRef]]:
    return ShardDatasetIndex.discover_shards(data_dir, allow_tiny_overlap=allow_tiny_overlap)


def _docseg_rgb_240x320_from_shard(d: Mapping[str, np.ndarray]) -> np.ndarray:
    """Derive exact [240, 320, 3] uint8 landscape RGB for opt-in 3-ch DocSeg ablation."""
    files = list(d.keys())
    if "rgb_736x512_u8" in files or "rgb_736x512" in files:
        if "rgb_736x512_u8" in files:
            port_hwc = np.transpose(d["rgb_736x512_u8"], (1, 2, 0)).astype(np.float32)
        else:
            port_hwc = np.clip(
                np.transpose(d["rgb_736x512"], (1, 2, 0)) * 255.0, 0.0, 255.0
            ).astype(np.float32)
        # Inverse of sensor_to_portrait_rgb_u8's rot90(k=-1): rotate 90 deg CCW -> landscape (512, 736, 3)
        land_hwc = np.ascontiguousarray(np.rot90(port_hwc, k=1))
        resized = resize_bilinear_rgb_float(land_hwc, 320, 240)
        return np.clip(resized + 0.5, 0.0, 255.0).astype(np.uint8)
    # Fallback: BT.601 full-range inverse from YCbCr channels of docseg_input
    ycrcb = d["docseg_input"].astype(np.float32)
    y = ycrcb[..., 0]
    cb = ycrcb[..., 1] - 128.0
    cr = ycrcb[..., 2] - 128.0
    r = np.clip(y + 1.402 * cr, 0.0, 255.0)
    g = np.clip(y - 0.344136 * cb - 0.714136 * cr, 0.0, 255.0)
    b = np.clip(y + 1.772 * cb, 0.0, 255.0)
    return np.stack([r, g, b], axis=-1).astype(np.uint8)


def _decode_shard_dict(
    d: Mapping[str, np.ndarray], key_name: str, input_channels: int = 4
) -> dict[str, Any]:
    c_crease = d["c_crease"].astype(np.float32)  # (2, 65, 45)
    c_gut_45 = np.max(c_crease[1], axis=0)  # (45,)
    gut_160 = np.interp(np.linspace(0, 44, 160), np.arange(45), c_gut_45).astype(np.float32)
    gutter_map = np.broadcast_to(gut_160[None, :], (120, 160)).copy()
    d_edge_2ch = np.stack([d["d_edge"].astype(np.float32), gutter_map], axis=0)
    files = list(d.keys())
    x_arr = (
        _docseg_rgb_240x320_from_shard(d)
        if int(input_channels) == 3
        else d["docseg_input"].astype(np.uint8)
    )
    return {
        "path": key_name,
        "x": x_arr,
        "p_doc": d["p_doc"].astype(np.float32),
        "d_edge": d_edge_2ch,
        "p_finger": d["p_finger"].astype(np.float32),
        "quad_corners_320": (
            d["quad_corners_320"].astype(np.float32) if "quad_corners_320" in files else None
        ),
        "is_white_negative": bool(d["is_white_negative"]),
        "split": str(d["split"]),
    }


def load_shard_item(
    entry: pathlib.Path | ShardRef,
    reader: ShardReader | None = None,
    label_override: LabelOverrideStore | None = None,
    input_channels: int = 4,
) -> dict[str, Any]:
    shard_fields = DOCSEG_SHARD_FIELDS_RGB3 if int(input_channels) == 3 else DOCSEG_SHARD_FIELDS
    if isinstance(entry, ShardRef):
        if reader is not None:
            return _decode_shard_dict(
                reader.load_dict(entry, keys=shard_fields),
                f"{entry.path}#shard_{entry.scene_idx:06d}",
                input_channels=input_channels,
            )
        local_reader = ShardReader(max_open_fds=8, label_override=label_override)
        try:
            return _decode_shard_dict(
                local_reader.load_dict(entry, keys=shard_fields),
                f"{entry.path}#shard_{entry.scene_idx:06d}",
                input_channels=input_channels,
            )
        finally:
            local_reader.close()
    with np.load(entry, allow_pickle=False) as d:
        raw: dict[str, np.ndarray] = {k: d[k] for k in shard_fields if k in d.files}
        if label_override is not None and "scene_idx" in d.files:
            ov = label_override.read_labels(int(d["scene_idx"]), keys=shard_fields)
            if ov:
                raw.update(ov)
        return _decode_shard_dict(raw, str(entry), input_channels=input_channels)


def _random_crop_docseg_sample(
    out_i: np.ndarray,
    idx: int,
    rng: np.random.Generator,
    targets: tuple[np.ndarray | None, np.ndarray | None, np.ndarray | None],
) -> None:
    scale = float(rng.uniform(0.75, 0.96))
    crop_h_out = max(16, min(120, round(120 * scale)))
    crop_w_out = max(16, min(160, round(160 * scale)))
    y0_out = int(rng.integers(0, 120 - crop_h_out + 1))
    x0_out = int(rng.integers(0, 160 - crop_w_out + 1))

    crop_h_in, crop_w_in = crop_h_out * 2, crop_w_out * 2
    y0_in, x0_in = y0_out * 2, x0_out * 2
    sy_in = np.minimum((np.arange(240, dtype=np.int64) * crop_h_in) // 240, crop_h_in - 1)
    sx_in = np.minimum((np.arange(320, dtype=np.int64) * crop_w_in) // 320, crop_w_in - 1)
    sub_x = out_i[y0_in : y0_in + crop_h_in, x0_in : x0_in + crop_w_in, :3]
    out_i[..., :3] = sub_x[sy_in[:, None], sx_in[None, :]]

    sy_out = np.minimum((np.arange(120, dtype=np.int64) * crop_h_out) // 120, crop_h_out - 1)
    sx_out = np.minimum((np.arange(160, dtype=np.int64) * crop_w_out) // 160, crop_w_out - 1)
    for tgt in targets:
        if tgt is not None:
            sub_t = tgt[idx, :, y0_out : y0_out + crop_h_out, x0_out : x0_out + crop_w_out]
            tgt[idx] = sub_t[:, sy_out[:, None], sx_out[None, :]]


def _photometric_augment_docseg_sample(out_i: np.ndarray, rng: np.random.Generator) -> None:
    if out_i.shape[-1] == 3:
        if rng.random() < 0.7:
            wb_gain = rng.uniform(0.86, 1.14, size=(1, 1, 3)).astype(np.float32)
            bias = float(rng.uniform(-14.0, 14.0))
            out_i[...] = np.clip(out_i * wb_gain + bias, 0.0, 255.0)
        if rng.random() < 0.25:
            out_i[...] = (
                0.25 * np.roll(out_i, -1, axis=1) + 0.5 * out_i + 0.25 * np.roll(out_i, 1, axis=1)
            )
        return

    if rng.random() < 0.7:
        gain = rng.uniform(0.85, 1.15)
        bias = rng.uniform(-14.0, 14.0)
        out_i[..., 0] = np.clip(out_i[..., 0] * gain + bias, 0.0, 255.0)
    if rng.random() < 0.6:
        cb_shift = rng.uniform(-8.0, 8.0)
        cr_shift = rng.uniform(-8.0, 8.0)
        out_i[..., 1] = np.clip(out_i[..., 1] + cb_shift, 0.0, 255.0)
        out_i[..., 2] = np.clip(out_i[..., 2] + cr_shift, 0.0, 255.0)
    if rng.random() < 0.25:
        y = out_i[..., 0]
        out_i[..., 0] = 0.25 * np.roll(y, -1, axis=1) + 0.5 * y + 0.25 * np.roll(y, 1, axis=1)

    y_i = np.clip(np.rint(out_i[..., 0]), 0, 255).astype(np.int32)
    yn_i = np.empty_like(y_i)
    yn_i[:-1, :] = y_i[1:, :]
    yn_i[-1, :] = y_i[-1, :]
    out_i[..., 0] = y_i.astype(np.float32)
    out_i[..., 3] = np.clip(np.abs(y_i - yn_i) * 4, 0, 255).astype(np.float32)


def augment_docseg_batch(
    x_np: np.ndarray,
    rng: np.random.Generator,
    yb_doc: np.ndarray | None = None,
    yb_edge: np.ndarray | None = None,
    yb_fng: np.ndarray | None = None,
) -> np.ndarray | tuple[np.ndarray, np.ndarray | None, np.ndarray | None, np.ndarray | None]:
    """Applies random scale/crop, photometric, WB, blur augmentation and recomputes exact 240p channel-3 HP."""
    out = x_np.astype(np.float32).copy()
    doc_out = yb_doc.copy() if yb_doc is not None else None
    edge_out = yb_edge.copy() if yb_edge is not None else None
    fng_out = yb_fng.copy() if yb_fng is not None else None
    targets = (doc_out, edge_out, fng_out)

    for i in range(out.shape[0]):
        if rng.random() < 0.5:
            _random_crop_docseg_sample(out[i], i, rng, targets)
        _photometric_augment_docseg_sample(out[i], rng)

    out_u8 = np.clip(out, 0.0, 255.0).astype(np.uint8)
    if yb_doc is not None or yb_edge is not None or yb_fng is not None:
        return out_u8, doc_out, edge_out, fng_out
    return out_u8


def build_docseg_shard_dataset(
    paths: Sequence[ShardRef | pathlib.Path],
    seed: int,
    train: bool = True,
    *,
    packed_cache: PackedTensorFile | None = None,
    label_override: LabelOverrideStore | None = None,
    input_channels: int = 4,
):
    _, dataset_cls = _require_torch_data()

    class DocSegShardDataset(dataset_cls):
        def __init__(self) -> None:
            self.paths = list(paths)
            self.seed = seed
            self.train = train
            self.packed_cache = packed_cache
            self.label_override = label_override
            self.input_channels = int(input_channels)
            self._epoch = mp.Value("i", 0)
            self._reader: ShardReader | None = None

        def set_epoch(self, epoch: int) -> None:
            self._epoch.value = int(epoch)

        def __len__(self) -> int:
            return len(self.paths)

        def __getitem__(self, index: int):
            if self.packed_cache is not None:
                rec = self.packed_cache.read_record(index)
                xb = rec["x"][None, ...]
                yd = rec["p_doc"].astype(np.float32)[None, None, ...]
                ye = rec["d_edge"].astype(np.float32)[None, ...]
                yf = rec["p_finger"].astype(np.float32)[None, None, ...]
                w_val = np.float32(rec["weight"])
            else:
                if self._reader is None:
                    self._reader = ShardReader(max_open_fds=512, label_override=self.label_override)
                it = load_shard_item(
                    self.paths[index],
                    self._reader,
                    label_override=self.label_override,
                    input_channels=self.input_channels,
                )
                xb = it["x"][None, ...]
                yd = it["p_doc"][None, None, ...]
                ye = it["d_edge"][None, ...]
                yf = it["p_finger"][None, None, ...]
                w_val = np.float32(1.5 if it["is_white_negative"] else 1.0)
            if self.train:
                ep = int(self._epoch.value)
                rng = np.random.default_rng(
                    derive_seed(self.seed, ep * 1_000_000 + index, "docseg_aug")
                )
                aug = augment_docseg_batch(xb, rng, yb_doc=yd, yb_edge=ye, yb_fng=yf)
                if not isinstance(aug, tuple) or aug[1] is None or aug[2] is None or aug[3] is None:
                    raise RuntimeError(
                        "Expected 4 non-None arrays from augment_docseg_batch when targets provided"
                    )
                xb, yd, ye, yf = aug[0], aug[1], aug[2], aug[3]
            return xb[0], yd[0], ye[0], yf[0], w_val

    return DocSegShardDataset()


def open_docseg_packed_cache(
    cfg: DocSegTrainConfig,
    train_paths: list[ShardRef],
    label_override: LabelOverrideStore | None,
    workers: int,
    *,
    need_train_cache: bool,
) -> tuple[PackedTensorFile | None, pathlib.Path | None, bool]:
    if not (
        cfg.use_packed_cache and need_train_cache and (not cfg.smoke) and len(train_paths) >= 256
    ):
        return None, None, False
    in_ch = int(cfg.input_channels)
    if cfg.checkpoint_dir is None:
        cfg.out_onnx.parent.mkdir(parents=True, exist_ok=True)
    cache_root = (
        (cfg.checkpoint_dir / "cache")
        if cfg.checkpoint_dir is not None
        else pathlib.Path(
            tempfile.mkdtemp(prefix="macrodoc_docseg_cache_", dir=str(cfg.out_onnx.parent))
        )
    )
    ephemeral_cache_root = cfg.checkpoint_dir is None
    cache_root.mkdir(parents=True, exist_ok=True)
    source_sig = {
        "n": len(train_paths),
        "first": train_paths[0].scene_idx
        if isinstance(train_paths[0], ShardRef)
        else str(train_paths[0]),
        "last": train_paths[-1].scene_idx
        if isinstance(train_paths[-1], ShardRef)
        else str(train_paths[-1]),
        "override_sha": label_override.meta.get("bin_sha256")
        if label_override is not None
        else None,
        "input_channels": in_ch,
    }

    def _extract_docseg(ref: ShardRef | pathlib.Path, reader: ShardReader) -> dict[str, Any]:
        it = load_shard_item(ref, reader, label_override=label_override, input_channels=in_ch)
        return {
            "x": it["x"],
            "p_doc": it["p_doc"].astype(np.float16),
            "d_edge": it["d_edge"].astype(np.float16),
            "p_finger": it["p_finger"].astype(np.float16),
            "weight": np.float32(1.5 if it["is_white_negative"] else 1.0),
        }

    packed = PackedTensorFile.build_or_open(
        PackedTensorSpec(
            cache_dir=cache_root,
            name=f"docseg_train_c{in_ch}",
            refs=train_paths,
            field_specs=_docseg_packed_spec(in_ch),
            extract_fn=_extract_docseg,
            source_sig=source_sig,
            min_free_gb=16.0,
            num_threads=min(8, max(2, workers or 4)),
            label_override=label_override,
        )
    )
    return packed, cache_root, ephemeral_cache_root


def build_docseg_train_loader(
    train_paths: list[ShardRef],
    *,
    packed_cache: PackedTensorFile | None,
    label_override: LabelOverrideStore | None,
    in_ch: int,
    batch_size: int,
    workers: int,
    device: torch.device,
) -> tuple[Any, ChunkBlockSampler | None, Any]:
    data_loader_cls, _ = _require_torch_data()
    train_ds = build_docseg_shard_dataset(
        train_paths,
        seed=20261213,
        train=True,
        packed_cache=packed_cache,
        label_override=label_override,
        input_channels=in_ch,
    )
    use_block_sampler = (
        packed_cache is None
        and bool(train_paths)
        and isinstance(train_paths[0], ShardRef)
        and len(train_paths) >= 64
    )
    sampler = (
        ChunkBlockSampler(train_paths, block_chunks=16, seed=20261213)
        if use_block_sampler
        else None
    )
    loader_kwargs: dict[str, Any] = {
        "batch_size": batch_size,
        "num_workers": workers,
        "pin_memory": (device.type == "cuda"),
    }
    if sampler is not None:
        loader_kwargs["sampler"] = sampler
    else:
        loader_kwargs["shuffle"] = True
    if workers > 0:
        loader_kwargs["persistent_workers"] = True
        loader_kwargs["prefetch_factor"] = 4
    return train_ds, sampler, data_loader_cls(train_ds, **loader_kwargs)
