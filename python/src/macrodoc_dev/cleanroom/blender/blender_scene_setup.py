# SPDX-License-Identifier: MPL-2.0
"""Cycles GPU backend setup, persistent Blender scene graph construction, and per-frame updates.

Strictly Python 3.11+ compatible (embedded in Blender 4.5.17 LTS).
"""

from __future__ import annotations

import json
import math
import random
import sys
from collections.abc import Callable
from dataclasses import dataclass
from pathlib import Path
from typing import Any

import numpy as np

from macrodoc_dev.cleanroom.blender.blender_compositor import (
    PREFERRED_RAW_FORMATS,
    TexImageNodeLike,
    assign_enum_candidate,
    configure_image_format,
    configure_view_layer_passes,
    ensure_node_tree,
    require_blender,
)
from macrodoc_dev.cleanroom.core.ml_storage import ShardMetadata
from macrodoc_dev.cleanroom.core.origami_geometry import (
    is_val_doc_idx,
    make_scene_rng,
    perspective_matrix_blender,
    sample_camera_pose_and_labels,
    split_pool_train_val,
    synthesize_deformed_grid,
)
from macrodoc_dev.cleanroom.core.origami_sensor_ops import (
    DEFORM_MODES,
    GRID_COLS,
    GRID_ROWS,
    SENSOR_H,
    SENSOR_W,
)

_SKIN_TONES = (
    (0.76, 0.56, 0.45, 1.0),
    (0.62, 0.43, 0.32, 1.0),
    (0.45, 0.29, 0.20, 1.0),
    (0.28, 0.17, 0.12, 1.0),
)


@dataclass(frozen=True)
class AssetPools:
    docs_count: int
    train_docs: list[dict[str, Any]]
    val_docs: list[dict[str, Any]]
    train_hdris: list[dict[str, Any]]
    val_hdris: list[dict[str, Any]]
    train_white: list[dict[str, Any]]
    val_white: list[dict[str, Any]]
    train_dark: list[dict[str, Any]]
    val_dark: list[dict[str, Any]]
    hands: list[str]


@dataclass
class PersistentSceneState:
    hdri_images: dict[str, Any]
    w_env: Any
    w_map: Any
    w_bg: Any
    desk: Any
    desk_materials: dict[str, tuple[Any, Any, Any]]
    paper_mesh: Any
    ptex: Any
    back_tex: Any
    bleed_mix: Any
    white_dummy_img: Any
    pbsdf: Any
    hbsdf: Any
    hand_objs: dict[str, Any]
    light_data: Any
    light_obj: Any
    phone_occ: Any
    cam_data: Any
    cam_obj: Any
    get_doc_image: Callable[[str], Any]
    pools: AssetPools


def load_asset_pools(corpus_dir: Path, assets_dir: Path) -> AssetPools:
    manifest_path = corpus_dir / "provenance_manifest.json"
    prov_path = assets_dir / "cc0_provenance.json"
    if not manifest_path.is_file():
        raise FileNotFoundError(f"Missing Typst corpus manifest: {manifest_path}")
    if not prov_path.is_file():
        raise FileNotFoundError(f"Missing CC0 assets provenance: {prov_path}")

    corpus_items = sorted(
        (
            it
            for it in json.loads(manifest_path.read_text(encoding="utf-8"))["items"]
            if it.get("png_relpath")
        ),
        key=lambda it: int(it["doc_idx"]),
    )
    if not corpus_items:
        raise RuntimeError("No compiled PNG entries in Typst corpus manifest")
    if len(corpus_items) < 10:
        raise RuntimeError(
            f"Need >= 10 Typst corpus items for disjoint train/val split, got {len(corpus_items)}"
        )

    prov = json.loads(prov_path.read_text(encoding="utf-8"))
    hdris = sorted((a for a in prov["assets"] if a["kind"] == "hdri"), key=lambda a: str(a["id"]))
    tex_by_id: dict[str, dict[str, Any]] = {}
    for a in prov["assets"]:
        if a["kind"] == "pbr_texture":
            slot = tex_by_id.setdefault(
                a["id"],
                {"id": a["id"], "is_white_negative": bool(a["is_white_negative"]), "maps": {}},
            )
            slot["maps"][a["map"]] = str(assets_dir / a["relpath"])
    hands = sorted(
        str(assets_dir / a["relpath"]) for a in prov["assets"] if a["kind"] == "static_hand_mesh"
    )

    white_surfaces = sorted(
        (v for v in tex_by_id.values() if v["is_white_negative"]), key=lambda v: str(v["id"])
    )
    dark_surfaces = sorted(
        (v for v in tex_by_id.values() if not v["is_white_negative"]), key=lambda v: str(v["id"])
    )
    if len(white_surfaces) < 2 or len(dark_surfaces) < 2 or len(hdris) < 2:
        raise RuntimeError(
            "Need >= 2 white surfaces, >= 2 dark surfaces, and >= 2 HDRIs for disjoint train/val split"
        )

    train_docs = [it for it in corpus_items if not is_val_doc_idx(int(it["doc_idx"]))]
    val_docs = [it for it in corpus_items if is_val_doc_idx(int(it["doc_idx"]))]
    if not train_docs or not val_docs:
        raise RuntimeError(
            f"Disjoint Typst train/val split produced empty partition (train={len(train_docs)}, val={len(val_docs)})"
        )
    train_hdris, val_hdris = split_pool_train_val(hdris)
    train_white, val_white = split_pool_train_val(white_surfaces)
    train_dark, val_dark = split_pool_train_val(dark_surfaces)
    return AssetPools(
        docs_count=len(corpus_items),
        train_docs=train_docs,
        val_docs=val_docs,
        train_hdris=train_hdris,
        val_hdris=val_hdris,
        train_white=train_white,
        val_white=val_white,
        train_dark=train_dark,
        val_dark=val_dark,
        hands=hands,
    )


