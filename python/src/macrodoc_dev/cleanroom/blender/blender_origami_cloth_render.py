#!/usr/bin/env python3
# SPDX-License-Identifier: MPL-2.0
"""Blender 4.5+ / 5.2+ Cycles GPU clean-room 3D origami C0-crease and cloth renderer.

Outputs .npz shards containing:
  - rgb_736x512 (float32) or rgb_736x512_u8 (uint8 when --compact-shards): [3, 736, 512] NCHW [0, 1] (90-deg CW rotated)
  - unshaded_rgb_u8: [3, 256, 192] uint8 NCHW DiffCol pass (90-deg CW rotated)
  - docseg_input: [240, 320, 4] uint8 NHWC (Y, Cb, Cr, LocalHighPass)
  - p_doc, d_edge, p_finger: [120, 160] float32
  - quad_corners_320: [4, 2] float32 [TL, TR, BL, BR] in 320x240 landscape sensor coords
  - w_3d: [3, 65, 45] float32
  - g0_uv: [2, 65, 45] float32 in [-1, 1]
  - h_mat: [3, 3] float32 exact projective homography ([0,1]^2 -> [-1,1]^2)
  - h_inv: [3, 3] float32 inverse projective homography ([-1,1]^2 -> [0,1]^2)
  - delta_uv: [2, 65, 45] float32 exact projective residual (g0_uv - H([0,1]^2))
  - c_crease: [2, 65, 45] float32
  - det_j_min: scalar float32 (det J_G / det J_H >= 0.15 validated)

Runs strictly with --background --factory-startup and BLENDER_USER_* / TMPDIR under .direnv/cache/blender/.
"""

from __future__ import annotations

import argparse
import json
import os
import shutil
import sys
import time
import traceback
from concurrent.futures import Future, ThreadPoolExecutor
from dataclasses import dataclass
from pathlib import Path
from typing import Any

import numpy as np

from macrodoc_dev.cleanroom.blender.blender_compositor import (
    RL_DIFF_COL_SOCKETS,
    RL_IMAGE_SOCKETS,
    RL_INDEX_OB_SOCKETS,
    RenderTmpDirs,
    assign_enum_candidate,
    bind_render_layers_node,
    clear_compositor_outputs,
    configure_image_format,
    configure_view_layer_passes,
    find_compositor_output,
    read_pass_index_norm,
    read_pass_rgb_u8,
    read_targa_raw_u8 as _read_targa_raw_u8,
    require_blender,
    resolve_file_output_input,
    resolve_node_socket,
    resolve_render_layer_socket,
    select_render_tmp_root,
    setup_compositor_v4,
    setup_compositor_v5,
)
from macrodoc_dev.cleanroom.blender.blender_scene_setup import (
    PersistentSceneState,
    apply_camera_and_optics,
    apply_scene_lighting_and_geometry,
    configure_cycles_scene,
    init_persistent_scene,
    load_asset_pools,
)
from macrodoc_dev.cleanroom.core.ml_pipeline_common import (
    ChunkTarSpec,
    ChunkTarWriter,
    ShardMetadata,
    atomic_write_bytes,
    cleanup_stale_tmps,
    derive_seed,
    encode_npz_bytes,
    repo_root,
    verify_chunk_complete,
)
from macrodoc_dev.cleanroom.core.origami_geometry import (
    build_deterministic_scene_pools,
    make_scene_rng,
    perspective_matrix_blender,
    quad_corners_320_from_g0_uv,
    recompute_scene_labels,
    synthesize_deformed_grid,
    synthesize_folded_grid,
)
from macrodoc_dev.cleanroom.core.origami_sensor_ops import (
    CREASE_ANGLE_THRESHOLD_DEG,
    DEFORM_MODES,
    DOCSEG_H,
    DOCSEG_OUT_H,
    DOCSEG_OUT_W,
    DOCSEG_W,
    GRID_COLS,
    GRID_ROWS,
    MIN_DET_J,
    SENSOR_H,
    SENSOR_W,
    UVDOC_H,
    UVDOC_W,
    check_boundary_injectivity,
    compute_min_mesh_det_j,
    compute_projective_decomposition,
    compute_signed_edge_distance,
    fit_dlt_homography_from_grid,
    pack_docseg_ycrcb_hp,
    resize_bilinear_rgb_float,
    sample_homography_grid,
    sensor_to_portrait_rgb,
    sensor_to_portrait_rgb_u8,
    sensor_to_unshaded_u8,
    solve_4corner_homography,
)

