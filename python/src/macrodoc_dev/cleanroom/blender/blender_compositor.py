# SPDX-License-Identifier: MPL-2.0
"""Blender 4.x/5.x compositor socket guards, image format helpers, and TARGA_RAW pass I/O.

Strictly Python 3.11+ compatible (embedded in Blender 4.5.17 LTS) and importable outside Blender
for offline unit testing of compositor/format guards.
"""

from __future__ import annotations

import os
import shutil
import sys
import tempfile
from collections.abc import Iterable
from dataclasses import dataclass
from pathlib import Path
from typing import Protocol, runtime_checkable

import numpy as np

try:
    import bpy as _bpy_mod
    from mathutils import Euler as _Euler, Matrix as _Matrix, Vector as _Vector
except ImportError:
    _bpy_mod = None
    _Euler = None
    _Matrix = None
    _Vector = None

RL_IMAGE_SOCKETS = ("Image", "Combined")
RL_INDEX_OB_SOCKETS = ("IndexOB", "Object Index")
RL_DIFF_COL_SOCKETS = ("DiffCol", "Diffuse Color")
PREFERRED_RAW_FORMATS = ("TARGA_RAW", "PNG", "OPEN_EXR", "OPEN_EXR_MULTILAYER")


class SocketLike(Protocol):
    @property
    def name(self) -> object: ...


class ViewLayerLike(Protocol):
    use_pass_object_index: bool
    use_pass_diffuse_color: bool


class RenderLayersNodeLike(Protocol):
    scene: object
    layer: str


@runtime_checkable
class SupportsCompression(Protocol):
    compression: int


class FileOutputItemLike(Protocol):
    override_node_format: bool


class FileOutputItemsLike(Protocol):
    def clear(self) -> object: ...
    def new(self, socket_type: str, name: str) -> FileOutputItemLike | None: ...


class FileOutputNodeLike(Protocol):
    file_output_items: FileOutputItemsLike


class NodeTreeOwnerLike(Protocol):
    use_nodes: bool


class TexImageNodeLike(Protocol):
    image: object


@dataclass(frozen=True)
class RenderTmpDirs:
    root: Path
    beauty: Path
    idx: Path
    diffcol: Path


def require_blender():
    if _bpy_mod is None or _Euler is None or _Matrix is None or _Vector is None:
        raise RuntimeError(
            "Blender bpy module unavailable outside Blender Python; run via `m-train render ...`"
        )
    return _bpy_mod, _Euler, _Matrix, _Vector


def configure_view_layer_passes(
    scene: object, active_view_layer: ViewLayerLike | None
) -> ViewLayerLike:
    """Enable Object Index and Diffuse Color passes on active and scene ViewLayers."""
    seen: set[int] = set()
    layers: list[ViewLayerLike] = []
    if active_view_layer is not None:
        layers.append(active_view_layer)
        seen.add(id(active_view_layer))
    for vl in getattr(scene, "view_layers", ()) or ():
        if id(vl) not in seen:
            layers.append(vl)
            seen.add(id(vl))
    for vl in layers:
        vl.use_pass_object_index = True
        vl.use_pass_diffuse_color = True
        update_fn = getattr(vl, "update", None)
        if callable(update_fn):
            update_fn()
    return active_view_layer if active_view_layer is not None else layers[0]


def bind_render_layers_node(
    rl_node: RenderLayersNodeLike, scene: object, view_layer: object
) -> None:
    """Bind scene and ViewLayer to CompositorNodeRLayers so pass outputs synchronize."""
    if hasattr(rl_node, "scene") and scene is not None:
        rl_node.scene = scene
    vl_name = getattr(view_layer, "name", None)
    if hasattr(rl_node, "layer") and isinstance(vl_name, str) and vl_name:
        rl_node.layer = vl_name
    update_fn = getattr(view_layer, "update", None)
    if callable(update_fn):
        update_fn()


