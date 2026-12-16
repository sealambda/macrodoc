#!/usr/bin/env python3
# SPDX-License-Identifier: MPL-2.0
"""Macrodoc K1 Putty CRT Window Keycap Cycles Metal 4K PBR renderer.

Generates the 2048x2048 master render in Blender 4.5 Cycles (Apple Silicon Metal GPU)
using an all-quad zero-boolean dual-aperture SA/MT3 keycap mesh, 4K CC0-1.0 ambientCG
PBR textures, Poly Haven 4K EXR studio lighting, a solid curved optical CRT glass dome,
and a 5-part backlit emerald PMMA jewel LED.
"""

from __future__ import annotations

import math
import sys
from dataclasses import dataclass
from pathlib import Path

import bmesh
import bpy
from mathutils import Vector

from macrodoc_dev.icon.keycap_geometry import (
    CRT_CY,
    LED_CY,
    DomeSpec,
    FrameSpec,
    build_all_quad_dual_aperture_keycap,
    build_beveled_frame,
    build_curved_crt_phosphor,
    build_physical_led_module,
    build_solid_curved_crt_glass,
)
from macrodoc_dev.icon.keycap_materials import (
    DarkFasciaSpec,
    make_crt_phosphor_material,
    make_dark_fascia_4k_pbr,
    make_frosted_pmma_jewel_material,
    make_optical_crt_glass_material,
    make_parabolic_reflector_material,
    make_pbt_putty_4k_pbr,
    make_rubber_gasket_4k_pbr,
    make_smd_led_die_material,
    new_material_tree,
)


@dataclass(frozen=True)
class RenderConfig:
    crt_tex_path: Path
    assets_dir: Path
    out_path: Path
    samples: int = 512
    resolution: int = 2048

    @property
    def pbr_dir(self) -> Path:
        return self.assets_dir / "pbr"

    @property
    def hdri_path(self) -> Path:
        return self.assets_dir / "hdri" / "studio_small_09_4k.exr"


@dataclass(frozen=True)
class SoftboxSpec:
    name: str
    loc: tuple[float, float, float]
    target: tuple[float, float, float]
    sx: float
    sy: float
    strength: float
    color: tuple[float, float, float] = (1.0, 0.99, 0.97)
    grad_type: str = "SPHERICAL"
    visible_glossy: bool = True


def parse_config(argv: list[str]) -> RenderConfig:
    args = argv[argv.index("--") + 1 :] if "--" in argv else argv[1:]
    if len(args) < 3 or len(args) > 5:
        raise SystemExit(
            "Usage: blender -b -P render_keycap_aaa.py -- "
            "<crt_tex.png> <assets_dir> <out.png> [samples=512] [res=2048]"
        )
    return RenderConfig(
        crt_tex_path=Path(args[0]),
        assets_dir=Path(args[1]),
        out_path=Path(args[2]),
        samples=int(args[3]) if len(args) > 3 else 512,
        resolution=int(args[4]) if len(args) > 4 else 2048,
    )


def configure_cycles_scene(cfg: RenderConfig) -> bpy._BlenderProxy:
    bpy.ops.wm.read_factory_settings(use_empty=True)
    scene = bpy.context.scene
    scene.render.engine = "CYCLES"
    prefs = bpy.context.preferences.addons["cycles"].preferences
    try:
        prefs.compute_device_type = "METAL"
        prefs.get_devices()
        metal_devs = [dev for dev in prefs.devices if dev.type == "METAL"]
        if metal_devs:
            for dev in prefs.devices:
                dev.use = dev.type == "METAL"
            scene.cycles.device = "GPU"
        else:
            scene.cycles.device = "CPU"
    except (RuntimeError, AttributeError, KeyError, TypeError) as exc:
        print(f"Metal fallback to CPU: {exc}")
        scene.cycles.device = "CPU"

    print(
        f"Cycles AAA v2 device={scene.cycles.device}, "
        f"samples={cfg.samples}, res={cfg.resolution}x{cfg.resolution}"
    )

    scene.cycles.samples = cfg.samples
    scene.cycles.use_adaptive_sampling = True
    scene.cycles.adaptive_threshold = 0.004
    scene.cycles.use_denoising = True
    scene.cycles.denoiser = "OPENIMAGEDENOISE"
    scene.cycles.denoising_input_passes = "RGB_ALBEDO_NORMAL"
    scene.cycles.max_bounces = 16
    scene.cycles.diffuse_bounces = 6
    scene.cycles.glossy_bounces = 8
    scene.cycles.transmission_bounces = 16
    scene.cycles.transparent_max_bounces = 16
    scene.cycles.volume_bounces = 2
    scene.cycles.caustics_reflective = True
    scene.cycles.caustics_refractive = True
    scene.cycles.blur_glossy = 0.35
    scene.cycles.sample_clamp_direct = 20.0
    scene.cycles.sample_clamp_indirect = 10.0
    scene.cycles.pixel_filter_type = "BLACKMAN_HARRIS"
    scene.cycles.filter_width = 1.20

    scene.render.resolution_x = cfg.resolution
    scene.render.resolution_y = cfg.resolution
    scene.render.resolution_percentage = 100
    scene.render.image_settings.file_format = "PNG"
    scene.render.image_settings.color_mode = "RGB"
    scene.render.image_settings.color_depth = "8"

    scene.view_settings.view_transform = "AgX"
    try:
        scene.view_settings.look = "AgX - High Contrast"
    except (TypeError, ValueError):
        scene.view_settings.look = "None"
    scene.view_settings.exposure = 0.28
    scene.view_settings.gamma = 1.0
    return scene