__all__ = [
    "CREASE_ANGLE_THRESHOLD_DEG",
    "DEFORM_MODES",
    "DOCSEG_H",
    "DOCSEG_OUT_H",
    "DOCSEG_OUT_W",
    "DOCSEG_W",
    "GRID_COLS",
    "GRID_ROWS",
    "MIN_DET_J",
    "RL_DIFF_COL_SOCKETS",
    "RL_IMAGE_SOCKETS",
    "RL_INDEX_OB_SOCKETS",
    "SENSOR_H",
    "SENSOR_W",
    "UVDOC_H",
    "UVDOC_W",
    "BlenderRenderConfig",
    "_read_targa_raw_u8",
    "bind_render_layers_node",
    "build_deterministic_scene_pools",
    "check_boundary_injectivity",
    "compute_min_mesh_det_j",
    "compute_projective_decomposition",
    "compute_signed_edge_distance",
    "configure_image_format",
    "configure_view_layer_passes",
    "fit_dlt_homography_from_grid",
    "main",
    "pack_docseg_ycrcb_hp",
    "parse_args",
    "perspective_matrix_blender",
    "quad_corners_320_from_g0_uv",
    "recompute_scene_labels",
    "render_with_blender",
    "resize_bilinear_rgb_float",
    "resolve_file_output_input",
    "resolve_node_socket",
    "resolve_render_layer_socket",
    "sample_homography_grid",
    "sensor_to_portrait_rgb",
    "sensor_to_portrait_rgb_u8",
    "sensor_to_unshaded_u8",
    "solve_4corner_homography",
    "synthesize_deformed_grid",
    "synthesize_folded_grid",
]


@dataclass(frozen=True)
class BlenderRenderConfig:
    scene_dir: Path
    corpus_dir: Path
    assets_dir: Path
    start: int
    count: int
    seed: int
    samples: int
    physics_level: str = "fast"
    compact_shards: bool = False
    require_gpu: bool = True
    storage_format: str = "loose"
    chunk_id: int = -1
    compress_level: int = 1
    worker_loop: bool = False


@dataclass(frozen=True)
class _RenderRangeConfig:
    scene_dir: Path
    start: int
    count: int
    seed: int
    samples: int
    physics_level: str
    compact_shards: bool
    storage_format: str
    chunk_id: int
    compress_level: int
    docs_count: int


def _render_frame_with_denoiser_fallback(dirs: RenderTmpDirs) -> None:
    bpy, _, _, _ = require_blender()
    scene = bpy.context.scene
    scene.frame_set(1)
    clear_compositor_outputs(dirs.beauty)
    clear_compositor_outputs(dirs.idx)
    clear_compositor_outputs(dirs.diffcol)
    scene.render.filepath = str(dirs.beauty / "beauty")

    while True:
        try:
            bpy.ops.render.render(write_still=True)
        except RuntimeError as exc:
            msg = str(exc)
            if "denois" not in msg.lower() and "optix" not in msg.lower():
                raise
            if getattr(scene.cycles, "denoiser", "") == "OPTIX":
                print(
                    "[Cycles] WARN: OptiX denoiser unavailable; switching to OPENIMAGEDENOISE",
                    flush=True,
                )
                assign_enum_candidate(scene.cycles, "denoiser", ("OPENIMAGEDENOISE",))
            elif getattr(scene.cycles, "denoising_use_gpu", False):
                print(
                    "[Cycles] WARN: GPU denoiser failed; switching denoising_use_gpu=False",
                    flush=True,
                )
                scene.cycles.denoising_use_gpu = False
            elif scene.cycles.use_denoising:
                print(
                    "[Cycles] WARN: OpenImageDenoise failed; disabling Cycles denoiser", flush=True
                )
                scene.cycles.use_denoising = False
            else:
                raise
            clear_compositor_outputs(dirs.beauty)
            clear_compositor_outputs(dirs.idx)
            clear_compositor_outputs(dirs.diffcol)
        else:
            return


