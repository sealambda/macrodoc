#!/usr/bin/env python3
# SPDX-License-Identifier: MPL-2.0
"""O(N) pure-CPU deterministic label sidecar builder for MacroDoc-Synth3D-CC0.

Recomputes `(w_3d, g0_uv, c_crease, det_j_min, quad_corners_320)` strictly from
`(seed, scene_idx, physics_level, docs_count)` in pure NumPy without launching Blender Cycles,
writing compact `labels_override.bin` + `labels_override.json` automatically layered by `ShardReader`.
"""

from __future__ import annotations

import argparse
import json
import os
import sys
import time
from concurrent.futures import ProcessPoolExecutor
from dataclasses import dataclass
from pathlib import Path
from typing import Any

import numpy as np

from macrodoc_dev.cleanroom.core.ml_pipeline_common import (
    LABEL_OVERRIDE_SCHEMA_VERSION,
    LabelOverrideStore,
    ShardDatasetIndex,
    atomic_write_json,
    sha256_file,
)
from macrodoc_dev.cleanroom.core.origami_geometry import (
    build_deterministic_scene_pools,
    recompute_scene_labels,
)


@dataclass
class _WorkerState:
    pools: dict[str, Any] | None = None
    seed: int = 20261213
    physics: str = "full"


_WORKER_STATE = _WorkerState()


def _init_worker(seed: int, physics_level: str, docs_count: int) -> None:
    _WORKER_STATE.seed = int(seed)
    _WORKER_STATE.physics = str(physics_level)
    _WORKER_STATE.pools = build_deterministic_scene_pools(int(docs_count))


def _recompute_batch_records(scene_indices: list[int]) -> bytes:
    """Compute a contiguous block of packed `LabelOverrideStore` records in one worker call."""
    if _WORKER_STATE.pools is None:
        raise RuntimeError("Worker pools were not initialized before _recompute_batch_records")
    rec_bytes = LabelOverrideStore.RECORD_BYTES
    layout = LabelOverrideStore.LAYOUT
    out = bytearray(len(scene_indices) * rec_bytes)
    mv = memoryview(out)
    for pos, sidx in enumerate(scene_indices):
        lbl = recompute_scene_labels(
            sidx,
            seed=_WORKER_STATE.seed,
            physics_level=_WORKER_STATE.physics,
            pools=_WORKER_STATE.pools,
        )
        base = pos * rec_bytes
        for fname, (foff, fnbytes, _shape, dt) in layout.items():
            raw = np.ascontiguousarray(lbl[fname], dtype=dt).tobytes()
            mv[base + foff : base + foff + fnbytes] = raw
    return bytes(out)


def _discover_scene_indices_and_meta(
    scene_dir: Path,
    *,
    explicit_count: int | None,
    explicit_seed: int | None,
    explicit_physics: str | None,
    explicit_docs_count: int | None,
) -> tuple[list[int], int, str, int]:
    chunks_dir = scene_dir / "chunks"
    manifests = sorted(chunks_dir.glob("chunk_*.manifest.json")) if chunks_dir.is_dir() else []
    scene_ids: list[int] = []
    seed = explicit_seed
    physics = explicit_physics
    docs_count = explicit_docs_count

    if manifests:
        for mp in manifests:
            m = json.loads(mp.read_text(encoding="utf-8"))
            if seed is None and "seed" in m:
                seed = int(m["seed"])
            if physics is None and "physics_level" in m:
                physics = str(m["physics_level"])
            if docs_count is None and "docs_count" in m:
                docs_count = int(m["docs_count"])
            scene_ids.extend(int(rec["scene_idx"]) for rec in m.get("shards", []))
        scene_ids = sorted(set(scene_ids))
    elif explicit_count is not None:
        scene_ids = list(range(int(explicit_count)))
    else:
        tr, va = ShardDatasetIndex.discover_shards(scene_dir, allow_tiny_overlap=True)
        scene_ids = sorted({r.scene_idx for r in (tr + va)})

    if seed is None:
        seed = 20261213
    if physics is None:
        physics = "full"
    if docs_count is None:
        docs_count = 25000
    return scene_ids, seed, physics, docs_count


def _verify_manifest_doc_idx_alignment(
    scene_dir: Path,
    *,
    seed: int,
    physics_level: str,
    docs_count: int,
    max_checks: int = 8,
) -> None:
    """Guard against silently writing wrong labels if `--docs-count` or `--seed` mismatches existing chunks."""
    chunks_dir = Path(scene_dir) / "chunks"
    manifests = sorted(chunks_dir.glob("chunk_*.manifest.json")) if chunks_dir.is_dir() else []
    if not manifests:
        return
    pools = build_deterministic_scene_pools(docs_count)
    checked = 0
    for mp in manifests:
        meta = json.loads(mp.read_text(encoding="utf-8"))
        for rec in meta.get("shards", []):
            if "doc_idx" not in rec:
                continue
            sidx = int(rec["scene_idx"])
            stored_doc = int(rec["doc_idx"])
            lbl = recompute_scene_labels(sidx, seed=seed, physics_level=physics_level, pools=pools)
            if int(lbl["doc_idx"]) != stored_doc:
                raise RuntimeError(
                    f"Manifest doc_idx mismatch on scene {sidx}: manifest has doc_idx={stored_doc}, "
                    f"recomputed doc_idx={lbl['doc_idx']} for seed={seed} docs_count={docs_count}. "
                    f"Pass the exact --docs-count / --seed used during rendering."
                )
            checked += 1
            if checked >= max_checks:
                return