# =================================================================================================
# STUDIO WORLD, LIGHTING, COMPOSITOR, CAMERA
# =================================================================================================


def setup_world_hdri(scene: bpy._BlenderProxy, hdri_path: Path) -> None:
    if not hdri_path.is_file():
        raise FileNotFoundError(f"Missing required CC0 studio HDRI: {hdri_path}")
    world = bpy.data.worlds.new("StudioWorld4K")
    scene.world = world
    world.use_nodes = True
    world_tree = world.node_tree
    world_tree.nodes.clear()
    w_out = world_tree.nodes.new("ShaderNodeOutputWorld")
    w_bg = world_tree.nodes.new("ShaderNodeBackground")
    w_bg.inputs["Strength"].default_value = 0.12
    w_env = world_tree.nodes.new("ShaderNodeTexEnvironment")
    w_env.image = bpy.data.images.load(str(hdri_path))
    w_map = world_tree.nodes.new("ShaderNodeMapping")
    w_map.inputs["Rotation"].default_value = (0.0, 0.0, math.radians(38.0))
    w_tc = world_tree.nodes.new("ShaderNodeTexCoord")
    world_tree.links.new(w_tc.outputs["Generated"], w_map.inputs["Vector"])
    world_tree.links.new(w_map.outputs["Vector"], w_env.inputs["Vector"])
    world_tree.links.new(w_env.outputs["Color"], w_bg.inputs["Color"])
    world_tree.links.new(w_bg.outputs["Background"], w_out.inputs["Surface"])


def add_gradient_softbox(spec: SoftboxSpec) -> bpy._BlenderProxy:
    mesh = bpy.data.meshes.new(spec.name + "Mesh")
    obj = bpy.data.objects.new(spec.name, mesh)
    bpy.context.collection.objects.link(obj)
    bm = bmesh.new()
    verts = (
        bm.verts.new((-spec.sx / 2, -spec.sy / 2, 0)),
        bm.verts.new((spec.sx / 2, -spec.sy / 2, 0)),
        bm.verts.new((spec.sx / 2, spec.sy / 2, 0)),
        bm.verts.new((-spec.sx / 2, spec.sy / 2, 0)),
    )
    face = bm.faces.new(verts)
    uv_layer = bm.loops.layers.uv.new("UVMap")
    for loop, uv in zip(face.loops, ((0.0, 0.0), (1.0, 0.0), (1.0, 1.0), (0.0, 1.0)), strict=True):
        loop[uv_layer].uv = uv
    bm.to_mesh(mesh)
    bm.free()

    obj.location = Vector(spec.loc)
    obj.rotation_euler = (
        (Vector(spec.target) - Vector(spec.loc)).to_track_quat("-Z", "Y").to_euler()
    )
    obj.visible_camera = False
    obj.visible_glossy = spec.visible_glossy
    obj.visible_transmission = spec.visible_glossy

    mat, nt, out = new_material_tree(spec.name + "Mat")
    emis = nt.nodes.new("ShaderNodeEmission")
    tc = nt.nodes.new("ShaderNodeTexCoord")
    mp = nt.nodes.new("ShaderNodeMapping")
    if spec.grad_type == "SPHERICAL":
        mp.inputs["Location"].default_value = (-1.0, -1.0, 0.0)
        mp.inputs["Scale"].default_value = (2.0, 2.0, 1.0)
    else:
        mp.inputs["Location"].default_value = (0.0, 0.0, 0.0)
        mp.inputs["Scale"].default_value = (1.0, 1.0, 1.0)

    grad = nt.nodes.new("ShaderNodeTexGradient")
    grad.gradient_type = "QUADRATIC_SPHERE" if spec.grad_type == "SPHERICAL" else "LINEAR"
    ramp = nt.nodes.new("ShaderNodeValToRGB")
    ramp.color_ramp.interpolation = "B_SPLINE"
    ramp.color_ramp.elements[0].position = 0.0
    ramp.color_ramp.elements[0].color = (0.0, 0.0, 0.0, 1.0)
    ramp.color_ramp.elements[1].position = 1.0
    ramp.color_ramp.elements[1].color = (*spec.color, 1.0)

    nt.links.new(tc.outputs["UV"], mp.inputs["Vector"])
    nt.links.new(mp.outputs["Vector"], grad.inputs["Vector"])
    nt.links.new(grad.outputs["Fac"], ramp.inputs["Fac"])
    nt.links.new(ramp.outputs["Color"], emis.inputs["Color"])
    emis.inputs["Strength"].default_value = spec.strength
    nt.links.new(emis.outputs["Emission"], out.inputs["Surface"])
    obj.data.materials.append(mat)
    return obj


