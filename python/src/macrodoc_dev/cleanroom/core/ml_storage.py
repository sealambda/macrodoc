# SPDX-License-Identifier: MPL-2.0
"""Deterministic seeding, atomic I/O, chunked `.tar` shard storage, and `LabelOverrideStore`.

Top-level imports stay restricted to Python stdlib + NumPy so Blender's bundled Python 3.11
and pure-Nix CLI checks can import this module directly without PyTorch or ONNX Runtime.
"""

from __future__ import annotations

import contextlib
import hashlib
import io
import json
import os
import resource
import tarfile
import threading
import zipfile
from collections import OrderedDict
from collections.abc import Iterator
from dataclasses import dataclass
from pathlib import Path
from typing import Any

import numpy as np

from macrodoc_dev.paths import repo_root as _canonical_repo_root

SOURCE_MTIME = 1765411200
SOURCE_ZIP_DATETIME = (2025, 12, 11, 0, 0, 0)
CHUNK_MANIFEST_SCHEMA_VERSION = 1

BANNED_PROVENANCE_TOKENS = (
    "gutenberg",
    "doc3d",
    "warpdoc",
    "dir300",
    "fh2019ustc",
    "surya",
    "makehuman",
    "mpfb",
    "agpl",
)


def repo_root() -> Path:
    return _canonical_repo_root()


def derive_seed(global_seed: int, index: int, domain: str = "scene") -> int:
    """Pure 64-bit index-deterministic seed derived strictly from (global_seed, index, domain)."""
    payload = f"{domain}:{int(global_seed)}:{int(index)}".encode()
    digest = hashlib.blake2b(payload, digest_size=8).digest()
    return int.from_bytes(digest, "little")


def sha256_file(path: Path) -> str:
    h = hashlib.sha256()
    with path.open("rb") as f:
        while True:
            chunk = f.read(1 << 20)
            if not chunk:
                break
            h.update(chunk)
    return h.hexdigest()


def atomic_write_bytes(path: Path, data: bytes) -> None:
    """Atomically write bytes via `.tmp.<pid>` + flush + fsync + os.replace."""
    path.parent.mkdir(parents=True, exist_ok=True)
    tmp_path = path.with_name(f".{path.name}.tmp.{os.getpid()}.{threading.get_ident()}")
    try:
        with tmp_path.open("wb") as f:
            f.write(data)
            f.flush()
            os.fsync(f.fileno())
        os.replace(tmp_path, path)
    finally:
        if tmp_path.exists():
            tmp_path.unlink(missing_ok=True)


def atomic_write_text(path: Path, text: str, encoding: str = "utf-8") -> None:
    atomic_write_bytes(path, text.encode(encoding))


def atomic_write_json(path: Path, payload: object) -> None:
    atomic_write_text(path, json.dumps(payload, indent=2) + "\n")


def _pid_is_alive(pid: int) -> bool:
    if pid <= 0:
        return False
    try:
        os.kill(pid, 0)
    except ProcessLookupError:
        return False
    except PermissionError:
        return True
    except OSError:
        return False
    else:
        return True


def cleanup_stale_tmps(directory: Path) -> int:
    """Remove abandoned `.tmp.<pid>` artifacts only when their owning PID is no longer alive."""
    if not directory.exists():
        return 0
    removed = 0
    for cand in directory.rglob("*.tmp.*"):
        if cand.is_file():
            suffix = cand.name.rsplit(".tmp.", 1)[-1]
            pid_str = suffix.split(".", 1)[0]
            if pid_str.isdigit() and _pid_is_alive(int(pid_str)):
                continue
            try:
                cand.unlink()
                removed += 1
            except OSError:
                pass
    return removed


def encode_npz_bytes(arrays: dict[str, Any], compresslevel: int = 1) -> bytes:
    """Encode arrays into an uncompressed/fast-deflate `.npz` zip buffer in RAM."""
    buf = io.BytesIO()
    compression = zipfile.ZIP_STORED if compresslevel <= 0 else zipfile.ZIP_DEFLATED
    kwargs: dict[str, Any] = {"compression": compression}
    if compresslevel > 0:
        kwargs["compresslevel"] = int(compresslevel)
    with zipfile.ZipFile(buf, "w", **kwargs) as zf:
        for key, val in arrays.items():
            nb = io.BytesIO()
            np.save(nb, np.asanyarray(val), allow_pickle=False)
            zinfo = zipfile.ZipInfo(filename=f"{key}.npy", date_time=SOURCE_ZIP_DATETIME)
            zf.writestr(zinfo, nb.getvalue(), compress_type=compression)
    return buf.getvalue()