def _format_sockets_diag(sockets: Iterable[object] | None) -> list[str]:
    items = []
    for sock in sockets if sockets is not None else ():
        name = getattr(sock, "name", repr(sock))
        enabled = getattr(sock, "enabled", True)
        bl_id = getattr(sock, "bl_idname", getattr(sock, "type", ""))
        items.append(f"{name}(enabled={enabled},type={bl_id})")
    return items


def resolve_render_layer_socket(
    rl_node: object,
    candidates: tuple[str, ...],
    pass_label: str,
    *,
    view_layer: object = None,
    blender_version: str = "unknown",
) -> SocketLike:
    """Resolve a pass-gated CompositorNodeRLayers output socket across Blender 4.x/5.x."""
    outputs: list[SocketLike] = list(getattr(rl_node, "outputs", ()) or ())
    lowered_candidates = tuple(c.lower() for c in candidates)
    matched: list[SocketLike] = [
        sock for cand in candidates for sock in outputs if getattr(sock, "name", None) == cand
    ]
    if not matched:
        matched = [
            sock
            for cand_low in lowered_candidates
            for sock in outputs
            if isinstance(getattr(sock, "name", ""), str)
            and str(getattr(sock, "name", "")).lower() == cand_low
        ]
    for sock in matched:
        if getattr(sock, "enabled", True):
            return sock

    vl_name = getattr(view_layer, "name", "<unknown>") if view_layer is not None else "<none>"
    idx_flag = (
        getattr(view_layer, "use_pass_object_index", "<n/a>") if view_layer is not None else "<n/a>"
    )
    diff_flag = (
        getattr(view_layer, "use_pass_diffuse_color", "<n/a>")
        if view_layer is not None
        else "<n/a>"
    )
    rl_scene = getattr(getattr(rl_node, "scene", None), "name", getattr(rl_node, "scene", None))
    rl_layer = getattr(rl_node, "layer", None)
    status = "matched socket(s) disabled" if matched else "no matching socket"
    raise RuntimeError(
        f"{pass_label} render-layer output unavailable ({status}; candidates={list(candidates)}, "
        f"blender={blender_version}, rl.scene={rl_scene!r}, rl.layer={rl_layer!r}, "
        f"view_layer={vl_name!r}, use_pass_object_index={idx_flag!r}, "
        f"use_pass_diffuse_color={diff_flag!r}, outputs={_format_sockets_diag(outputs)})"
    )


def resolve_node_socket(
    sockets: Iterable[SocketLike] | None, candidates: tuple[str, ...], label: str
) -> SocketLike:
    """Resolve a non-pass node socket by exact or case-insensitive name."""
    items = list(sockets) if sockets is not None else []
    for cand in candidates:
        for sock in items:
            if getattr(sock, "name", None) == cand:
                return sock
    for cand in candidates:
        cand_low = cand.lower()
        for sock in items:
            name = getattr(sock, "name", "")
            if isinstance(name, str) and name.lower() == cand_low:
                return sock
    raise RuntimeError(
        f"Missing socket for {label} (candidates={list(candidates)}, available={_format_sockets_diag(items)})"
    )


def resolve_file_output_input(fo_node: object, item_name: str, label: str) -> SocketLike:
    """Resolve a File Output input socket by item name, avoiding NodeSocketVirtual extend sockets."""
    inputs: list[SocketLike] = list(getattr(fo_node, "inputs", ()) or ())
    for sock in inputs:
        if getattr(sock, "name", None) == item_name:
            return sock
    item_low = item_name.lower()
    for sock in inputs:
        name = getattr(sock, "name", "")
        if isinstance(name, str) and name.lower() == item_low:
            return sock
    non_virtual = [
        sock
        for sock in inputs
        if getattr(sock, "bl_idname", "") != "NodeSocketVirtual"
        and getattr(sock, "type", "") != "CUSTOM"
    ]
    if non_virtual:
        return non_virtual[-1]
    raise RuntimeError(
        f"Missing File Output input socket for {label} (item={item_name!r}, inputs={_format_sockets_diag(inputs)})"
    )