def _select_cycles_backend(require_gpu: bool) -> str:
    bpy, _, _, _ = require_blender()
    scene = bpy.context.scene
    prefs = bpy.context.preferences.addons["cycles"].preferences
    if sys.platform == "darwin":
        prefs.compute_device_type = "METAL"
        prefs.get_devices()
        metal_devs = [d for d in prefs.devices if d.type == "METAL"]
        for d in prefs.devices:
            d.use = d.type == "METAL"
        if not metal_devs:
            raise RuntimeError("No Cycles METAL GPU device available")
        scene.cycles.device = "GPU"
        return "METAL"
    if sys.platform.startswith("linux"):
        for backend in ("OPTIX", "CUDA"):
            try:
                prefs.compute_device_type = backend
                prefs.get_devices()
                devs = [d for d in prefs.devices if d.type == backend]
                if devs:
                    for d in prefs.devices:
                        d.use = d.type == backend
                    scene.cycles.device = "GPU"
                    print(f"[Cycles] Enabled Linux {backend} GPU ({len(devs)} device(s))")
                    return backend
            except (RuntimeError, TypeError, ValueError, AttributeError) as exc:
                print(f"[Cycles] Skipping {backend} backend probe: {exc}", flush=True)
        if require_gpu:
            raise RuntimeError(
                "No Cycles OPTIX or CUDA GPU device available on Linux (--require-gpu active)"
            )
        scene.cycles.device = "CPU"
        return "CPU"
    if require_gpu:
        raise RuntimeError(f"No GPU backend configured for platform {sys.platform}")
    scene.cycles.device = "CPU"
    return "CPU"