@dataclass(frozen=True)
class ChunkTarSpec:
    start: int
    count: int
    seed: int
    physics_level: str
    samples: int
    compact_shards: bool
    docs_count: int | None = None


@dataclass(frozen=True)
class ShardMetadata:
    scene_idx: int
    split: str
    is_white_negative: bool
    det_j_min: float
    doc_idx: int
    deform_mode: str
    hdri_id: str
    surface_id: str


class ChunkTarWriter:
    """Writes indexed sequential shard `.tar` chunks + atomic SHA-256 manifest."""

    def __init__(self, chunks_dir: Path, chunk_id: int, spec: ChunkTarSpec) -> None:
        self.chunks_dir = Path(chunks_dir)
        self.chunks_dir.mkdir(parents=True, exist_ok=True)
        self.chunk_id = int(chunk_id)
        self.tar_path = self.chunks_dir / f"chunk_{self.chunk_id:06d}.tar"
        self.manifest_path = self.chunks_dir / f"chunk_{self.chunk_id:06d}.manifest.json"
        self.tmp_tar_path = self.chunks_dir / f".chunk_{self.chunk_id:06d}.tar.tmp.{os.getpid()}"
        self.meta: dict[str, Any] = {
            "schema_version": CHUNK_MANIFEST_SCHEMA_VERSION,
            "chunk_id": self.chunk_id,
            "start": int(spec.start),
            "count": int(spec.count),
            "seed": int(spec.seed),
            "physics_level": str(spec.physics_level),
            "samples": int(spec.samples),
            "compact_shards": bool(spec.compact_shards),
        }
        if spec.docs_count is not None:
            self.meta["docs_count"] = int(spec.docs_count)
        self._records: list[dict[str, Any]] = []
        self._closed = False
        self._stack = contextlib.ExitStack()
        self._file = self._stack.enter_context(self.tmp_tar_path.open("wb"))
        self._tar = self._stack.enter_context(tarfile.TarFile(fileobj=self._file, mode="w"))

    def add_shard(self, npz_bytes: bytes, meta: ShardMetadata) -> None:
        if self._closed:
            raise RuntimeError("ChunkTarWriter already committed or closed")
        member_name = f"shard_{int(meta.scene_idx):06d}.npz"
        ti = tarfile.TarInfo(name=member_name)
        ti.size = len(npz_bytes)
        ti.mtime = SOURCE_MTIME
        ti.mode = 0o644
        self._tar.addfile(ti, io.BytesIO(npz_bytes))
        padded_size = ((len(npz_bytes) + 511) // 512) * 512
        data_offset = int(self._tar.offset) - padded_size
        self._records.append(
            {
                "scene_idx": int(meta.scene_idx),
                "member_name": member_name,
                "offset": int(data_offset),
                "size": int(ti.size),
                "split": str(meta.split),
                "is_white_negative": bool(meta.is_white_negative),
                "det_j_min": float(meta.det_j_min),
                "doc_idx": int(meta.doc_idx),
                "deform_mode": str(meta.deform_mode),
                "hdri_id": str(meta.hdri_id),
                "surface_id": str(meta.surface_id),
            }
        )

    def commit(self) -> dict[str, Any]:
        if self._closed:
            raise RuntimeError("ChunkTarWriter already committed or closed")
        self._tar.close()
        self._file.flush()
        os.fsync(self._file.fileno())
        self._stack.close()
        self._closed = True

        tar_bytes = self.tmp_tar_path.stat().st_size
        tar_sha256 = sha256_file(self.tmp_tar_path)
        os.replace(self.tmp_tar_path, self.tar_path)

        manifest = {
            **self.meta,
            "tar_relpath": self.tar_path.name,
            "tar_bytes": int(tar_bytes),
            "tar_sha256": tar_sha256,
            "rendered_count": len(self._records),
            "shards": self._records,
        }
        atomic_write_json(self.manifest_path, manifest)
        return manifest

    def abort(self) -> None:
        if not self._closed:
            with contextlib.suppress(OSError, tarfile.TarError):
                self._stack.close()
            self._closed = True
        self.tmp_tar_path.unlink(missing_ok=True)


def _chunk_manifest_matches(
    manifest: dict[str, Any],
    tar_path: Path,
    chunk_id: int,
    *,
    expected_start: int | None,
    expected_count: int | None,
    expected_seed: int | None,
    verify_sha256: bool,
) -> bool:
    header_ok = int(manifest.get("schema_version", -1)) == CHUNK_MANIFEST_SCHEMA_VERSION and int(
        manifest.get("chunk_id", -1)
    ) == int(chunk_id)
    checks = (
        (expected_start, "start"),
        (expected_count, "count"),
        (expected_seed, "seed"),
    )
    fields_ok = all(
        expected is None or int(manifest.get(key, -1)) == int(expected) for expected, key in checks
    )
    shards = manifest.get("shards")
    shards_ok = (
        isinstance(shards, list)
        and bool(shards)
        and (expected_count is None or len(shards) == int(expected_count))
    )
    if not (header_ok and fields_ok and shards_ok) or not isinstance(shards, list):
        return False

    tar_size = tar_path.stat().st_size
    last = shards[-1]
    if (
        tar_size != int(manifest.get("tar_bytes", -1))
        or int(last["offset"]) + int(last["size"]) > tar_size
    ):
        return False
    if verify_sha256:
        expected_sha = str(manifest.get("tar_sha256", ""))
        return len(expected_sha) == 64 and sha256_file(tar_path) == expected_sha
    return True


def verify_chunk_complete(
    chunks_dir: Path,
    chunk_id: int,
    *,
    expected_start: int | None = None,
    expected_count: int | None = None,
    expected_seed: int | None = None,
    verify_sha256: bool = True,
) -> tuple[bool, dict[str, Any] | None]:
    """O(1) verification that a chunk manifest and matching `.tar` payload are intact."""
    chunks_dir = Path(chunks_dir)
    manifest_path = chunks_dir / f"chunk_{int(chunk_id):06d}.manifest.json"
    tar_path = chunks_dir / f"chunk_{int(chunk_id):06d}.tar"
    if not (manifest_path.is_file() and tar_path.is_file()):
        return False, None
    try:
        manifest = json.loads(manifest_path.read_text(encoding="utf-8"))
        ok = isinstance(manifest, dict) and _chunk_manifest_matches(
            manifest,
            tar_path,
            chunk_id,
            expected_start=expected_start,
            expected_count=expected_count,
            expected_seed=expected_seed,
            verify_sha256=verify_sha256,
        )
    except (OSError, json.JSONDecodeError, KeyError, TypeError, ValueError):
        return False, None
    else:
        return (True, manifest) if ok else (False, None)


@dataclass(frozen=True)
class ShardRef:
    scene_idx: int
    split: str
    is_white_negative: bool
    path: Path
    offset: int = 0
    size: int = 0
    is_tar_member: bool = False


LABEL_OVERRIDE_SCHEMA_VERSION = 2
_LABEL_OVERRIDE_SPEC: tuple[tuple[str, tuple[int, ...], Any], ...] = (
    ("w_3d", (3, 65, 45), np.float32),
    ("g0_uv", (2, 65, 45), np.float32),
    ("h_mat", (3, 3), np.float32),
    ("h_inv", (3, 3), np.float32),
    ("delta_uv", (2, 65, 45), np.float32),
    ("c_crease", (2, 65, 45), np.float32),
    ("quad_corners_320", (4, 2), np.float32),
    ("det_j_min", (), np.float32),
)


def compute_record_layout(
    field_specs: tuple[tuple[str, tuple[int, ...], Any], ...],
    align: int = 64,
) -> tuple[int, dict[str, tuple[int, int, tuple[int, ...], np.dtype]]]:
    layout: dict[str, tuple[int, int, tuple[int, ...], np.dtype]] = {}
    offset = 0
    for name, shape, dtype_like in field_specs:
        dt = np.dtype(dtype_like)
        nbytes = int(np.prod(shape) if shape else 1) * dt.itemsize
        layout[name] = (offset, nbytes, tuple(int(s) for s in shape), dt)
        offset += nbytes
    padded = ((offset + align - 1) // align) * align if align > 1 else offset
    return padded, layout


_compute_record_layout = compute_record_layout


def pread_all(fd: int, nbytes: int, offset: int, label: str = "file") -> bytes:
    """POSIX `os.pread` loop guaranteed to read all `nbytes` or raise `EOFError`."""
    chunks: list[bytes] = []
    remaining = int(nbytes)
    pos = int(offset)
    while remaining > 0:
        piece = os.pread(fd, remaining, pos)
        if not piece:
            raise EOFError(f"Unexpected EOF reading {label} offset={offset} size={nbytes}")
        chunks.append(piece)
        pos += len(piece)
        remaining -= len(piece)
    return chunks[0] if len(chunks) == 1 else b"".join(chunks)


def pwrite_all(fd: int, data: bytes | memoryview, offset: int) -> None:
    """POSIX `os.pwrite` loop guaranteed to write the full buffer even on short writes."""
    mv = memoryview(data)
    written = 0
    total = len(mv)
    pos = int(offset)
    while written < total:
        n = os.pwrite(fd, mv[written:], pos + written)
        if n <= 0:
            raise OSError(f"Short pwrite wrote 0 bytes at offset={pos + written}")
        written += n


class LabelOverrideStore:
    """Zero-re-render O(1) `os.pread` sidecar store for deterministic geometry/camera labels."""

    RECORD_BYTES, LAYOUT = compute_record_layout(_LABEL_OVERRIDE_SPEC, align=64)

    def __init__(
        self, bin_path: Path, index_by_scene: dict[int, int], meta: dict[str, Any]
    ) -> None:
        self.bin_path = Path(bin_path)
        self.index_by_scene = index_by_scene
        self.meta = meta
        self._fd: int | None = None
        self._pid = os.getpid()
        self._lock = threading.Lock()

    @classmethod
    def discover(
        cls, data_dir: Path, explicit_path: Path | None = None
    ) -> LabelOverrideStore | None:
        meta_path = (
            Path(explicit_path)
            if explicit_path is not None
            else (Path(data_dir) / "labels_override.json")
        )
        if not meta_path.is_file():
            return None
        meta = json.loads(meta_path.read_text(encoding="utf-8"))
        if int(meta.get("schema_version", -1)) != LABEL_OVERRIDE_SCHEMA_VERSION:
            return None
        bin_path = meta_path.parent / str(meta["bin_relpath"])
        if not bin_path.is_file():
            return None
        if int(bin_path.stat().st_size) != int(meta.get("bin_bytes", -1)):
            return None
        scene_ids = meta.get("scene_indices")
        if isinstance(scene_ids, list):
            idx_map = {int(sid): pos for pos, sid in enumerate(scene_ids)}
        elif "start" in meta and "count" in meta:
            st = int(meta["start"])
            cnt = int(meta["count"])
            idx_map = {st + pos: pos for pos in range(cnt)}
        else:
            return None
        return cls(bin_path, idx_map, meta)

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

    def read_labels(
        self,
        scene_idx: int,
        keys: tuple[str, ...] | None = None,
    ) -> dict[str, np.ndarray] | None:
        slot = self.index_by_scene.get(int(scene_idx))
        if slot is None:
            return None
        fd = self._get_fd()
        offset = slot * self.RECORD_BYTES
        raw = pread_all(fd, self.RECORD_BYTES, offset, label=str(self.bin_path))
        out: dict[str, np.ndarray] = {}
        wanted = set(keys) if keys is not None else None
        for name, (foff, fnbytes, shape, dt) in self.LAYOUT.items():
            if wanted is not None and name not in wanted:
                continue
            arr = np.frombuffer(raw, dtype=dt, count=fnbytes // dt.itemsize, offset=foff)
            out[name] = arr.reshape(shape).copy() if shape else np.array(arr[0], dtype=dt)
        return out

    def close(self) -> None:
        with self._lock:
            if self._fd is not None:
                with contextlib.suppress(OSError):
                    os.close(self._fd)
                self._fd = None

    def __del__(self) -> None:
        self.close()


def _safe_fd_limit(requested: int) -> int:
    req = max(1, int(requested))
    with contextlib.suppress(OSError, ValueError):
        soft, _ = resource.getrlimit(resource.RLIMIT_NOFILE)
        if soft > 0:
            return max(16, min(req, int(soft // 2)))
    return min(req, 512)


class ShardReader:
    """Process-safe LRU FD reader supporting indexed tar chunks (`os.pread`), loose `.npz`,
    selective zip-entry decoding, and optional O(1) `LabelOverrideStore` layering."""

    def __init__(
        self,
        max_open_fds: int = 512,
        label_override: LabelOverrideStore | None = None,
    ) -> None:
        self._max_open = _safe_fd_limit(max_open_fds)
        self._fds: OrderedDict[Path, int] = OrderedDict()
        self._pid = os.getpid()
        self._label_override = label_override

    def _reset_if_forked(self) -> None:
        cur = os.getpid()
        if cur != self._pid:
            # Child process after fork must never close or reuse parent descriptors unpredictably.
            self._fds.clear()
            self._pid = cur

    def _get_fd(self, path: Path) -> int:
        self._reset_if_forked()
        fd = self._fds.get(path)
        if fd is not None:
            self._fds.move_to_end(path)
            return fd
        fd = os.open(path, os.O_RDONLY)
        self._fds[path] = fd
        while len(self._fds) > self._max_open:
            _, old_fd = self._fds.popitem(last=False)
            with contextlib.suppress(OSError):
                os.close(old_fd)
        return fd

    @staticmethod
    def _read_npz_selected(
        file_or_bytes: io.BytesIO | Path,
        keys: tuple[str, ...] | None,
    ) -> dict[str, np.ndarray]:
        if keys is None:
            with np.load(file_or_bytes, allow_pickle=False) as d:
                return {k: d[k] for k in d.files}
        out: dict[str, np.ndarray] = {}
        with zipfile.ZipFile(file_or_bytes, "r") as zf:
            names = set(zf.namelist())
            for k in keys:
                member = f"{k}.npy" if f"{k}.npy" in names else (k if k in names else None)
                if member is None:
                    continue
                with zf.open(member, "r") as mf:
                    out[k] = np.lib.format.read_array(mf, allow_pickle=False)
        return out

    def load_dict(
        self,
        ref: ShardRef,
        keys: tuple[str, ...] | None = None,
    ) -> dict[str, np.ndarray]:
        override_keys: dict[str, np.ndarray] | None = None
        read_keys = keys
        if self._label_override is not None:
            override_keys = self._label_override.read_labels(ref.scene_idx, keys=keys)
            if override_keys and keys is not None:
                rem = tuple(k for k in keys if k not in override_keys)
                read_keys = rem
        result: dict[str, np.ndarray] = {}
        if read_keys is None or len(read_keys) > 0:
            if ref.is_tar_member:
                fd = self._get_fd(ref.path)
                payload = pread_all(fd, ref.size, ref.offset, label=str(ref.path))
                result = self._read_npz_selected(io.BytesIO(payload), read_keys)
            else:
                result = self._read_npz_selected(ref.path, read_keys)
        if override_keys:
            result.update(override_keys)
        return result

    def close(self) -> None:
        for fd in list(self._fds.values()):
            with contextlib.suppress(OSError):
                os.close(fd)
        self._fds.clear()

    def __del__(self) -> None:
        self.close()


class ChunkBlockSampler:
    """Chunk-aware block-interleaved epoch sampler maximizing OS page-cache locality
    across 391 `.tar` chunks while preserving cross-chunk stochastic mixing."""

    def __init__(self, refs: list[Any], *, block_chunks: int = 16, seed: int = 20261213) -> None:
        self.n = len(refs)
        self.block_chunks = max(1, int(block_chunks))
        self.seed = int(seed)
        self._epoch = 0
        groups: dict[str, list[int]] = {}
        for idx, ref in enumerate(refs):
            key = str(ref.path) if isinstance(ref, ShardRef) else str(Path(ref).parent)
            groups.setdefault(key, []).append(idx)
        self._chunk_groups: list[list[int]] = [groups[k] for k in sorted(groups.keys())]

    def set_epoch(self, epoch: int) -> None:
        self._epoch = int(epoch)

    def __len__(self) -> int:
        return self.n

    def __iter__(self) -> Iterator[int]:
        rng = np.random.default_rng(derive_seed(self.seed, self._epoch, "chunk_block_sampler"))
        if len(self._chunk_groups) <= 1:
            order = rng.permutation(self.n)
            return iter(order.tolist())
        chunk_order = rng.permutation(len(self._chunk_groups))
        indices: list[int] = []
        bc = self.block_chunks
        for b0 in range(0, len(chunk_order), bc):
            block: list[int] = []
            for ci in chunk_order[b0 : b0 + bc]:
                block.extend(self._chunk_groups[int(ci)])
            arr = np.asarray(block, dtype=np.int64)
            rng.shuffle(arr)
            indices.extend(arr.tolist())
        return iter(indices)


def _discover_chunk_refs(chunks_dir: Path, manifest_paths: list[Path]) -> list[ShardRef]:
    refs: list[ShardRef] = []
    for mp in manifest_paths:
        manifest = json.loads(mp.read_text(encoding="utf-8"))
        tar_path = chunks_dir / str(manifest["tar_relpath"])
        if not tar_path.is_file():
            raise FileNotFoundError(f"Missing chunk tar {tar_path} referenced by {mp}")
        refs.extend(
            ShardRef(
                scene_idx=int(rec["scene_idx"]),
                split=str(rec["split"]),
                is_white_negative=bool(rec["is_white_negative"]),
                path=tar_path,
                offset=int(rec["offset"]),
                size=int(rec["size"]),
                is_tar_member=True,
            )
            for rec in manifest["shards"]
        )
    refs.sort(key=lambda r: r.scene_idx)
    return refs


def _discover_loose_refs(data_dir: Path) -> list[ShardRef]:
    loose_paths = sorted(data_dir.glob("shard_*.npz"))
    if not loose_paths:
        raise FileNotFoundError(f"No chunk manifests or shard_*.npz found in {data_dir}")
    refs: list[ShardRef] = []
    for p in loose_paths:
        with np.load(p, allow_pickle=False) as d:
            split = str(d["split"])
            is_white = bool(d["is_white_negative"])
            scene_idx = int(d["scene_idx"]) if "scene_idx" in d.files else len(refs)
        refs.append(
            ShardRef(
                scene_idx=scene_idx,
                split=split,
                is_white_negative=is_white,
                path=p,
                is_tar_member=False,
            )
        )
    return refs


class ShardDatasetIndex:
    """O(1) shard discovery supporting both `chunks/chunk_*.manifest.json` and loose `shard_*.npz`."""

    @staticmethod
    def discover_shards(
        data_dir: Path,
        allow_tiny_overlap: bool = False,
    ) -> tuple[list[ShardRef], list[ShardRef]]:
        data_dir = Path(data_dir)
        chunks_dir = data_dir / "chunks"
        manifest_paths = (
            sorted(chunks_dir.glob("chunk_*.manifest.json")) if chunks_dir.is_dir() else []
        )
        refs = (
            _discover_chunk_refs(chunks_dir, manifest_paths)
            if manifest_paths
            else _discover_loose_refs(data_dir)
        )
        if not refs:
            raise FileNotFoundError(f"Discovered 0 shards in {data_dir}")

        train_refs = [r for r in refs if r.split != "val"]
        val_refs = [r for r in refs if r.split == "val"]
        if not val_refs:
            if len(refs) >= 10:
                raise RuntimeError(
                    f"No validation shards (split=='val') found across {len(refs)} shards; "
                    "refusing silent train/val overlap"
                )
            if allow_tiny_overlap:
                val_refs = train_refs[-max(1, len(train_refs) // 10) :]
            elif len(train_refs) >= 2:
                val_refs = [train_refs.pop()]
            else:
                raise RuntimeError(
                    "Need at least 2 shards (or --allow-tiny-overlap for < 10 shards) when split=='val' is absent"
                )

        overlap = {r.scene_idx for r in train_refs} & {r.scene_idx for r in val_refs}
        if overlap and (len(refs) >= 10 or not allow_tiny_overlap):
            raise RuntimeError(f"Train/val overlap detected across {len(overlap)} shard(s)")

        return train_refs, val_refs
