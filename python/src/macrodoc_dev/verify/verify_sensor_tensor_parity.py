#!/usr/bin/env python3
# SPDX-License-Identifier: MPL-2.0
"""Pre-render sensor/tensor parity, orientation, and ORT Level3 smoke latency gate.

Verifies:
1. --count Typst + Cycles Metal shards exist (rendering missing ones hermetically if needed).
2. Tensor names, dtypes, and NHWC/NCHW shapes match crates/macrodoc-ml/src/ort_runtime.rs and trainers.
3. 90-degree mobile sensor->portrait rotation, UV axis signs ([-1, 1]), and (Y, Cb, Cr, LocalHighPass)
   packing match frame_plane.rs and grid_raster.rs within <= 1 LSB.
4. >= 38% white-on-white hard negatives, 0 NaNs, det_j_min >= 0.15, disjoint train/val split.
5. Smoke static QDQ INT8 export + M5 Pro ORT Level3 latency gates (DocSeg <= 8.0 ms, UVDoc <= 25.0 ms).
"""

from __future__ import annotations

import argparse
import json
import subprocess
import sys
import zipfile
from pathlib import Path

import numpy as np

from macrodoc_dev.blender import resolve_blender_bin as _resolve_blender_path, run_blender_script
from macrodoc_dev.cleanroom.core.ml_pipeline_common import repo_root
from macrodoc_dev.verify.parity_geometry_checks import (
    verify_blender_compositor_socket_guards,
    verify_lsb_and_rotation_parity,
    verify_rust_contracts,
    verify_shards,
)
from macrodoc_dev.verify.parity_storage_checks import (
    verify_determinism_and_atomic_chunk_resume,
    verify_gate_semantics_and_fp16_contract,
    verify_offline_unit_primitives,
)
from macrodoc_dev.verify.parity_training_checks import (
    verify_cjk_and_model_budgets,
    verify_distill_and_qat_smoke,
    verify_optimization_primitives,
    verify_smoke_ort_latency,
    verify_stage_done_o1_resume,
)

__all__ = [
    "ensure_smoke_shards",
    "main",
    "resolve_blender_bin",
    "snapshot_host_blender",
    "verify_blender_compositor_socket_guards",
    "verify_cjk_and_model_budgets",
    "verify_determinism_and_atomic_chunk_resume",
    "verify_distill_and_qat_smoke",
    "verify_gate_semantics_and_fp16_contract",
    "verify_lsb_and_rotation_parity",
    "verify_offline_unit_primitives",
    "verify_optimization_primitives",
    "verify_rust_contracts",
    "verify_shards",
    "verify_smoke_ort_latency",
    "verify_stage_done_o1_resume",
]


def snapshot_host_blender() -> dict[str, str]:
    home = Path.home()
    paths = [
        Path("/Applications/Blender.app"),
        home / "Library" / "Application Support" / "Blender",
        home / "Library" / "Caches" / "Blender",
    ]
    snap: dict[str, str] = {}
    for p in paths:
        if p.exists():
            st = p.stat()
            snap[str(p)] = f"{st.st_mtime_ns}:{st.st_size}"
        else:
            snap[str(p)] = "ABSENT"
    return snap


def resolve_blender_bin() -> str | None:
    found = _resolve_blender_path()
    return str(found) if found is not None else None


def _is_shard_current(path: Path) -> bool:
    if not path.is_file():
        return False
    try:
        with np.load(path) as d:
            has_rgb = ("rgb_736x512" in d.files) or ("rgb_736x512_u8" in d.files)
            return has_rgb and ("unshaded_rgb_u8" in d.files) and ("quad_corners_320" in d.files)
    except (OSError, ValueError, KeyError, EOFError, zipfile.BadZipFile):
        return False