def configure_cycles_scene(samples: int, require_gpu: bool) -> tuple[str, object]:
    bpy, _, _, _ = require_blender()
    scene = bpy.context.scene
    scene.render.engine = "CYCLES"
    active_backend = _select_cycles_backend(require_gpu)

    scene.cycles.samples = samples
    scene.cycles.use_adaptive_sampling = True
    if samples >= 16:
        if hasattr(scene.cycles, "adaptive_threshold"):
            scene.cycles.adaptive_threshold = 0.04
        if hasattr(scene.cycles, "adaptive_min_samples"):
            scene.cycles.adaptive_min_samples = min(samples, 8)
    scene.cycles.use_denoising = True
    if hasattr(scene.cycles, "denoiser"):
        denoiser_order = (
            ("OPTIX", "OPENIMAGEDENOISE")
            if active_backend == "OPTIX"
            else ("OPENIMAGEDENOISE", "OPTIX")
        )
        assign_enum_candidate(scene.cycles, "denoiser", denoiser_order)
    if hasattr(scene.cycles, "denoising_use_gpu"):
        scene.cycles.denoising_use_gpu = True
    if hasattr(scene.cycles, "denoising_input_passes"):
        assign_enum_candidate(
            scene.cycles, "denoising_input_passes", ("RGB_ALBEDO", "RGB_ALBEDO_NORMAL")
        )
    if hasattr(scene.cycles, "denoising_prefilter"):
        assign_enum_candidate(scene.cycles, "denoising_prefilter", ("NONE", "FAST", "ACCURATE"))

    scene.cycles.max_bounces = 4
    scene.cycles.diffuse_bounces = 2
    scene.cycles.glossy_bounces = 2
    scene.cycles.transmission_bounces = 0
    scene.cycles.volume_bounces = 0
    scene.cycles.transparent_max_bounces = 4
    scene.cycles.caustics_reflective = False
    scene.cycles.caustics_refractive = False
    scene.render.use_persistent_data = True
    scene.render.use_file_extension = True

    scene.render.resolution_x = SENSOR_W
    scene.render.resolution_y = SENSOR_H
    scene.render.resolution_percentage = 100
    configure_image_format(
        scene.render.image_settings,
        preferred_formats=PREFERRED_RAW_FORMATS,
        color_mode="RGB",
        color_depth="8",
        label="scene.render.image_settings",
    )
    scene.view_settings.view_transform = "AgX"
    scene.view_settings.exposure = -0.35
    active_vl = configure_view_layer_passes(scene, bpy.context.view_layer)
    return active_backend, active_vl


def _build_world_nodes() -> tuple[Any, Any, Any]:
    bpy, _, _, _ = require_blender()
    scene = bpy.context.scene
    if not scene.world:
        scene.world = bpy.data.worlds.new("World")
    ensure_node_tree(scene.world, bpy.app.version)
    wnodes = scene.world.node_tree.nodes
    wlinks = scene.world.node_tree.links
    wnodes.clear()
    w_out = wnodes.new("ShaderNodeOutputWorld")
    w_bg = wnodes.new("ShaderNodeBackground")
    w_env = wnodes.new("ShaderNodeTexEnvironment")
    w_map = wnodes.new("ShaderNodeMapping")
    w_coord = wnodes.new("ShaderNodeTexCoord")
    wlinks.new(w_coord.outputs["Generated"], w_map.inputs["Vector"])
    wlinks.new(w_map.outputs["Vector"], w_env.inputs["Vector"])
    wlinks.new(w_env.outputs["Color"], w_bg.inputs["Color"])
    wlinks.new(w_bg.outputs["Background"], w_out.inputs["Surface"])
    return w_env, w_map, w_bg


def _build_desk_and_materials(pools: AssetPools) -> tuple[Any, dict[str, tuple[Any, Any, Any]]]:
    bpy, _, _, _ = require_blender()
    bpy.ops.mesh.primitive_plane_add(size=1.4, location=(0.0, 0.0, 0.0))
    desk = bpy.context.active_object
    desk.name = "Desk"
    desk.pass_index = 0

    desk_materials: dict[str, tuple[Any, Any, Any]] = {}
    for surf in pools.train_white + pools.val_white + pools.train_dark + pools.val_dark:
        sid = str(surf["id"])
        if sid in desk_materials:
            continue
        desk_mat = bpy.data.materials.new(f"DeskMat_{sid}")
        ensure_node_tree(desk_mat, bpy.app.version)
        dnodes = desk_mat.node_tree.nodes
        dlinks = desk_mat.node_tree.links
        bsdf = dnodes.get("Principled BSDF")
        tc = dnodes.new("ShaderNodeTexCoord")
        mp = dnodes.new("ShaderNodeMapping")
        dlinks.new(tc.outputs["UV"], mp.inputs["Vector"])

        tex_diff = dnodes.new("ShaderNodeTexImage")
        tex_diff.image = bpy.data.images.load(surf["maps"]["diff"], check_existing=True)
        hsv_node = dnodes.new("ShaderNodeHueSaturation")
        dlinks.new(mp.outputs["Vector"], tex_diff.inputs["Vector"])
        dlinks.new(tex_diff.outputs["Color"], hsv_node.inputs["Color"])
        dlinks.new(hsv_node.outputs["Color"], bsdf.inputs["Base Color"])

        tex_rough = dnodes.new("ShaderNodeTexImage")
        tex_rough.image = bpy.data.images.load(surf["maps"]["rough"], check_existing=True)
        tex_rough.image.colorspace_settings.name = "Non-Color"
        dlinks.new(mp.outputs["Vector"], tex_rough.inputs["Vector"])
        dlinks.new(tex_rough.outputs["Color"], bsdf.inputs["Roughness"])

        tex_nor = dnodes.new("ShaderNodeTexImage")
        tex_nor.image = bpy.data.images.load(surf["maps"]["nor_gl"], check_existing=True)
        tex_nor.image.colorspace_settings.name = "Non-Color"
        nmap = dnodes.new("ShaderNodeNormalMap")
        nmap.inputs["Strength"].default_value = 0.65
        dlinks.new(mp.outputs["Vector"], tex_nor.inputs["Vector"])
        dlinks.new(tex_nor.outputs["Color"], nmap.inputs["Color"])
        dlinks.new(nmap.outputs["Normal"], bsdf.inputs["Normal"])
        desk_materials[sid] = (desk_mat, mp, hsv_node)
    return desk, desk_materials