def _pack_rendered_shard(
    dirs: RenderTmpDirs,
    pose: dict[str, Any],
    meta: ShardMetadata,
    compact_shards: bool,
) -> dict[str, Any]:
    sensor_rgb_u8 = read_pass_rgb_u8(
        find_compositor_output(dirs.beauty, "Beauty"), SENSOR_W, SENSOR_H
    )
    idx_norm = read_pass_index_norm(find_compositor_output(dirs.idx, "IndexOB"), SENSOR_W, SENSOR_H)
    paper_full = (idx_norm > 0.12) & (idx_norm <= 0.38)
    finger_full = idx_norm > 0.38
    diffcol_rgb_u8 = read_pass_rgb_u8(
        find_compositor_output(dirs.diffcol, "DiffCol"), SENSOR_W, SENSOR_H
    )

    unshaded_rgb_u8 = sensor_to_unshaded_u8(diffcol_rgb_u8, out_h=256, out_w=192)
    p_doc = (
        paper_full.reshape(DOCSEG_OUT_H, 6, DOCSEG_OUT_W, 6).mean(axis=(1, 3)).astype(np.float32)
    )
    p_finger = (
        finger_full.reshape(DOCSEG_OUT_H, 6, DOCSEG_OUT_W, 6).mean(axis=(1, 3)).astype(np.float32)
    )
    d_edge = compute_signed_edge_distance(p_doc)
    docseg_input = pack_docseg_ycrcb_hp(sensor_rgb_u8)

    w_3d_out = pose["w_3d"]
    g0_uv = pose["g0_uv"]
    h_mat = pose["h_mat"]
    h_inv = pose["h_inv"]
    delta_uv = pose["delta_uv"]
    c_crease_out = pose["c_crease"]
    quad_corners_320 = pose["quad_corners_320"]

    save_kwargs: dict[str, Any] = {
        "unshaded_rgb_u8": unshaded_rgb_u8,
        "docseg_input": docseg_input,
        "p_doc": p_doc,
        "d_edge": d_edge,
        "p_finger": p_finger,
        "quad_corners_320": quad_corners_320,
        "w_3d": w_3d_out.astype(np.float32),
        "g0_uv": g0_uv.astype(np.float32),
        "h_mat": h_mat.astype(np.float32),
        "h_inv": h_inv.astype(np.float32),
        "delta_uv": delta_uv.astype(np.float32),
        "c_crease": c_crease_out.astype(np.float32),
        "det_j_min": np.float32(meta.det_j_min),
        "is_white_negative": np.bool_(meta.is_white_negative),
        "split": np.str_(meta.split),
        "scene_idx": np.int32(meta.scene_idx),
        "doc_idx": np.int32(meta.doc_idx),
        "deform_mode": np.str_(meta.deform_mode),
        "framing_mode": np.str_(pose["framing_mode"]),
        "hdri_id": np.str_(meta.hdri_id),
        "surface_id": np.str_(meta.surface_id),
        "license_spdx": np.str_("CC0-1.0"),
    }
    finite_checks: list[np.ndarray] = [
        p_doc,
        d_edge,
        p_finger,
        quad_corners_320,
        w_3d_out,
        g0_uv,
        h_mat,
        h_inv,
        delta_uv,
        c_crease_out,
    ]
    if compact_shards:
        save_kwargs["rgb_736x512_u8"] = sensor_to_portrait_rgb_u8(sensor_rgb_u8)
    else:
        rgb_736x512 = sensor_to_portrait_rgb(sensor_rgb_u8)
        save_kwargs["rgb_736x512"] = rgb_736x512
        finite_checks.insert(0, rgb_736x512)

    for arr in finite_checks:
        if not np.all(np.isfinite(arr)):
            raise RuntimeError(f"Non-finite value in scene {meta.scene_idx}")
    return save_kwargs