def ensure_smoke_shards(
    count: int,
    data_dir: Path,
    corpus_dir: Path,
    assets_dir: Path,
    samples: int,
) -> list[Path]:
    root = repo_root()
    needed = [data_dir / f"shard_{i:06d}.npz" for i in range(count)]
    stale = [p for p in needed if p.is_file() and not _is_shard_current(p)]
    for p in stale:
        p.unlink()
    missing = [p for p in needed if not p.is_file()]
    if missing:
        manifest = corpus_dir / "provenance_manifest.json"
        need_corpus = True
        if manifest.is_file():
            try:
                mdata = json.loads(manifest.read_text(encoding="utf-8"))
                items = mdata.get("items", [])
                has_cjk = any(
                    it.get("template") == "multilingual_prose" and "CJK" in it.get("scripts", [])
                    for it in items
                )
                if len(items) >= count and has_cjk:
                    need_corpus = False
            except (OSError, ValueError, json.JSONDecodeError):
                need_corpus = True
        if need_corpus:
            print(f"[parity] Generating {count} Typst corpus documents at {corpus_dir}...")
            subprocess.run(
                [
                    sys.executable,
                    "-m",
                    "macrodoc_dev.cleanroom.core.generate_typst_corpus",
                    "--out",
                    str(corpus_dir),
                    "--count",
                    str(count),
                ],
                check=True,
            )

        prov_file = assets_dir / "cc0_provenance.json"
        if not prov_file.is_file():
            print(f"[parity] Fetching CC0-1.0 assets at {assets_dir}...")
            subprocess.run(
                [
                    sys.executable,
                    "-m",
                    "macrodoc_dev.cleanroom.core.fetch_cc0_assets",
                    "--out-dir",
                    str(assets_dir),
                ],
                check=True,
            )

        render_script = (
            root
            / "python"
            / "src"
            / "macrodoc_dev"
            / "cleanroom"
            / "blender"
            / "blender_origami_cloth_render.py"
        )
        print(f"[parity] Rendering {len(missing)} missing Cycles Metal shards (total {count})...")
        run_blender_script(
            render_script,
            [
                "--scene-out",
                str(data_dir),
                "--corpus-dir",
                str(corpus_dir),
                "--assets-dir",
                str(assets_dir),
                "--start",
                "0",
                "--count",
                str(count),
                "--samples",
                str(samples),
            ],
        )

    for p in needed:
        if not p.is_file():
            raise SystemExit(f"FAIL: missing rendered shard {p}")
    return needed


def main() -> int:
    parser = argparse.ArgumentParser(
        description="Pre-render sensor/tensor parity and ORT latency gate"
    )
    parser.add_argument("--count", type=int, default=32)
    parser.add_argument(
        "--data-dir",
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
    parser.add_argument("--samples", type=int, default=8)
    parser.add_argument(
        "--offline-unit",
        action="store_true",
        help="Run all zero-network, non-Blender/non-PyTorch offline unit & contract parity checks",
    )
    args = parser.parse_args()

    host_before = snapshot_host_blender()
    verify_blender_compositor_socket_guards()
    verify_determinism_and_atomic_chunk_resume()
    verify_gate_semantics_and_fp16_contract()
    verify_rust_contracts()
    verify_lsb_and_rotation_parity()
    if args.offline_unit:
        verify_offline_unit_primitives()
        print("verify_sensor_tensor_parity --offline-unit PASSED")
        return 0
    verify_optimization_primitives()
    shards = ensure_smoke_shards(
        args.count, args.data_dir, args.corpus_dir, args.assets_dir, args.samples
    )
    verify_cjk_and_model_budgets(args.corpus_dir)
    docseg_calib, uvdoc_calib = verify_shards(shards)
    verify_smoke_ort_latency(docseg_calib, uvdoc_calib)
    verify_distill_and_qat_smoke(args.data_dir)
    host_after = snapshot_host_blender()
    if host_before != host_after:
        raise SystemExit(f"FAIL: host Blender paths modified: {host_before} != {host_after}")
    print("verify_sensor_tensor_parity PASSED")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
