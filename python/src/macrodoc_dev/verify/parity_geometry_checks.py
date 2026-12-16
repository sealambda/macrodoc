# SPDX-License-Identifier: MPL-2.0
"""Sensor, geometry, Blender compositor, shard, and Rust parity contract checks."""

from __future__ import annotations

import hashlib
import json
import shutil
import struct
import subprocess
import tempfile
from pathlib import Path
from typing import Any

import numpy as np

from macrodoc_dev.cleanroom.blender.blender_origami_cloth_render import (
    MIN_DET_J,
    RL_DIFF_COL_SOCKETS,
    RL_IMAGE_SOCKETS,
    RL_INDEX_OB_SOCKETS,
    _read_targa_raw_u8,
    bind_render_layers_node,
    check_boundary_injectivity,
    compute_min_mesh_det_j,
    compute_signed_edge_distance,
    configure_image_format,
    configure_view_layer_passes,
    pack_docseg_ycrcb_hp,
    resolve_file_output_input,
    resolve_render_layer_socket,
    sensor_to_portrait_rgb,
    sensor_to_portrait_rgb_u8,
)
from macrodoc_dev.cleanroom.train.train_docseg_320 import DOCSEG_CONTRACT
from macrodoc_dev.cleanroom.train.train_uvdoc_crease_65x45 import (
    UVDOC_CONTRACT,
    find_validate_mesh_bin,
    invoke_rust_validate_mesh,
)


def require(cond: bool, msg: str = "parity assertion failed") -> None:
    """Raise AssertionError when a parity invariant fails (avoids bare assert / S101)."""
    if not cond:
        raise AssertionError(msg)


def verify_rust_contracts() -> None:
    """Verify ML tensor shapes, det_J gate, and 0-LSB YCbCr+HP packing directly against the
    compiled Rust `macrodoc-validate-mesh --emit-parity-contract` binary (no `.rs` regex scraping)."""
    cmd_prefix = find_validate_mesh_bin()
    if cmd_prefix is None:
        cargo = shutil.which("cargo")
        if cargo is None:
            raise SystemExit("FAIL: macrodoc-validate-mesh binary and cargo both absent")
        cmd_prefix = [
            cargo,
            "run",
            "--quiet",
            "--locked",
            "--offline",
            "-p",
            "macrodoc-tools",
            "--bin",
            "macrodoc-validate-mesh",
            "--",
        ]
    proc = subprocess.run(
        [*cmd_prefix, "--emit-parity-contract"],
        capture_output=True,
        text=True,
        check=False,
    )
    if proc.returncode != 0:
        raise SystemExit(
            f"FAIL: macrodoc-validate-mesh --emit-parity-contract exited {proc.returncode}:\n{proc.stderr}"
        )
    contract = json.loads(proc.stdout)

    require(contract["docseg_input_shape"] == [1, 240, 320, 4], "docseg_input_shape mismatch")
    require(contract["docseg_out_hw"] == [120, 160], "docseg_out_hw mismatch")
    require(contract["uvdoc_input_shape"] == [1, 3, 736, 512], "uvdoc_input_shape mismatch")
    require(contract["uvdoc_grid_hw"] == [65, 45], "uvdoc_grid_hw mismatch")
    require(abs(float(contract["min_det_j"]) - float(MIN_DET_J)) < 1e-6, "min_det_j mismatch")

    require(
        DOCSEG_CONTRACT["input_shape"] == contract["docseg_input_shape"],
        "DOCSEG_CONTRACT input_shape mismatch",
    )
    require(DOCSEG_CONTRACT["input_dtype"] == "uint8", "DOCSEG_CONTRACT input_dtype mismatch")
    require(
        DOCSEG_CONTRACT["outputs"]["p_doc"] == [1, 1, *contract["docseg_out_hw"]],
        "DOCSEG_CONTRACT p_doc shape mismatch",
    )
    require(
        UVDOC_CONTRACT["input_shape"] == contract["uvdoc_input_shape"],
        "UVDOC_CONTRACT input_shape mismatch",
    )
    require(
        UVDOC_CONTRACT["outputs"]["g0_uv"] == [1, 2, *contract["uvdoc_grid_hw"]],
        "UVDOC_CONTRACT g0_uv shape mismatch",
    )

    # Bit-exact 0-LSB check across all 240x320x4 = 307,200 bytes against compiled Rust build_docseg_ycrcb_hp
    h, w = contract["ycrcb_probe_hw"]
    yy, xx = np.mgrid[0:h, 0:w]
    rgb = np.empty((h, w, 3), dtype=np.uint8)
    rgb[..., 0] = ((xx * 73 + yy * 137 + 19) & 0xFF).astype(np.uint8)
    rgb[..., 1] = ((xx * 41 + yy * 97 + 101) & 0xFF).astype(np.uint8)
    rgb[..., 2] = ((xx * 19 + yy * 53 + 211) & 0xFF).astype(np.uint8)
    packed = pack_docseg_ycrcb_hp(rgb)
    require(packed.shape == (h, w, 4), f"unexpected packed shape {packed.shape}")
    require(packed.dtype == np.uint8, f"unexpected packed dtype {packed.dtype}")
    py_sha = hashlib.sha256(packed.tobytes()).hexdigest()
    if py_sha != contract["ycrcb_probe_sha256"]:
        raise SystemExit(
            f"FAIL: Python pack_docseg_ycrcb_hp SHA-256 {py_sha} != compiled Rust {contract['ycrcb_probe_sha256']}"
        )
    for sample in contract["ycrcb_probe_samples"]:
        sx, sy = int(sample["x"]), int(sample["y"])
        require(rgb[sy, sx].tolist() == sample["rgb"], f"probe rgb mismatch at ({sx}, {sy})")
        require(
            packed[sy, sx].tolist() == sample["ycrcb_hp"],
            f"probe ycrcb_hp mismatch at ({sx}, {sy})",
        )
    print(
        f"[parity] Compiled Rust parity contract VERIFIED (307,200 B YCbCr+HP SHA-256={py_sha[:16]}...)"
    )