def _enum_identifiers(struct_obj: object, prop_name: str) -> tuple[str, ...] | None:
    """Return RNA enum identifiers for `prop_name` when exposed by Blender."""
    bl_rna = getattr(struct_obj, "bl_rna", None)
    props = getattr(bl_rna, "properties", None) if bl_rna is not None else None
    if props is None:
        return None
    try:
        prop = props.get(prop_name)
    except (TypeError, KeyError, AttributeError):
        prop = None
    if prop is None:
        return None
    enum_items = getattr(prop, "enum_items", None)
    if enum_items is None:
        return None
    return tuple(getattr(it, "identifier", str(it)) for it in enum_items)


def _dedup_candidates(*values: str) -> tuple[str, ...]:
    out: list[str] = []
    for v in values:
        if v and v not in out:
            out.append(v)
    return tuple(out)


def assign_enum_candidate(
    struct_obj: object,
    prop_name: str,
    candidates: tuple[str, ...],
) -> tuple[str | None, dict[str, str]]:
    allowed = _enum_identifiers(struct_obj, prop_name)
    ordered = list(candidates)
    if allowed:
        in_allowed = [c for c in candidates if c in allowed]
        remainder = [c for c in candidates if c not in allowed]
        ordered = in_allowed + remainder
    errors: dict[str, str] = {}
    for cand in ordered:
        try:
            setattr(struct_obj, prop_name, cand)
        except (TypeError, ValueError, AttributeError) as exc:
            errors[cand] = f"{type(exc).__name__}: {exc}"
        else:
            return cand, errors
    return None, errors


def configure_image_format(
    img_format: object,
    *,
    preferred_formats: tuple[str, ...] = ("PNG", "OPEN_EXR", "OPEN_EXR_MULTILAYER"),
    color_mode: str = "RGB",
    color_depth: str = "8",
    label: str = "ImageFormatSettings",
) -> str:
    """Configure ImageFormatSettings across Blender 4.x and 5.x (media_type before file_format)."""
    if hasattr(img_format, "media_type"):
        # In Blender 5.0+, CompositorNodeOutputFile.format defaults to MULTI_LAYER_IMAGE,
        # which restricts file_format to ('OPEN_EXR_MULTILAYER',) until media_type = 'IMAGE'.
        assign_enum_candidate(img_format, "media_type", ("IMAGE", "MULTI_LAYER_IMAGE"))

    chosen_fmt, fmt_errors = assign_enum_candidate(img_format, "file_format", preferred_formats)
    if chosen_fmt is None:
        allowed_fmt = _enum_identifiers(img_format, "file_format")
        media_val = getattr(img_format, "media_type", "<n/a>")
        raise RuntimeError(
            f"Unable to select supported file_format for {label} "
            f"(media_type={media_val!r}, preferred={list(preferred_formats)}, "
            f"enum_items={allowed_fmt!r}, errors={fmt_errors})"
        )

    assign_enum_candidate(
        img_format, "color_mode", _dedup_candidates(color_mode, "RGB", "RGBA", "BW")
    )
    depth_fallbacks = ("16", "32", "8") if "EXR" in chosen_fmt else ("8", "16", "32")
    assign_enum_candidate(
        img_format, "color_depth", _dedup_candidates(color_depth, *depth_fallbacks)
    )
    if chosen_fmt == "PNG" and isinstance(img_format, SupportsCompression):
        img_format.compression = 0
    return chosen_fmt


def clear_compositor_outputs(out_dir: Path) -> None:
    try:
        with os.scandir(out_dir) as it:
            for entry in it:
                if entry.is_file() and entry.name.lower().endswith((".tga", ".png", ".exr")):
                    os.unlink(entry.path)
                elif entry.is_dir():
                    for pattern in ("*.tga", "*.png", "*.exr"):
                        for old_file in Path(entry.path).rglob(pattern):
                            old_file.unlink()
    except FileNotFoundError:
        pass