def _build_paper_mesh_and_material(seed: int) -> tuple[Any, Any, Any, Any, Any, Any]:
    bpy, _, _, _ = require_blender()
    flat_geom = synthesize_deformed_grid(
        "perspective",
        make_scene_rng(seed),
        physics_level="fast",
    )
    init_verts = np.transpose(flat_geom["w_3d"], (1, 2, 0)).reshape(-1, 3).tolist()
    faces = [
        (
            r * GRID_COLS + c,
            (r + 1) * GRID_COLS + c,
            (r + 1) * GRID_COLS + c + 1,
            r * GRID_COLS + c + 1,
        )
        for r in range(GRID_ROWS - 1)
        for c in range(GRID_COLS - 1)
    ]

    paper_mesh = bpy.data.meshes.new("MacrodocPaperMesh")
    paper_mesh.from_pydata(init_verts, [], faces)
    uv_layer = paper_mesh.uv_layers.new(name="UVMap")
    for poly in paper_mesh.polygons:
        for loop_idx in poly.loop_indices:
            v_idx = paper_mesh.loops[loop_idx].vertex_index
            rr, cc = divmod(int(v_idx), GRID_COLS)
            uv_layer.data[loop_idx].uv = (cc / (GRID_COLS - 1), 1.0 - (rr / (GRID_ROWS - 1)))

    paper_obj = bpy.data.objects.new("MacrodocPaper", paper_mesh)
    paper_obj.pass_index = 1
    bpy.context.collection.objects.link(paper_obj)

    white_dummy_img = bpy.data.images.new("MacrodocWhite1x1", width=1, height=1)
    white_dummy_img.pixels = (1.0, 1.0, 1.0, 1.0)

    paper_mat = bpy.data.materials.new("PaperMat")
    ensure_node_tree(paper_mat, bpy.app.version)
    pnodes = paper_mat.node_tree.nodes
    plinks = paper_mat.node_tree.links
    pbsdf = pnodes.get("Principled BSDF")

    ptex = pnodes.new("ShaderNodeTexImage")
    ptex.extension = "EXTEND"
    back_tc = pnodes.new("ShaderNodeTexCoord")
    back_map = pnodes.new("ShaderNodeMapping")
    back_map.inputs["Location"].default_value = (1.0, 0.0, 0.0)
    back_map.inputs["Scale"].default_value = (-1.0, 1.0, 1.0)
    back_tex = pnodes.new("ShaderNodeTexImage")
    back_tex.extension = "EXTEND"
    back_tex.image = white_dummy_img
    bleed_mix = pnodes.new("ShaderNodeMix")
    bleed_mix.data_type = "RGBA"
    bleed_mix.blend_type = "MULTIPLY"
    bleed_mix.clamp_result = True
    bleed_mix.inputs["Factor"].default_value = 0.0
    plinks.new(back_tc.outputs["UV"], back_map.inputs["Vector"])
    plinks.new(back_map.outputs["Vector"], back_tex.inputs["Vector"])
    plinks.new(ptex.outputs["Color"], bleed_mix.inputs[6])
    plinks.new(back_tex.outputs["Color"], bleed_mix.inputs[7])
    plinks.new(bleed_mix.outputs[2], pbsdf.inputs["Base Color"])
    paper_obj.data.materials.append(paper_mat)
    return paper_mesh, ptex, back_tex, bleed_mix, white_dummy_img, pbsdf