def add_neg_fill_flag(
    name: str,
    loc: tuple[float, float, float],
    target: tuple[float, float, float],
    sx: float,
    sy: float,
) -> bpy._BlenderProxy:
    mesh = bpy.data.meshes.new(name + "Mesh")
    obj = bpy.data.objects.new(name, mesh)
    bpy.context.collection.objects.link(obj)
    bm = bmesh.new()
    bm.faces.new(
        (
            bm.verts.new((-sx / 2, -sy / 2, 0)),
            bm.verts.new((sx / 2, -sy / 2, 0)),
            bm.verts.new((sx / 2, sy / 2, 0)),
            bm.verts.new((-sx / 2, sy / 2, 0)),
        )
    )
    bm.to_mesh(mesh)
    bm.free()
    obj.location = Vector(loc)
    obj.rotation_euler = (Vector(target) - Vector(loc)).to_track_quat("-Z", "Y").to_euler()
    obj.visible_camera = False
    mat = bpy.data.materials.new(name + "Mat")
    mat.use_nodes = True
    bsdf = mat.node_tree.nodes.get("Principled BSDF")
    bsdf.inputs["Base Color"].default_value = (0.003, 0.003, 0.003, 1.0)
    bsdf.inputs["Roughness"].default_value = 0.98
    obj.data.materials.append(mat)
    return obj


def setup_studio_lighting() -> None:
    softboxes = (
        SoftboxSpec(
            name="KeySilkSoftbox",
            loc=(-26.0, 34.0, 32.0),
            target=(0.0, 1.5, 9.8),
            sx=30.0,
            sy=24.0,
            strength=23.5,
            color=(1.0, 0.985, 0.955),
        ),
        SoftboxSpec(
            name="TopRimSilkStrip",
            loc=(-3.0, 42.0, 20.5),
            target=(0.0, 2.0, 10.5),
            sx=40.0,
            sy=5.5,
            strength=25.0,
            color=(0.98, 0.995, 1.0),
        ),
        SoftboxSpec(
            name="GlassMeniscusCard",
            loc=(-22.5, 25.5, 42.5),
            target=(-2.4, 2.7, 10.4),
            sx=11.0,
            sy=3.6,
            strength=8.2,
            color=(0.97, 0.99, 1.0),
        ),
        SoftboxSpec(
            name="WarmBounceFill",
            loc=(10.0, -34.0, 14.0),
            target=(0.0, -3.5, 4.5),
            sx=32.0,
            sy=16.0,
            strength=1.10,
            color=(1.0, 0.93, 0.82),
            visible_glossy=False,
        ),
    )
    for box in softboxes:
        add_gradient_softbox(box)
    add_neg_fill_flag("NegFillRight", (26.0, -4.0, 13.0), (0.0, 0.0, 6.0), 42.0, 34.0)
    add_neg_fill_flag("NegFillFront", (0.0, -34.0, 9.0), (0.0, 0.0, 5.0), 48.0, 26.0)