def find_compositor_output(out_dir: Path, pass_name: str) -> Path:
    with os.scandir(out_dir) as it:
        found = [
            entry.path
            for entry in it
            if entry.is_file() and entry.name.lower().endswith((".tga", ".png", ".exr"))
        ]
    if found:
        found.sort()
        return Path(found[0])
    for pattern in ("*.tga", "*.png", "*.exr"):
        matches = sorted(out_dir.rglob(pattern))
        if matches:
            return matches[0]
    entries = sorted(str(p.relative_to(out_dir)) for p in out_dir.rglob("*") if p.is_file())
    raise RuntimeError(f"{pass_name} compositor output missing under {out_dir} (files={entries})")


def _add_file_output_item_v5(
    fo_node: FileOutputNodeLike, socket_types: tuple[str, ...], item_name: str, label: str
) -> SocketLike:
    """Create a Blender 5.0+ file_output_items entry and return its bound input socket."""
    items = fo_node.file_output_items
    items.clear()
    last_exc: Exception | None = None
    for st in socket_types:
        try:
            item = items.new(st, item_name)
            if item is not None and hasattr(item, "override_node_format"):
                item.override_node_format = False
            return resolve_file_output_input(fo_node, item_name, label)
        except (RuntimeError, TypeError, ValueError, AttributeError) as exc:
            last_exc = exc
    raise RuntimeError(
        f"Failed to add File Output item {item_name!r} for {label} with socket_types={list(socket_types)}: {last_exc}"
    )


def ensure_node_tree(data_block: NodeTreeOwnerLike, bpy_version: tuple[int, ...]) -> None:
    """Enable node tree compatibly across Blender 4.x and 5.0+ (where use_nodes is deprecated)."""
    if getattr(data_block, "node_tree", None) is None or bpy_version < (5, 0, 0):
        data_block.use_nodes = True


def select_render_tmp_root() -> Path:
    """Use Linux `/dev/shm` RAM tmpfs when writable with >= 256 MiB free, else TMPDIR."""
    shm_dir = Path(os.sep, "dev", "shm")
    if sys.platform.startswith("linux") and shm_dir.is_dir() and os.access(shm_dir, os.W_OK):
        try:
            if shutil.disk_usage(shm_dir).free >= 256 * 1024 * 1024:
                return Path(tempfile.mkdtemp(prefix="macrodoc_render_", dir=str(shm_dir)))
        except OSError:
            pass
    return Path(tempfile.mkdtemp(prefix="macrodoc_render_"))


def read_targa_raw_u8(img_path: Path, expected_w: int, expected_h: int) -> np.ndarray | None:
    """Zero-copy NumPy reader for uncompressed 8-bit/24-bit/32-bit TARGA_RAW files.

    Avoids `bpy.data.images.load` + 33 MB float32 RGBA conversion per scene (~100x faster).
    Returns `(H, W, 3)` uint8 RGB or `(H, W)` uint8 grayscale, or `None` if not uncompressed TGA.
    """
    if img_path.suffix.lower() != ".tga":
        return None
    raw = img_path.read_bytes()
    if len(raw) < 18:
        return None
    id_len, color_map_type, image_type = raw[0], raw[1], raw[2]
    w = int.from_bytes(raw[12:14], "little")
    h = int.from_bytes(raw[14:16], "little")
    bpp, descriptor = raw[16], raw[17]
    if (
        color_map_type != 0
        or image_type not in (2, 3)
        or w != expected_w
        or h != expected_h
        or (descriptor & 0x10)
    ):
        return None
    offset = 18 + id_len
    top_down = bool(descriptor & 0x20)
    if image_type == 3 and bpp == 8 and len(raw) >= offset + w * h:
        arr = np.frombuffer(raw, dtype=np.uint8, count=w * h, offset=offset).reshape(h, w)
        return np.ascontiguousarray(arr if top_down else arr[::-1])
    if image_type == 2 and bpp in (24, 32):
        ch = bpp // 8
        nbytes = w * h * ch
        if len(raw) >= offset + nbytes:
            arr = np.frombuffer(raw, dtype=np.uint8, count=nbytes, offset=offset).reshape(h, w, ch)
            rgb = arr[..., 2::-1]  # BGR(A) -> RGB
            return np.ascontiguousarray(rgb if top_down else rgb[::-1])
    return None