def _make_doc_image_loader(
    corpus_dir: Path, ptex: TexImageNodeLike, back_tex: TexImageNodeLike, white_dummy_img: object
) -> Callable[[str], object]:
    bpy, _, _, _ = require_blender()
    doc_img_lru: list[str] = []
    doc_img_map: dict[str, object] = {}

    def get_doc_image(relpath: str) -> object:
        full = str(corpus_dir / relpath)
        if full in doc_img_map:
            doc_img_lru.remove(full)
            doc_img_lru.append(full)
            return doc_img_map[full]
        img = bpy.data.images.load(full, check_existing=True)
        doc_img_map[full] = img
        doc_img_lru.append(full)
        while len(doc_img_lru) > 16:
            evict_path = doc_img_lru.pop(0)
            old_img = doc_img_map.pop(evict_path, None)
            if old_img is not None:
                if ptex.image == old_img:
                    ptex.image = white_dummy_img
                if back_tex.image == old_img:
                    back_tex.image = white_dummy_img
                if old_img not in (ptex.image, back_tex.image):
                    try:
                        bpy.data.images.remove(old_img, do_unlink=True)
                    except TypeError:
                        if getattr(old_img, "users", 0) == 0:
                            bpy.data.images.remove(old_img)
        return img

    return get_doc_image


def init_persistent_scene(
    corpus_dir: Path, assets_dir: Path, seed: int, pools: AssetPools
) -> PersistentSceneState:
    bpy, _, _, _ = require_blender()
    scene = bpy.context.scene
    bpy.ops.object.select_all(action="SELECT")
    bpy.ops.object.delete(use_global=False)

    hdri_images: dict[str, Any] = {}
    for entry in pools.train_hdris + pools.val_hdris:
        hid = str(entry["id"])
        if hid not in hdri_images:
            hdri_images[hid] = bpy.data.images.load(
                str(assets_dir / entry["relpath"]), check_existing=True
            )

    w_env, w_map, w_bg = _build_world_nodes()
    desk, desk_materials = _build_desk_and_materials(pools)
    paper_mesh, ptex, back_tex, bleed_mix, white_dummy_img, pbsdf = _build_paper_mesh_and_material(
        seed
    )

    hand_mat = bpy.data.materials.new("HandSkinMat")
    ensure_node_tree(hand_mat, bpy.app.version)
    hbsdf = hand_mat.node_tree.nodes.get("Principled BSDF")
    hand_objs: dict[str, Any] = {}
    for hand_path in pools.hands:
        bpy.ops.wm.obj_import(filepath=hand_path)
        h_obj = bpy.context.selected_objects[0]
        h_obj.pass_index = 2
        h_obj.data.materials.clear()
        h_obj.data.materials.append(hand_mat)
        h_obj.hide_render = True
        hand_objs[hand_path] = h_obj

    light_data = bpy.data.lights.new(name="KeyArea", type="AREA")
    light_obj = bpy.data.objects.new(name="KeyArea", object_data=light_data)
    bpy.context.collection.objects.link(light_obj)

    bpy.ops.mesh.primitive_cube_add(size=1.0, location=(0.0, 0.0, 0.5))
    phone_occ = bpy.context.active_object
    phone_occ.name = "PhoneOccluder"
    phone_occ.scale = (0.075, 0.155, 0.008)
    phone_occ.pass_index = 0
    phone_occ.visible_camera = False
    phone_occ.hide_render = True

    cam_data = bpy.data.cameras.new("Cam")
    cam_data.sensor_width = 36.0
    cam_obj = bpy.data.objects.new("Cam", cam_data)
    bpy.context.collection.objects.link(cam_obj)
    scene.camera = cam_obj

    return PersistentSceneState(
        hdri_images=hdri_images,
        w_env=w_env,
        w_map=w_map,
        w_bg=w_bg,
        desk=desk,
        desk_materials=desk_materials,
        paper_mesh=paper_mesh,
        ptex=ptex,
        back_tex=back_tex,
        bleed_mix=bleed_mix,
        white_dummy_img=white_dummy_img,
        pbsdf=pbsdf,
        hbsdf=hbsdf,
        hand_objs=hand_objs,
        light_data=light_data,
        light_obj=light_obj,
        phone_occ=phone_occ,
        cam_data=cam_data,
        cam_obj=cam_obj,
        get_doc_image=_make_doc_image_loader(corpus_dir, ptex, back_tex, white_dummy_img),
        pools=pools,
    )