def _open_chunk_writer_if_needed(rcfg: _RenderRangeConfig) -> tuple[ChunkTarWriter | None, bool]:
    if rcfg.storage_format != "chunks":
        return None, False
    effective_chunk_id = rcfg.chunk_id if rcfg.chunk_id >= 0 else 0
    ok, _ = verify_chunk_complete(
        rcfg.scene_dir / "chunks",
        effective_chunk_id,
        expected_start=rcfg.start,
        expected_count=rcfg.count,
        expected_seed=rcfg.seed,
        verify_sha256=True,
    )
    if ok:
        print(
            f"[render] Resumed O(1): chunk_{effective_chunk_id:06d} "
            f"(start={rcfg.start}, count={rcfg.count}) already verified; skipping.",
            flush=True,
        )
        return None, True
    writer = ChunkTarWriter(
        rcfg.scene_dir / "chunks",
        effective_chunk_id,
        ChunkTarSpec(
            start=rcfg.start,
            count=rcfg.count,
            seed=rcfg.seed,
            physics_level=rcfg.physics_level,
            samples=rcfg.samples,
            compact_shards=rcfg.compact_shards,
            docs_count=rcfg.docs_count,
        ),
    )
    return writer, False


def _render_range(
    state: PersistentSceneState,
    dirs: RenderTmpDirs,
    rcfg: _RenderRangeConfig,
) -> int:
    bpy, _, _, _ = require_blender()
    scene = bpy.context.scene
    chunk_writer, already_done = _open_chunk_writer_if_needed(rcfg)
    if already_done:
        return 0

    t_loop0 = time.perf_counter()
    rendered_in_call = 0
    io_pool = ThreadPoolExecutor(max_workers=1)
    pending_io: list[Future[None]] = []

    def _drain_io(max_inflight: int = 0) -> None:
        while len(pending_io) > max_inflight:
            pending_io.pop(0).result()

    def _write_shard_task(payload: dict[str, Any], meta: ShardMetadata, out_path: Path) -> None:
        npz_bytes = encode_npz_bytes(payload, compresslevel=rcfg.compress_level)
        if chunk_writer is not None:
            chunk_writer.add_shard(npz_bytes, meta)
        else:
            atomic_write_bytes(out_path, npz_bytes)

    try:
        for scene_idx in range(rcfg.start, rcfg.start + rcfg.count):
            out_npz = rcfg.scene_dir / f"shard_{scene_idx:06d}.npz"
            if chunk_writer is None and out_npz.is_file():
                continue

            t_scene0 = time.perf_counter()
            rng = make_scene_rng(derive_seed(rcfg.seed, scene_idx, "scene"))
            scene.cycles.seed = int(derive_seed(rcfg.seed, scene_idx, "cycles") & 0x7FFFFFFF)
            geom, base_meta = apply_scene_lighting_and_geometry(
                state, scene_idx, rng, rcfg.physics_level
            )
            pose = apply_camera_and_optics(state, geom, rng, scene_idx, rcfg.physics_level)
            meta = ShardMetadata(
                scene_idx=base_meta.scene_idx,
                split=base_meta.split,
                is_white_negative=base_meta.is_white_negative,
                det_j_min=float(pose["det_j_min"]),
                doc_idx=base_meta.doc_idx,
                deform_mode=base_meta.deform_mode,
                hdri_id=base_meta.hdri_id,
                surface_id=base_meta.surface_id,
            )

            t_ren0 = time.perf_counter()
            _render_frame_with_denoiser_fallback(dirs)
            t_ren1 = time.perf_counter()

            save_kwargs = _pack_rendered_shard(dirs, pose, meta, rcfg.compact_shards)
            t_post1 = time.perf_counter()
            _drain_io(max_inflight=1)
            pending_io.append(io_pool.submit(_write_shard_task, save_kwargs, meta, out_npz))

            t_io1 = time.perf_counter()
            rendered_in_call += 1
            if rendered_in_call in (1, rcfg.count) or (rendered_in_call % 32 == 0):
                print(
                    f"Rendered shard_{scene_idx:06d}.npz split={meta.split} mode={meta.deform_mode} "
                    f"white_neg={meta.is_white_negative} det_j_min={meta.det_j_min:.3f} "
                    f"(total_ms={(t_io1 - t_scene0) * 1000:.0f}, render_ms={(t_ren1 - t_ren0) * 1000:.0f}, "
                    f"post_ms={(t_post1 - t_ren1) * 1000:.0f}, io_ms={(t_io1 - t_post1) * 1000:.0f})",
                    flush=True,
                )

        _drain_io(max_inflight=0)
        io_pool.shutdown(wait=True)
        if chunk_writer is not None:
            manifest = chunk_writer.commit()
            elapsed = max(1e-6, time.perf_counter() - t_loop0)
            print(
                f"[render] Committed {manifest['tar_relpath']} ({manifest['rendered_count']} shards, "
                f"{manifest['tar_bytes']} B, {rendered_in_call / elapsed:.2f} scenes/s)",
                flush=True,
            )
    except Exception:
        # Wait for any in-flight writer thread BEFORE aborting/closing chunk_writer to avoid I/O races.
        io_pool.shutdown(wait=True, cancel_futures=True)
        if chunk_writer is not None:
            chunk_writer.abort()
        raise
    else:
        return rendered_in_call
    finally:
        io_pool.shutdown(wait=True)