def build_sidecar_labels(
    scene_dir: Path,
    *,
    scene_indices: list[int],
    seed: int,
    physics_level: str,
    docs_count: int,
    workers: int,
    verify_doc_idx: bool = False,
) -> dict[str, Any]:
    """Build `<scene_dir>/labels_override.bin` + `.json` purely on CPU (zero Blender)."""
    t0 = time.perf_counter()
    scene_dir = Path(scene_dir)
    if verify_doc_idx:
        _verify_manifest_doc_idx_alignment(
            scene_dir, seed=seed, physics_level=physics_level, docs_count=docs_count
        )
    scene_dir.mkdir(parents=True, exist_ok=True)
    bin_path = scene_dir / "labels_override.bin"
    tmp_bin = scene_dir / f".labels_override.bin.tmp.{os.getpid()}"
    meta_path = scene_dir / "labels_override.json"

    # Guard macOS/Windows `spawn` multiprocessing when invoked from inline `<stdin>` scripts.
    main_file = getattr(sys.modules.get("__main__"), "__file__", None)
    can_spawn_pool = bool(main_file and main_file != "<stdin>" and Path(main_file).is_file())
    eff_workers = workers if can_spawn_pool else 1

    n = len(scene_indices)
    batch_size = max(32, min(1024, (n + max(1, eff_workers) * 4 - 1) // max(1, eff_workers * 4)))
    batches = [scene_indices[i : i + batch_size] for i in range(0, n, batch_size)]

    try:
        with tmp_bin.open("wb") as out_f:
            if eff_workers <= 1 or n < 128:
                _init_worker(seed, physics_level, docs_count)
                for b in batches:
                    out_f.write(_recompute_batch_records(b))
            else:
                with ProcessPoolExecutor(
                    max_workers=eff_workers,
                    initializer=_init_worker,
                    initargs=(seed, physics_level, docs_count),
                ) as pool:
                    for block in pool.map(_recompute_batch_records, batches):
                        out_f.write(block)
            out_f.flush()
            os.fsync(out_f.fileno())
        bin_bytes = tmp_bin.stat().st_size
        bin_sha = sha256_file(tmp_bin)
        os.replace(tmp_bin, bin_path)
    finally:
        tmp_bin.unlink(missing_ok=True)

    contiguous = (
        (n > 0)
        and (scene_indices[0] + n - 1 == scene_indices[-1])
        and (all(scene_indices[i] == scene_indices[0] + i for i in range(n)))
    )
    meta: dict[str, Any] = {
        "schema_version": LABEL_OVERRIDE_SCHEMA_VERSION,
        "bin_relpath": bin_path.name,
        "bin_bytes": int(bin_bytes),
        "bin_sha256": bin_sha,
        "record_bytes": LabelOverrideStore.RECORD_BYTES,
        "seed": int(seed),
        "physics_level": str(physics_level),
        "docs_count": int(docs_count),
        "count": n,
    }
    if contiguous:
        meta["start"] = int(scene_indices[0])
    else:
        meta["scene_indices"] = [int(x) for x in scene_indices]
    atomic_write_json(meta_path, meta)

    elapsed = max(1e-6, time.perf_counter() - t0)
    return {
        "mode": "sidecar",
        "count": n,
        "elapsed_sec": round(elapsed, 4),
        "shards_per_sec": round(n / elapsed, 1),
        "bin_bytes": int(bin_bytes),
        "bin_path": str(bin_path),
        "meta_path": str(meta_path),
    }


def main() -> int:
    parser = argparse.ArgumentParser(description="Pure-CPU deterministic label sidecar builder")
    parser.add_argument("--scene-dir", type=Path, required=True)
    parser.add_argument("--mode", choices=("sidecar",), default="sidecar")
    parser.add_argument(
        "--count",
        type=int,
        default=None,
        help="Explicit scene count when synthesizing sidecar without manifests",
    )
    parser.add_argument("--seed", type=int, default=None)
    parser.add_argument("--physics-level", choices=("fast", "full"), default=None)
    parser.add_argument("--docs-count", type=int, default=None)
    parser.add_argument("--workers", type=int, default=min(16, max(1, os.cpu_count() or 4)))
    parser.add_argument("--skip-doc-idx-check", action="store_true")
    args = parser.parse_args()

    scene_ids, seed, physics, docs_count = _discover_scene_indices_and_meta(
        args.scene_dir,
        explicit_count=args.count,
        explicit_seed=args.seed,
        explicit_physics=args.physics_level,
        explicit_docs_count=args.docs_count,
    )
    res = build_sidecar_labels(
        args.scene_dir,
        scene_indices=scene_ids,
        seed=seed,
        physics_level=physics,
        docs_count=docs_count,
        workers=max(1, int(args.workers)),
        verify_doc_idx=(not args.skip_doc_idx_check) and (args.count is None),
    )
    print(json.dumps(res, indent=2))
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