def _apply_hand_and_key_light(
    state: PersistentSceneState,
    geom: dict[str, Any],
    rng: random.Random,
) -> None:
    _, _, _, vector_cls = require_blender()
    w_3d = geom["w_3d"]
    for h_obj in state.hand_objs.values():
        h_obj.hide_render = True
    if state.pools.hands and rng.random() < 0.35:
        hand_path = rng.choice(state.pools.hands)
        h_obj = state.hand_objs[hand_path]
        h_obj.hide_render = False
        side = -1.0 if "left" in Path(hand_path).name else 1.0
        edge_x = side * (geom["paper_w"] * 0.48)
        edge_y = rng.uniform(-geom["paper_h"] * 0.25, geom["paper_h"] * 0.25)
        h_obj.location = (edge_x, edge_y, float(np.max(w_3d[2])) + 0.004)
        h_obj.rotation_euler = (0.0, 0.0, rng.uniform(-0.25, 0.25))
        state.hbsdf.inputs["Base Color"].default_value = rng.choice(_SKIN_TONES)
        state.hbsdf.inputs["Roughness"].default_value = rng.uniform(0.42, 0.62)

    state.light_data.energy = rng.uniform(1.4, 3.8)
    state.light_data.size = rng.uniform(0.10, 0.24)
    lx, ly, lz = rng.uniform(-0.35, 0.35), rng.uniform(-0.35, 0.35), rng.uniform(0.60, 0.90)
    state.light_obj.location = (lx, ly, lz)
    direction = vector_cls((0.0, 0.0, 0.0)) - state.light_obj.location
    state.light_obj.rotation_euler = direction.to_track_quat("-Z", "Y").to_euler()

    if rng.random() < 0.55:
        state.phone_occ.hide_render = False
        state.phone_occ.location = (lx * 0.42, ly * 0.42, lz * 0.42)
    else:
        state.phone_occ.hide_render = True