def _run_persistent_worker_loop(
    state: PersistentSceneState,
    dirs: RenderTmpDirs,
    cfg: BlenderRenderConfig,
    active_backend: str,
    blender_ver: str,
) -> None:
    print(
        "WORKER_READY:" + json.dumps({"backend": active_backend, "blender": blender_ver}),
        flush=True,
    )
    for raw_line in sys.stdin:
        line = raw_line.strip()
        if not line:
            continue
        req = json.loads(line)
        cmd = req.get("cmd")
        if cmd == "shutdown":
            break
        if cmd != "render_chunk":
            raise RuntimeError(f"Unknown persistent worker command: {req!r}")
        c_id = int(req["chunk_id"])
        c_start = int(req["start"])
        c_cnt = int(req["count"])
        c_t0 = time.perf_counter()
        rendered_n = _render_range(
            state,
            dirs,
            _RenderRangeConfig(
                scene_dir=cfg.scene_dir,
                start=c_start,
                count=c_cnt,
                seed=cfg.seed,
                samples=cfg.samples,
                physics_level=cfg.physics_level,
                compact_shards=cfg.compact_shards,
                storage_format=cfg.storage_format,
                chunk_id=c_id,
                compress_level=cfg.compress_level,
                docs_count=state.pools.docs_count,
            ),
        )
        print(
            "CHUNK_DONE:"
            + json.dumps(
                {
                    "chunk_id": c_id,
                    "start": c_start,
                    "count": c_cnt,
                    "rendered": rendered_n,
                    "elapsed_sec": round(time.perf_counter() - c_t0, 3),
                }
            ),
            flush=True,
        )