def verify_lsb_and_rotation_parity() -> None:
    """Tests exact (<= 1 LSB) 240p-grid YCbCr+LocalHighPass packing and 90-deg sensor->portrait rotation."""
    rng = np.random.default_rng(20261213)
    src_h, src_w = 720, 960
    sensor = rng.integers(0, 256, size=(src_h, src_w, 3), dtype=np.uint8)
    # Paint bright red square in top-left of portrait space:
    # Under 90-deg CW rotation (np.rot90(sensor, k=-1)), portrait[y_p, x_p] = sensor[H_s - 1 - x_p, y_p],
    # so portrait top-left (y_p < 120, x_p < 120) corresponds to sensor[H_s - 120:, :120].
    sensor[-120:, :120, 0] = 250
    sensor[-120:, :120, 1] = 20
    sensor[-120:, :120, 2] = 20

    packed = pack_docseg_ycrcb_hp(sensor)
    require(packed.shape == (240, 320, 4), f"unexpected packed shape {packed.shape}")
    require(packed.dtype == np.uint8, f"unexpected packed dtype {packed.dtype}")

    # Scalar reference matching downsample_roi_rgb8 (320x240) + build_docseg_ycrcb_hp
    max_lsb_diff = 0
    for dy in [*range(0, 240, 7), 239]:
        sy = min((dy * src_h) // 240, src_h - 1)
        dy_next = min(dy + 1, 239)
        sy_next = min((dy_next * src_h) // 240, src_h - 1)
        for dx in range(0, 320, 9):
            sx = min((dx * src_w) // 320, src_w - 1)
            r, g, b = [int(v) for v in sensor[sy, sx]]
            rn, gn, bn = [int(v) for v in sensor[sy_next, sx]]
            y = max(0, min(255, (77 * r + 150 * g + 29 * b) >> 8))
            cb = max(0, min(255, ((-43 * r - 85 * g + 128 * b) >> 8) + 128))
            cr = max(0, min(255, ((128 * r - 107 * g - 21 * b) >> 8) + 128))
            yn = max(0, min(255, (77 * rn + 150 * gn + 29 * bn) >> 8))
            hp = max(0, min(255, abs(y - yn) * 4))
            ref = np.array([y, cb, cr, hp], dtype=np.int32)
            diff = int(np.max(np.abs(packed[dy, dx].astype(np.int32) - ref)))
            max_lsb_diff = max(max_lsb_diff, diff)

    if max_lsb_diff > 0:
        raise SystemExit(
            f"FAIL: YCbCr+LocalHighPass parity exceeded 0 LSB: max_diff={max_lsb_diff}"
        )

    # Verify 90-deg CW sensor->portrait rotation puts red marker at portrait top-left (y_p < 92, x_p < 120)
    port = sensor_to_portrait_rgb(sensor)
    require(port.shape == (3, 736, 512), f"unexpected portrait shape {port.shape}")
    require(port.dtype == np.float32, f"unexpected portrait dtype {port.dtype}")
    tl_red = float(port[0, :70, :70].mean())
    br_red = float(port[0, -70:, -70:].mean())
    if tl_red <= 0.85 or br_red >= 0.75:
        raise SystemExit(
            f"FAIL: 90-deg sensor->portrait rotation mismatch (tl_red={tl_red:.3f}, br_red={br_red:.3f})"
        )
    print(
        f"[parity] YCbCr+LocalHighPass max_lsb_diff={max_lsb_diff} (<= 1 LSB), 90-deg CW portrait rotation VERIFIED"
    )


def _validate_shard_uv_grid(p: Path, g0: np.ndarray, dmin_stored: float) -> None:
    if float(g0.min()) < -1.001 or float(g0.max()) > 1.001:
        raise SystemExit(f"FAIL: {p} g0_uv out of [-1, 1]: [{g0.min()}, {g0.max()}]")
    if not (float(g0[0, :, 0].mean()) < float(g0[0, :, -1].mean())):
        raise SystemExit(f"FAIL: {p} g0_uv X/u axis sign inverted")
    if not (float(g0[1, 0, :].mean()) < float(g0[1, -1, :].mean())):
        raise SystemExit(f"FAIL: {p} g0_uv Y/v axis sign inverted")
    dmin_calc = compute_min_mesh_det_j(g0)
    if dmin_stored < MIN_DET_J or dmin_calc < MIN_DET_J or not check_boundary_injectivity(g0):
        raise SystemExit(
            f"FAIL: {p} det_j_min={dmin_stored:.4f} calc={dmin_calc:.4f} < {MIN_DET_J}"
        )


def _validate_single_shard(
    p: Path,
    expected_specs: dict[str, tuple[tuple[int, ...], Any]],
) -> tuple[np.ndarray, np.ndarray, bool, str, int, str, str]:
    with np.load(p) as d:
        for key, (shape, dtype) in expected_specs.items():
            if key not in d:
                raise SystemExit(f"FAIL: {p} missing key '{key}'")
            arr = d[key]
            if arr.shape != shape or arr.dtype != dtype:
                raise SystemExit(
                    f"FAIL: {p}['{key}'] expected {shape} {dtype}, got {arr.shape} {arr.dtype}"
                )
            if not np.all(np.isfinite(arr)):
                raise SystemExit(f"FAIL: {p}['{key}'] contains NaN or Inf")

        if float(d["unshaded_rgb_u8"].mean()) < 5.0:
            raise SystemExit(f"FAIL: {p} unshaded_rgb_u8 DiffCol pass is unexpectedly dark")

        if "rgb_736x512" in d:
            rgb = d["rgb_736x512"]
            require(rgb.shape == (3, 736, 512), f"{p}: unexpected rgb_736x512 shape {rgb.shape}")
            require(rgb.dtype == np.float32, f"{p}: unexpected rgb_736x512 dtype {rgb.dtype}")
        elif "rgb_736x512_u8" in d:
            rgb = d["rgb_736x512_u8"].astype(np.float32) / 255.0
            require(rgb.shape == (3, 736, 512), f"{p}: unexpected rgb_736x512_u8 shape {rgb.shape}")
        else:
            raise SystemExit(f"FAIL: {p} missing rgb_736x512 / rgb_736x512_u8")
        if float(rgb.min()) < -1e-5 or float(rgb.max()) > 1.0 + 1e-5:
            raise SystemExit(f"FAIL: {p} rgb_736x512 out of [0, 1]")

        _validate_shard_uv_grid(p, d["g0_uv"], float(d["det_j_min"]))
        return (
            d["docseg_input"].copy(),
            rgb.copy(),
            bool(d["is_white_negative"]),
            str(d["split"]),
            int(d["doc_idx"]),
            str(d["hdri_id"]),
            str(d["surface_id"]),
        )


def verify_shards(shard_paths: list[Path]) -> tuple[list[np.ndarray], list[np.ndarray]]:
    white_count = 0
    docseg_calib: list[np.ndarray] = []
    uvdoc_calib: list[np.ndarray] = []
    train_docs: set[int] = set()
    val_docs: set[int] = set()
    train_hdris: set[str] = set()
    val_hdris: set[str] = set()
    train_surfs: set[str] = set()
    val_surfs: set[str] = set()

    expected_specs: dict[str, tuple[tuple[int, ...], Any]] = {
        "unshaded_rgb_u8": ((3, 256, 192), np.uint8),
        "docseg_input": ((240, 320, 4), np.uint8),
        "p_doc": ((120, 160), np.float32),
        "d_edge": ((120, 160), np.float32),
        "p_finger": ((120, 160), np.float32),
        "quad_corners_320": ((4, 2), np.float32),
        "w_3d": ((3, 65, 45), np.float32),
        "g0_uv": ((2, 65, 45), np.float32),
        "c_crease": ((2, 65, 45), np.float32),
    }

    for p in shard_paths:
        ds_in, rgb, is_white, split, doc_idx, hdri_id, surf_id = _validate_single_shard(
            p, expected_specs
        )
        if is_white:
            white_count += 1
        if split == "val":
            val_docs.add(doc_idx)
            val_hdris.add(hdri_id)
            val_surfs.add(surf_id)
        else:
            train_docs.add(doc_idx)
            train_hdris.add(hdri_id)
            train_surfs.add(surf_id)
        docseg_calib.append(ds_in)
        uvdoc_calib.append(rgb)

    white_ratio = white_count / len(shard_paths)
    if white_ratio < 0.38:
        raise SystemExit(f"FAIL: white-on-white negative fraction {white_ratio:.3f} < 0.38")

    if val_docs:
        overlap_docs = train_docs & val_docs
        overlap_hdris = train_hdris & val_hdris
        overlap_surfs = train_surfs & val_surfs
        if overlap_docs or overlap_hdris or overlap_surfs:
            raise SystemExit(
                f"FAIL: train/val leakage detected (docs={overlap_docs}, hdris={overlap_hdris}, surfs={overlap_surfs})"
            )

    print(
        f"[parity] Verified {len(shard_paths)} shards: 0 NaNs, det_j >= {MIN_DET_J}, "
        f"white_neg={white_count}/{len(shard_paths)} ({white_ratio:.1%}), disjoint train/val splits"
    )
    return docseg_calib, uvdoc_calib


class _DummySock:
    def __init__(self, name: str, enabled: bool = True, bl_idname: str = "NodeSocketFloat") -> None:
        self.name = name
        self.enabled = enabled
        self.bl_idname = bl_idname
        self.type = "CUSTOM" if bl_idname == "NodeSocketVirtual" else "VALUE"


class _DummyViewLayer:
    def __init__(self, name: str) -> None:
        self.name = name
        self.use_pass_object_index = False
        self.use_pass_diffuse_color = False
        self.updated = 0

    def update(self) -> None:
        self.updated += 1


class _DummyScene:
    def __init__(self, view_layers: list[_DummyViewLayer]) -> None:
        self.name = "Scene"
        self.view_layers = view_layers


class _DummyRL:
    def __init__(self, outputs: list[_DummySock]) -> None:
        self.scene: object = None
        self.layer = ""
        self.outputs = outputs


class _DummyFO:
    def __init__(self, inputs: list[_DummySock]) -> None:
        self.inputs = inputs


class _DummyEnumItem:
    def __init__(self, identifier: str) -> None:
        self.identifier = identifier


class _DummyEnumProp:
    def __init__(self, items: tuple[str, ...]) -> None:
        self.enum_items = [_DummyEnumItem(i) for i in items]


class _DummyRNA:
    def __init__(self, props: dict[str, _DummyEnumProp]) -> None:
        self.properties = props


class _DummyImageFormatV5:
    def __init__(
        self, *, restrict_multilayer_only: bool = False, include_targa_raw: bool = False
    ) -> None:
        self._restrict_multilayer_only = restrict_multilayer_only
        self._include_targa_raw = include_targa_raw
        self._media_type = "MULTI_LAYER_IMAGE"
        self._file_format = "OPEN_EXR_MULTILAYER"
        self._color_mode = "RGBA"
        self._color_depth = "16"
        self._update_rna()

    def _update_rna(self) -> None:
        if self._restrict_multilayer_only or self._media_type == "MULTI_LAYER_IMAGE":
            fmts: tuple[str, ...] = ("OPEN_EXR_MULTILAYER",)
            modes: tuple[str, ...] = ("RGB", "RGBA")
            depths: tuple[str, ...] = ("16", "32")
        else:
            fmts = (
                ("TARGA_RAW", "PNG", "OPEN_EXR") if self._include_targa_raw else ("PNG", "OPEN_EXR")
            )
            modes = ("BW", "RGB", "RGBA")
            depths = ("8", "16")
        self.bl_rna = _DummyRNA(
            {
                "media_type": _DummyEnumProp(("IMAGE", "MULTI_LAYER_IMAGE", "VIDEO")),
                "file_format": _DummyEnumProp(fmts),
                "color_mode": _DummyEnumProp(modes),
                "color_depth": _DummyEnumProp(depths),
            }
        )

    @property
    def media_type(self) -> str:
        return self._media_type

    @media_type.setter
    def media_type(self, val: str) -> None:
        if val not in ("IMAGE", "MULTI_LAYER_IMAGE", "VIDEO"):
            raise TypeError(f'enum "{val}" not found')
        self._media_type = val
        self._update_rna()

    @property
    def file_format(self) -> str:
        return self._file_format

    @file_format.setter
    def file_format(self, val: str) -> None:
        allowed = self.bl_rna.properties["file_format"].enum_items
        ids = tuple(i.identifier for i in allowed)
        if val not in ids:
            raise TypeError(f'bpy_struct: item.attr = val: enum "{val}" not found in {ids}')
        self._file_format = val

    @property
    def color_mode(self) -> str:
        return self._color_mode

    @color_mode.setter
    def color_mode(self, val: str) -> None:
        allowed = tuple(i.identifier for i in self.bl_rna.properties["color_mode"].enum_items)
        if val not in allowed:
            raise TypeError(f'enum "{val}" not found in {allowed}')
        self._color_mode = val

    @property
    def color_depth(self) -> str:
        return self._color_depth

    @color_depth.setter
    def color_depth(self, val: str) -> None:
        allowed = tuple(i.identifier for i in self.bl_rna.properties["color_depth"].enum_items)
        if val not in allowed:
            raise TypeError(f'enum "{val}" not found in {allowed}')
        self._color_depth = val


class _DummyImageFormatV4:
    def __init__(self) -> None:
        self.file_format = "PNG"
        self.color_mode = "RGBA"
        self.color_depth = "8"


def _verify_blender_image_formats() -> None:
    fmt_v5 = _DummyImageFormatV5()
    chosen_v5 = configure_image_format(
        fmt_v5, color_mode="BW", color_depth="8", label="Blender5.2 mock"
    )
    require(chosen_v5 == "PNG", f"expected PNG, got {chosen_v5}")
    require(fmt_v5.media_type == "IMAGE", f"expected IMAGE, got {fmt_v5.media_type}")
    require(fmt_v5.file_format == "PNG", f"expected PNG, got {fmt_v5.file_format}")
    require(fmt_v5.color_mode == "BW", f"expected BW, got {fmt_v5.color_mode}")
    require(fmt_v5.color_depth == "8", f"expected 8, got {fmt_v5.color_depth}")

    fmt_v4 = _DummyImageFormatV4()
    chosen_v4 = configure_image_format(
        fmt_v4, color_mode="RGB", color_depth="8", label="Blender4.5 mock"
    )
    require(chosen_v4 == "PNG", f"expected PNG, got {chosen_v4}")
    require(fmt_v4.file_format == "PNG", f"expected PNG, got {fmt_v4.file_format}")
    require(fmt_v4.color_mode == "RGB", f"expected RGB, got {fmt_v4.color_mode}")

    fmt_exr_only = _DummyImageFormatV5(restrict_multilayer_only=True)
    chosen_exr = configure_image_format(
        fmt_exr_only, color_mode="BW", color_depth="8", label="EXR-only mock"
    )
    require(chosen_exr == "OPEN_EXR_MULTILAYER", f"expected OPEN_EXR_MULTILAYER, got {chosen_exr}")
    require(fmt_exr_only.file_format == "OPEN_EXR_MULTILAYER", "exr file_format mismatch")
    require(fmt_exr_only.color_mode == "RGB", "exr color_mode mismatch")
    require(fmt_exr_only.color_depth == "16", "exr color_depth mismatch")

    fmt_tga = _DummyImageFormatV5(include_targa_raw=True)
    chosen_tga = configure_image_format(
        fmt_tga,
        color_mode="RGB",
        color_depth="8",
        preferred_formats=("TARGA_RAW", "PNG", "OPEN_EXR", "OPEN_EXR_MULTILAYER"),
        label="TARGA_RAW mock",
    )
    require(chosen_tga == "TARGA_RAW", f"expected TARGA_RAW, got {chosen_tga}")
    require(fmt_tga.file_format == "TARGA_RAW", "tga file_format mismatch")


def verify_blender_compositor_socket_guards() -> None:
    vl_main = _DummyViewLayer("ViewLayer")
    vl_extra = _DummyViewLayer("AuxLayer")
    scene = _DummyScene([vl_main, vl_extra])
    chosen_vl = configure_view_layer_passes(scene, vl_main)
    require(chosen_vl is vl_main, "chosen view layer mismatch")
    require(vl_main.use_pass_object_index, "vl_main object index pass not enabled")
    require(vl_main.use_pass_diffuse_color, "vl_main diffuse color pass not enabled")
    require(vl_extra.use_pass_object_index, "vl_extra object index pass not enabled")
    require(vl_extra.use_pass_diffuse_color, "vl_extra diffuse color pass not enabled")
    require(vl_main.updated == 1, "vl_main update count mismatch")
    require(vl_extra.updated == 1, "vl_extra update count mismatch")

    rl_v45 = _DummyRL([_DummySock("Image"), _DummySock("IndexOB"), _DummySock("DiffCol")])
    bind_render_layers_node(rl_v45, scene, vl_main)
    require(rl_v45.scene is scene, "rl_v45 scene mismatch")
    require(rl_v45.layer == "ViewLayer", "rl_v45 layer mismatch")
    require(vl_main.updated == 2, "vl_main second update mismatch")
    require(
        resolve_render_layer_socket(
            rl_v45, RL_IMAGE_SOCKETS, "Image", view_layer=vl_main, blender_version="4.5.17"
        ).name
        == "Image",
        "v4.5 Image socket mismatch",
    )
    require(
        resolve_render_layer_socket(
            rl_v45, RL_INDEX_OB_SOCKETS, "IndexOB", view_layer=vl_main, blender_version="4.5.17"
        ).name
        == "IndexOB",
        "v4.5 IndexOB socket mismatch",
    )
    require(
        resolve_render_layer_socket(
            rl_v45, RL_DIFF_COL_SOCKETS, "DiffCol", view_layer=vl_main, blender_version="4.5.17"
        ).name
        == "DiffCol",
        "v4.5 DiffCol socket mismatch",
    )

    rl_v52 = _DummyRL(
        [_DummySock("Image"), _DummySock("Object Index"), _DummySock("Diffuse Color")]
    )
    bind_render_layers_node(rl_v52, scene, vl_main)
    require(
        resolve_render_layer_socket(
            rl_v52,
            RL_INDEX_OB_SOCKETS,
            "IndexOB",
            view_layer=vl_main,
            blender_version="5.2.5 LTS",
        ).name
        == "Object Index",
        "v5.2 Object Index socket mismatch",
    )
    require(
        resolve_render_layer_socket(
            rl_v52,
            RL_DIFF_COL_SOCKETS,
            "DiffCol",
            view_layer=vl_main,
            blender_version="5.2.5 LTS",
        ).name
        == "Diffuse Color",
        "v5.2 Diffuse Color socket mismatch",
    )

    for bad_rl, label in (
        (_DummyRL([_DummySock("Image")]), "missing"),
        (_DummyRL([_DummySock("Image"), _DummySock("IndexOB", enabled=False)]), "disabled"),
    ):
        raised_msg: str | None = None
        try:
            resolve_render_layer_socket(
                bad_rl,
                RL_INDEX_OB_SOCKETS,
                "IndexOB",
                view_layer=vl_main,
                blender_version="5.2.5 LTS",
            )
        except RuntimeError as exc:
            raised_msg = str(exc)
        if raised_msg is None:
            raise AssertionError(f"Expected RuntimeError for {label} IndexOB socket")
        require("IndexOB" in raised_msg, f"missing IndexOB in {raised_msg}")
        require("5.2.5 LTS" in raised_msg, f"missing 5.2.5 LTS in {raised_msg}")
        require("ViewLayer" in raised_msg, f"missing ViewLayer in {raised_msg}")

    fo = _DummyFO(
        [
            _DummySock("idx", bl_idname="NodeSocketFloat"),
            _DummySock("", bl_idname="NodeSocketVirtual"),
        ]
    )
    require(
        resolve_file_output_input(fo, "idx", "IndexOB File Output").name == "idx",
        "File Output input socket mismatch",
    )
    _verify_blender_image_formats()
    print(
        "[parity] Blender 4.5/5.2 RenderLayers pass wiring & compositor format/socket guards VERIFIED"
    )


def verify_separable_2d_edt() -> float:
    mask = np.zeros((24, 32), dtype=np.float32)
    mask[5:18, 7:24] = 1.0
    mask[10:13, 14:17] = 0.0
    edt = compute_signed_edge_distance(mask)
    bmask = mask >= 0.5
    padded = np.pad(bmask, 1, mode="constant", constant_values=False)
    edge = (
        (padded[1:-1, 1:-1] != padded[:-2, 1:-1])
        | (padded[1:-1, 1:-1] != padded[2:, 1:-1])
        | (padded[1:-1, 1:-1] != padded[1:-1, :-2])
        | (padded[1:-1, 1:-1] != padded[1:-1, 2:])
    )
    edge_pts = np.argwhere(edge)
    ref_edt = np.zeros_like(mask, dtype=np.float32)
    for y in range(24):
        for x in range(32):
            d2 = np.min((edge_pts[:, 0] - y) ** 2 + (edge_pts[:, 1] - x) ** 2)
            dist = float(np.sqrt(d2)) / float(max(24, 32))
            ref_edt[y, x] = dist if bmask[y, x] else -dist
    ref_norm = np.clip(ref_edt, -1.0, 1.0).astype(np.float32)
    max_edt_err = float(np.max(np.abs(edt - ref_norm)))
    if max_edt_err > 1e-5:
        raise SystemExit(f"FAIL: separable 2D EDT parity error {max_edt_err} > 1e-5")
    return max_edt_err


def verify_targa_raw_and_portrait_u8(troot: Path, rng: np.random.Generator) -> None:
    h, w = 13, 19
    for bpp, img_type, top_down in (
        (8, 3, False),
        (8, 3, True),
        (24, 2, False),
        (24, 2, True),
        (32, 2, False),
        (32, 2, True),
    ):
        ch = bpp // 8
        rgb_gt = rng.integers(0, 256, size=(h, w, ch), dtype=np.uint8)
        raw_img = rgb_gt.copy()
        if ch >= 3:
            raw_img[..., :3] = raw_img[..., [2, 1, 0]]
        if not top_down:
            raw_img = raw_img[::-1, :, :]
        desc = (0x20 if top_down else 0x00) | (8 if bpp == 32 else 0)
        hdr = struct.pack("<BBBHHBHHHHBB", 0, 0, img_type, 0, 0, 0, 0, 0, w, h, bpp, desc)
        p = troot / f"test_{bpp}_{int(top_down)}.tga"
        p.write_bytes(hdr + raw_img.tobytes())
        dec = _read_targa_raw_u8(p, w, h)
        if dec is None:
            raise AssertionError(f"Failed to decode TGA bpp={bpp} top_down={top_down}")
        if ch == 1:
            require(dec.shape == (h, w), f"unexpected 8-bit TGA shape {dec.shape}")
            require(np.array_equal(dec, rgb_gt[..., 0]), "8-bit TGA content mismatch")
        else:
            require(dec.shape == (h, w, 3), f"unexpected RGB TGA shape {dec.shape}")
            require(np.array_equal(dec, rgb_gt[..., :3]), "RGB TGA content mismatch")

    sensor = rng.integers(0, 256, size=(720, 960, 3), dtype=np.uint8)
    p_f32 = sensor_to_portrait_rgb(sensor)
    p_u8 = sensor_to_portrait_rgb_u8(sensor)
    require(p_u8.shape == (3, 736, 512), f"unexpected portrait u8 shape {p_u8.shape}")
    require(p_u8.dtype == np.uint8, f"unexpected portrait u8 dtype {p_u8.dtype}")
    require(
        float(np.max(np.abs(p_f32 - p_u8.astype(np.float32) / 255.0))) <= (1.0 / 255.0 + 1e-5),
        "portrait f32 vs u8 mismatch",
    )


def verify_rust_arap_validator(g0_good: np.ndarray) -> None:
    w3_good = np.zeros((3, 65, 45), dtype=np.float32)
    w3_good[0] = g0_good[0]
    w3_good[1] = g0_good[1]
    c_zero = np.zeros((2, 65, 45), dtype=np.float32)
    with tempfile.TemporaryDirectory() as vdir:
        vpath = Path(vdir)
        rep_ok = invoke_rust_validate_mesh(
            [
                {
                    "w_3d": w3_good.tolist(),
                    "g0_uv": g0_good.tolist(),
                    "c_crease": c_zero.tolist(),
                    "gt_uv": g0_good.tolist(),
                    "gt_crease": c_zero.tolist(),
                }
            ],
            vpath,
            allow_python_mesh_fallback=False,
        )
        if rep_ok is None:
            raise AssertionError("invoke_rust_validate_mesh returned None on valid grid")
        require(bool(rep_ok["passed"]), f"expected valid grid to pass: {rep_ok}")
        require(bool(rep_ok["all_boundaries_simple"]), "expected simple boundary")
        require(float(rep_ok["min_det_j"]) >= MIN_DET_J, f"unexpected min_det_j: {rep_ok}")

        g0_bad = g0_good.copy()
        g0_bad[0] = -g0_bad[0]
        rep_bad = invoke_rust_validate_mesh(
            [
                {
                    "w_3d": w3_good.tolist(),
                    "g0_uv": g0_bad.tolist(),
                    "c_crease": c_zero.tolist(),
                    "gt_uv": g0_good.tolist(),
                    "gt_crease": c_zero.tolist(),
                }
            ],
            vpath,
            allow_python_mesh_fallback=False,
        )
        if rep_bad is None:
            raise AssertionError("invoke_rust_validate_mesh returned None on inverted grid")
        require(not rep_bad["passed"], "expected inverted grid to fail")
        require(rep_bad["failed_count"] == 1, f"expected failed_count=1: {rep_bad}")
        require(rep_bad["passed_count"] == 0, f"expected passed_count=0: {rep_bad}")

        rep_flat = invoke_rust_validate_mesh(
            [
                {
                    "w_3d": w3_good.reshape(-1).tolist(),
                    "g0_uv": g0_good[None, ...].tolist(),
                    "c_crease": c_zero.reshape(-1).tolist(),
                }
            ],
            vpath,
            allow_python_mesh_fallback=False,
        )
        if rep_flat is None:
            raise AssertionError("invoke_rust_validate_mesh returned None on flat payload")
        require(bool(rep_flat["passed"]), f"expected flat payload to pass: {rep_flat}")
        require(float(rep_flat["min_det_j"]) >= MIN_DET_J, f"unexpected min_det_j: {rep_flat}")