def apply_scene_lighting_and_geometry(
    state: PersistentSceneState,
    scene_idx: int,
    rng: random.Random,
    physics_level: str,
) -> tuple[dict[str, Any], ShardMetadata]:
    pools = state.pools
    is_val = (scene_idx % 10) == 9
    split = "val" if is_val else "train"
    split_idx = (scene_idx // 10) if is_val else (scene_idx - (scene_idx // 10))
    is_white_neg = (split_idx % 5) < 2

    doc_entry = rng.choice(pools.val_docs if is_val else pools.train_docs)
    hdri_entry = rng.choice(pools.val_hdris if is_val else pools.train_hdris)
    surf_pool = (
        (pools.val_white if is_val else pools.train_white)
        if is_white_neg
        else (pools.val_dark if is_val else pools.train_dark)
    )
    surf_entry = rng.choice(surf_pool)
    deform_mode = DEFORM_MODES[((split_idx // 5) + split_idx) % len(DEFORM_MODES)]

    state.w_env.image = state.hdri_images[str(hdri_entry["id"])]
    state.w_map.inputs["Rotation"].default_value = (0.0, 0.0, rng.uniform(0.0, 2.0 * math.pi))
    state.w_bg.inputs["Strength"].default_value = rng.uniform(0.35, 0.72)

    desk_mat, mp_node, hsv_node = state.desk_materials[str(surf_entry["id"])]
    mp_node.inputs["Scale"].default_value = (rng.uniform(1.5, 3.6), rng.uniform(1.5, 3.6), 1.0)
    mp_node.inputs["Rotation"].default_value = (0.0, 0.0, rng.uniform(0.0, 2.0 * math.pi))
    h_jit, s_jit, v_jit = rng.uniform(0.0, 1.0), rng.uniform(0.0, 1.0), rng.uniform(0.0, 1.0)
    if is_white_neg:
        hsv_node.inputs["Hue"].default_value = 0.48 + 0.04 * h_jit
        hsv_node.inputs["Saturation"].default_value = 0.70 + 0.35 * s_jit
        hsv_node.inputs["Value"].default_value = 0.94 + 0.12 * v_jit
    else:
        hsv_node.inputs["Hue"].default_value = 0.42 + 0.16 * h_jit
        hsv_node.inputs["Saturation"].default_value = 0.75 + 0.50 * s_jit
        hsv_node.inputs["Value"].default_value = 0.75 + 0.50 * v_jit
    if state.desk.data.materials:
        state.desk.data.materials[0] = desk_mat
    else:
        state.desk.data.materials.append(desk_mat)

    geom = synthesize_deformed_grid(deform_mode, rng, physics_level=physics_level)
    verts_flat = np.transpose(geom["w_3d"], (1, 2, 0)).reshape(-1).astype(np.float32)
    state.paper_mesh.vertices.foreach_set("co", verts_flat)
    state.paper_mesh.update()

    state.ptex.image = state.get_doc_image(doc_entry["png_relpath"])
    if physics_level == "full" and rng.random() < 0.45:
        back_entry = rng.choice(pools.val_docs if is_val else pools.train_docs)
        state.back_tex.image = state.get_doc_image(back_entry["png_relpath"])
        state.bleed_mix.inputs["Factor"].default_value = rng.uniform(0.04, 0.10)
    else:
        state.back_tex.image = state.white_dummy_img
        state.bleed_mix.inputs["Factor"].default_value = 0.0

    is_glossy = (doc_entry.get("template") == "specimen_id_mrz") or (rng.random() < 0.25)
    state.pbsdf.inputs["Roughness"].default_value = (
        rng.uniform(0.08, 0.22) if is_glossy else rng.uniform(0.55, 0.85)
    )
    state.pbsdf.inputs["Specular IOR Level"].default_value = 0.65 if is_glossy else 0.35

    _apply_hand_and_key_light(state, geom, rng)

    meta = ShardMetadata(
        scene_idx=scene_idx,
        split=split,
        is_white_negative=bool(is_white_neg),
        det_j_min=0.0,
        doc_idx=int(doc_entry["doc_idx"]),
        deform_mode=deform_mode,
        hdri_id=str(hdri_entry["id"]),
        surface_id=str(surf_entry["id"]),
    )
    return geom, meta


def apply_camera_and_optics(
    state: PersistentSceneState,
    geom: dict[str, Any],
    rng: random.Random,
    scene_idx: int,
    physics_level: str,
) -> dict[str, Any]:
    bpy, euler_cls, matrix_cls, _ = require_blender()
    scene = bpy.context.scene
    state.cam_obj.animation_data_clear()
    lens_mm = rng.uniform(24.0, 38.0)
    state.cam_data.lens = lens_mm
    pmat = perspective_matrix_blender(lens_mm)

    pose = sample_camera_pose_and_labels(
        geom["w_3d"], geom["c_crease"], rng, pmat=pmat, scene_idx=scene_idx
    )
    final_loc = pose["loc"]
    final_rot = pose["rot_mat"]
    state.cam_obj.location = (float(final_loc[0]), float(final_loc[1]), float(final_loc[2]))
    state.cam_obj.rotation_euler = matrix_cls(final_rot.tolist()).to_euler("XYZ")
    bpy.context.view_layer.update()

    if physics_level == "full":
        cam_dist_cur = float(np.linalg.norm(final_loc))
        state.cam_data.dof.use_dof = rng.random() < 0.70
        state.cam_data.dof.focus_distance = cam_dist_cur
        state.cam_data.dof.aperture_fstop = rng.uniform(1.78, 2.8)
        use_blur = rng.random() < 0.45
        scene.render.use_motion_blur = use_blur
        scene.render.motion_blur_shutter = 0.02
        if use_blur:
            base_eul = state.cam_obj.rotation_euler.copy()
            state.cam_obj.keyframe_insert(data_path="rotation_euler", frame=1)
            state.cam_obj.rotation_euler = euler_cls(
                (
                    base_eul.x + rng.uniform(-0.0014, 0.0014),
                    base_eul.y + rng.uniform(-0.0014, 0.0014),
                    base_eul.z,
                ),
                "XYZ",
            )
            state.cam_obj.keyframe_insert(data_path="rotation_euler", frame=2)
            state.cam_obj.rotation_euler = base_eul
    else:
        state.cam_data.dof.use_dof = False
        scene.render.use_motion_blur = False
    return pose