def setup_compositor_and_camera(scene: bpy._BlenderProxy) -> None:
    scene.use_nodes = True
    cnt = scene.node_tree
    cnt.nodes.clear()
    rl = cnt.nodes.new("CompositorNodeRLayers")
    glare = cnt.nodes.new("CompositorNodeGlare")
    glare.glare_type = "FOG_GLOW"
    glare.quality = "HIGH"
    glare.inputs["Threshold"].default_value = 1.40
    glare.inputs["Smoothness"].default_value = 0.28
    glare.inputs["Strength"].default_value = 0.24
    glare.inputs["Size"].default_value = 0.65
    comp = cnt.nodes.new("CompositorNodeComposite")
    cnt.links.new(rl.outputs["Image"], glare.inputs["Image"])
    cnt.links.new(glare.outputs["Image"], comp.inputs["Image"])

    cam_data = bpy.data.cameras.new("HasselbladMacroCam")
    cam_data.type = "PERSP"
    cam_data.lens = 150.0
    cam_data.sensor_width = 36.0
    cam_data.dof.use_dof = False
    cam_obj = bpy.data.objects.new("HasselbladMacroCam", cam_data)
    bpy.context.collection.objects.link(cam_obj)
    cam_obj.location = Vector((0.0, -3.2, 79.0))
    cam_dir = Vector((0.0, 0.05, 11.2)) - cam_obj.location
    cam_obj.rotation_euler = cam_dir.to_track_quat("-Z", "Y").to_euler()
    scene.camera = cam_obj


def build_scene_and_render(cfg: RenderConfig) -> None:
    scene = configure_cycles_scene(cfg)

    keycap = build_all_quad_dual_aperture_keycap()
    crt_bezel = build_beveled_frame(
        FrameSpec(
            name="CrtSubBezel",
            cx=0.0,
            cy=CRT_CY,
            z_base=8.70,
            z_lip=11.30,
            outer_hx=4.06,
            outer_hy=3.14,
            outer_r=0.60,
            inner_hx=3.32,
            inner_hy=2.56,
            inner_r=0.36,
            inner_drop=1.35,
            step_mid=True,
            segs=24,
            conform_dish=True,
        )
    )
    crt_gasket = build_beveled_frame(
        FrameSpec(
            name="CrtRubberGasket",
            cx=0.0,
            cy=CRT_CY,
            z_base=8.85,
            z_lip=10.54,
            outer_hx=3.44,
            outer_hy=2.66,
            outer_r=0.40,
            inner_hx=3.16,
            inner_hy=2.42,
            inner_r=0.32,
            inner_drop=0.40,
            step_mid=False,
            segs=24,
        )
    )
    crt_glass = build_solid_curved_crt_glass(
        DomeSpec(cx=0.0, cy=CRT_CY, z_edge=10.18, hx=3.36, hy=2.58, bulge=0.40, thickness=0.46)
    )
    crt_phosphor = build_curved_crt_phosphor(
        DomeSpec(cx=0.0, cy=CRT_CY, z_edge=9.28, hx=3.32, hy=2.54, bulge=0.32, nx=36, ny=30)
    )
    led_bezel, led_refl, led_die, led_lens = build_physical_led_module(0.0, LED_CY)

    keycap.data.materials.append(make_pbt_putty_4k_pbr(cfg.pbr_dir))
    crt_bezel.data.materials.append(
        make_dark_fascia_4k_pbr(
            cfg.pbr_dir, DarkFasciaSpec("Mat_CRT_Bezel_4K", (0.010, 0.014, 0.018), 0.22, 0.38, 0.16)
        )
    )
    crt_gasket.data.materials.append(make_rubber_gasket_4k_pbr(cfg.pbr_dir))
    crt_glass.data.materials.append(make_optical_crt_glass_material(cfg.pbr_dir))
    crt_phosphor.data.materials.append(make_crt_phosphor_material(cfg.crt_tex_path))
    led_bezel.data.materials.append(
        make_dark_fascia_4k_pbr(
            cfg.pbr_dir, DarkFasciaSpec("Mat_LED_Bezel_4K", (0.004, 0.006, 0.007), 0.28, 0.44, 0.12)
        )
    )
    led_refl.data.materials.append(make_parabolic_reflector_material())
    led_die.data.materials.append(make_smd_led_die_material())
    led_lens.data.materials.append(make_frosted_pmma_jewel_material())

    setup_world_hdri(scene, cfg.hdri_path)
    setup_studio_lighting()
    setup_compositor_and_camera(scene)

    cfg.out_path.parent.mkdir(parents=True, exist_ok=True)
    scene.render.filepath = str(cfg.out_path)
    bpy.ops.render.render(write_still=True)
    print(f"Saved AAA v2 Cycles render to {cfg.out_path}")


def main() -> None:
    build_scene_and_render(parse_config(sys.argv))


if __name__ == "__main__":
    main()