def render_with_blender(cfg: BlenderRenderConfig) -> None:
    bpy, _, _, _ = require_blender()
    cfg.scene_dir.mkdir(parents=True, exist_ok=True)
    if (not cfg.worker_loop) and (cfg.storage_format != "chunks" or cfg.chunk_id < 0):
        cleanup_stale_tmps(cfg.scene_dir)

    if (not cfg.worker_loop) and cfg.storage_format == "chunks":
        effective_chunk_id = cfg.chunk_id if cfg.chunk_id >= 0 else 0
        ok, _ = verify_chunk_complete(
            cfg.scene_dir / "chunks",
            effective_chunk_id,
            expected_start=cfg.start,
            expected_count=cfg.count,
            expected_seed=cfg.seed,
            verify_sha256=True,
        )
        if ok:
            print(
                f"[render] Resumed O(1): chunk_{effective_chunk_id:06d} "
                f"(start={cfg.start}, count={cfg.count}) already verified; skipping.",
                flush=True,
            )
            return

    pools = load_asset_pools(cfg.corpus_dir, cfg.assets_dir)
    active_backend, active_vl = configure_cycles_scene(cfg.samples, cfg.require_gpu)

    tmp_root = select_render_tmp_root()
    dirs = RenderTmpDirs(
        root=tmp_root,
        beauty=tmp_root / "beauty",
        idx=tmp_root / "idx",
        diffcol=tmp_root / "diffcol",
    )
    dirs.beauty.mkdir(parents=True, exist_ok=True)
    dirs.idx.mkdir(parents=True, exist_ok=True)
    dirs.diffcol.mkdir(parents=True, exist_ok=True)

    blender_ver = str(getattr(bpy.app, "version_string", "unknown"))
    if bpy.app.version >= (5, 0, 0):
        setup_compositor_v5(active_vl, dirs, blender_ver)
    else:
        setup_compositor_v4(active_vl, dirs, blender_ver)

    try:
        state = init_persistent_scene(cfg.corpus_dir, cfg.assets_dir, cfg.seed, pools)
        if cfg.worker_loop:
            _run_persistent_worker_loop(state, dirs, cfg, active_backend, blender_ver)
        else:
            _render_range(
                state,
                dirs,
                _RenderRangeConfig(
                    scene_dir=cfg.scene_dir,
                    start=cfg.start,
                    count=cfg.count,
                    seed=cfg.seed,
                    samples=cfg.samples,
                    physics_level=cfg.physics_level,
                    compact_shards=cfg.compact_shards,
                    storage_format=cfg.storage_format,
                    chunk_id=cfg.chunk_id,
                    compress_level=cfg.compress_level,
                    docs_count=pools.docs_count,
                ),
            )
    finally:
        shutil.rmtree(dirs.root, ignore_errors=True)


def parse_args() -> argparse.Namespace:
    argv = sys.argv[sys.argv.index("--") + 1 :] if "--" in sys.argv else sys.argv[1:]
    parser = argparse.ArgumentParser(
        description="Clean-room Blender Cycles Metal/OPTIX 3D renderer"
    )
    parser.add_argument(
        "--validate-geometry", action="store_true", help="Verify pure math 65x45 C0 lattice"
    )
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
    parser.add_argument("--storage-format", choices=("loose", "chunks"), default="loose")
    parser.add_argument("--chunk-id", type=int, default=-1)
    parser.add_argument("--compress-level", type=int, default=1)
    parser.add_argument(
        "--require-gpu", action="store_true", help="Fail if Cycles GPU device is unavailable"
    )
    parser.add_argument(
        "--allow-cpu", action="store_true", help="Permit CPU Cycles rendering on Linux"
    )
    parser.add_argument(
        "--worker-loop",
        action="store_true",
        help="Persistent worker mode: initialize Cycles/assets once and process chunk jobs via stdin/stdout JSON lines",
    )
    return parser.parse_args(argv)


def _require(condition: bool, message: str) -> None:
    if not condition:
        raise RuntimeError(message)