def _read_blender_image_array(img_path: Path, expected_w: int, expected_h: int) -> np.ndarray:
    """Read pixels via `foreach_get` into preallocated NumPy array (fallback for PNG/EXR)."""
    bpy, _, _, _ = require_blender()
    img = bpy.data.images.load(str(img_path))
    try:
        ch = int(getattr(img, "channels", 4)) or 4
        n_floats = expected_w * expected_h * ch
        if len(img.pixels) != n_floats:
            raise RuntimeError(
                f"Unexpected pixel buffer length from {img_path}: got {len(img.pixels)}, expected {n_floats}"
            )
        buf = np.empty(n_floats, dtype=np.float32)
        img.pixels.foreach_get(buf)
        return np.flipud(buf.reshape(expected_h, expected_w, ch))
    finally:
        bpy.data.images.remove(img)


def read_pass_rgb_u8(img_path: Path, expected_w: int, expected_h: int) -> np.ndarray:
    fast = read_targa_raw_u8(img_path, expected_w, expected_h)
    if fast is not None:
        if fast.ndim == 2:
            return np.repeat(fast[..., None], 3, axis=2)
        return fast
    arr = _read_blender_image_array(img_path, expected_w, expected_h)
    return np.clip(arr[..., :3] * 255.0 + 0.5, 0.0, 255.0).astype(np.uint8)


def read_pass_index_norm(img_path: Path, expected_w: int, expected_h: int) -> np.ndarray:
    fast = read_targa_raw_u8(img_path, expected_w, expected_h)
    if fast is not None:
        chan = fast if fast.ndim == 2 else fast[..., 0]
        return chan.astype(np.float32) * np.float32(1.0 / 255.0)
    arr = _read_blender_image_array(img_path, expected_w, expected_h)
    return arr[..., 0]


def setup_compositor_v5(active_vl: object, dirs: RenderTmpDirs, blender_ver: str) -> None:
    bpy, _, _, _ = require_blender()
    scene = bpy.context.scene
    tree = bpy.data.node_groups.new("MacrodocComp", "CompositorNodeTree")
    scene.compositing_node_group = tree
    tree.interface.new_socket(name="Image", in_out="OUTPUT", socket_type="NodeSocketColor")
    rl = tree.nodes.new("CompositorNodeRLayers")
    bind_render_layers_node(rl, scene, active_vl)
    comp_out = tree.nodes.new("NodeGroupOutput")
    img_sock = resolve_render_layer_socket(
        rl, RL_IMAGE_SOCKETS, "Image", view_layer=active_vl, blender_version=blender_ver
    )
    comp_in = resolve_node_socket(comp_out.inputs, RL_IMAGE_SOCKETS, "NodeGroupOutput")
    tree.links.new(img_sock, comp_in)

    try:
        math_node = tree.nodes.new("ShaderNodeMath")
    except (RuntimeError, KeyError, TypeError, ValueError):
        math_node = tree.nodes.new("CompositorNodeMath")
    math_node.operation = "MULTIPLY"
    math_node.inputs[1].default_value = 0.25
    idx_sock = resolve_render_layer_socket(
        rl, RL_INDEX_OB_SOCKETS, "IndexOB", view_layer=active_vl, blender_version=blender_ver
    )
    tree.links.new(idx_sock, math_node.inputs[0])

    fo_idx = tree.nodes.new("CompositorNodeOutputFile")
    fo_idx.directory = str(dirs.idx)
    fo_idx.file_name = "idx_"
    configure_image_format(
        fo_idx.format,
        preferred_formats=PREFERRED_RAW_FORMATS,
        color_mode="BW",
        color_depth="8",
        label="IndexOB File Output (Blender 5+)",
    )
    fo_idx_in = _add_file_output_item_v5(
        fo_idx, ("FLOAT", "VALUE", "NodeSocketFloat", "RGBA"), "idx", "IndexOB File Output"
    )
    math_out = resolve_node_socket(math_node.outputs, ("Value",), "MathNode IndexOB")
    tree.links.new(math_out, fo_idx_in)

    diff_sock = resolve_render_layer_socket(
        rl, RL_DIFF_COL_SOCKETS, "DiffCol", view_layer=active_vl, blender_version=blender_ver
    )
    fo_dc = tree.nodes.new("CompositorNodeOutputFile")
    fo_dc.directory = str(dirs.diffcol)
    fo_dc.file_name = "diffcol_"
    configure_image_format(
        fo_dc.format,
        preferred_formats=PREFERRED_RAW_FORMATS,
        color_mode="RGB",
        color_depth="8",
        label="DiffCol File Output (Blender 5+)",
    )
    fo_dc_in = _add_file_output_item_v5(
        fo_dc, ("RGBA", "NodeSocketColor"), "diffcol", "DiffCol File Output"
    )
    tree.links.new(diff_sock, fo_dc_in)


def setup_compositor_v4(active_vl: object, dirs: RenderTmpDirs, blender_ver: str) -> None:
    bpy, _, _, _ = require_blender()
    scene = bpy.context.scene
    scene.use_nodes = True
    tree = scene.node_tree
    tree.nodes.clear()
    rl = tree.nodes.new("CompositorNodeRLayers")
    bind_render_layers_node(rl, scene, active_vl)
    comp_out = tree.nodes.new("CompositorNodeComposite")
    img_sock = resolve_render_layer_socket(
        rl, RL_IMAGE_SOCKETS, "Image", view_layer=active_vl, blender_version=blender_ver
    )
    comp_in = resolve_node_socket(comp_out.inputs, RL_IMAGE_SOCKETS, "CompositorNodeComposite")
    tree.links.new(img_sock, comp_in)

    math_node = tree.nodes.new("CompositorNodeMath")
    math_node.operation = "MULTIPLY"
    math_node.inputs[1].default_value = 0.25
    idx_sock = resolve_render_layer_socket(
        rl, RL_INDEX_OB_SOCKETS, "IndexOB", view_layer=active_vl, blender_version=blender_ver
    )
    tree.links.new(idx_sock, math_node.inputs[0])

    fo_idx = tree.nodes.new("CompositorNodeOutputFile")
    configure_image_format(
        fo_idx.format,
        preferred_formats=PREFERRED_RAW_FORMATS,
        color_mode="BW",
        color_depth="8",
        label="IndexOB File Output (Blender 4.x)",
    )
    fo_idx.base_path = str(dirs.idx)
    fo_idx.file_slots[0].path = "idx_"
    math_out = resolve_node_socket(math_node.outputs, ("Value",), "MathNode IndexOB")
    tree.links.new(math_out, fo_idx.inputs[0])

    diff_sock = resolve_render_layer_socket(
        rl, RL_DIFF_COL_SOCKETS, "DiffCol", view_layer=active_vl, blender_version=blender_ver
    )
    fo_dc = tree.nodes.new("CompositorNodeOutputFile")
    configure_image_format(
        fo_dc.format,
        preferred_formats=PREFERRED_RAW_FORMATS,
        color_mode="RGB",
        color_depth="8",
        label="DiffCol File Output (Blender 4.x)",
    )
    fo_dc.base_path = str(dirs.diffcol)
    fo_dc.file_slots[0].path = "diffcol_"
    tree.links.new(diff_sock, fo_dc.inputs[0])