def _validate_geometry() -> int:
    sample = synthesize_folded_grid(35.0, fold_row=22)
    _require(len(sample["vertices_3d"]) == GRID_ROWS * GRID_COLS, "vertices_3d length mismatch")
    _require(len(sample["uv_cam"]) == GRID_ROWS * GRID_COLS, "uv_cam length mismatch")
    _require(sum(sample["crease_mask"][22]) == GRID_COLS, "crease_mask hinge row mismatch")
    _require(sample["det_j_min"] >= MIN_DET_J, f"folded grid det_j_min={sample['det_j_min']}")
    for mode in DEFORM_MODES:
        for k in range(4):
            res = synthesize_deformed_grid(
                mode,
                make_scene_rng(derive_seed(42, k, mode)),
                physics_level="full",
            )
            dmin = compute_min_mesh_det_j(res["g0_uv"])
            _require(dmin >= MIN_DET_J, f"{mode}[{k}] det_j_min={dmin}")
            _require(check_boundary_injectivity(res["g0_uv"]), f"{mode}[{k}] non-simple boundary")
            decomp = compute_projective_decomposition(res["g0_uv"])
            recon = decomp["h_uv"] + decomp["delta_uv"]
            _require(float(np.max(np.abs(recon - res["g0_uv"]))) < 1e-5, f"{mode}[{k}] recon error")
            ident = decomp["h_mat"].astype(np.float64) @ decomp["h_inv"].astype(np.float64)
            ident /= ident[2, 2]
            _require(float(np.max(np.abs(ident - np.eye(3)))) < 1e-4, f"{mode}[{k}] H*H_inv error")

    pools = build_deterministic_scene_pools(400)
    framing_seen: set[str] = set()
    for sidx in range(60):
        lbl = recompute_scene_labels(sidx, seed=20261213, physics_level="full", pools=pools)
        g0 = lbl["g0_uv"]
        _require(float(lbl["det_j_min"]) >= MIN_DET_J, f"scene {sidx} det_j_min={lbl['det_j_min']}")
        _require(check_boundary_injectivity(g0), f"scene {sidx} boundary self-intersection")
        _require(float(np.max(np.abs(g0))) <= 1.0001, f"scene {sidx} g0 out of bounds")
        h_uv = sample_homography_grid(lbl["h_mat"])
        _require(
            float(np.max(np.abs((h_uv + lbl["delta_uv"]) - g0))) < 1e-5,
            f"scene {sidx} H+delta mismatch",
        )
        framing_seen.add(str(lbl["framing_mode"]))
    _require({"centered", "off_center"} <= framing_seen, f"Missing framing modes: {framing_seen}")

    ys = np.linspace(-0.7, 0.7, GRID_ROWS, dtype=np.float32)[:, None]
    xs = np.linspace(-0.7, 0.7, GRID_COLS, dtype=np.float32)[None, :]
    bad_uv = np.stack(
        [np.broadcast_to(xs, (GRID_ROWS, GRID_COLS)), np.broadcast_to(ys, (GRID_ROWS, GRID_COLS))],
        axis=0,
    ).copy()
    bad_uv[0, -1, :] = -bad_uv[0, -1, :]
    _require(
        not check_boundary_injectivity(bad_uv),
        "Expected crossed figure-8 boundary to fail injectivity",
    )

    print(
        f"Validated 65x45 projective H+delta C0 lattice "
        f"(2,925 vertices, +/-35 deg tilts, framings={sorted(framing_seen)}, det J_G/det J_H >= 0.15)"
    )
    return 0


def main() -> int:
    args = parse_args()
    if args.validate_geometry:
        return _validate_geometry()

    require_gpu = args.require_gpu or (sys.platform.startswith("linux") and not args.allow_cpu)
    render_with_blender(
        BlenderRenderConfig(
            scene_dir=args.scene_out,
            corpus_dir=args.corpus_dir,
            assets_dir=args.assets_dir,
            start=args.start,
            count=args.count,
            seed=args.seed,
            samples=args.samples,
            physics_level=args.physics_level,
            compact_shards=args.compact_shards,
            require_gpu=require_gpu,
            storage_format=args.storage_format,
            chunk_id=args.chunk_id,
            compress_level=args.compress_level,
            worker_loop=args.worker_loop,
        )
    )
    return 0


def _run_cli() -> None:
    completed = False
    try:
        rc = main()
        completed = True
    except SystemExit as exc:
        completed = True
        code = exc.code if isinstance(exc.code, int) else (1 if exc.code else 0)
        if code != 0:
            os._exit(code)
        raise
    finally:
        if not completed:
            traceback.print_exc()
            os._exit(1)
    raise SystemExit(rc)


if __name__ == "__main__":
    _run_cli()
