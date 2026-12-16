# SPDX-License-Identifier: MPL-2.0
"""4K CC0-1.0 PBR shader graph builders for the Macrodoc K1 Putty CRT keycap."""

from __future__ import annotations

from dataclasses import dataclass
from pathlib import Path

import bpy


@dataclass(frozen=True)
class DarkFasciaSpec:
    name: str
    base_rgb: tuple[float, float, float] = (0.011, 0.014, 0.018)
    rough_min: float = 0.22
    rough_max: float = 0.38
    bump_strength: float = 0.16


def new_material_tree(name: str) -> tuple[bpy._BlenderProxy, bpy._BlenderProxy, bpy._BlenderProxy]:
    mat = bpy.data.materials.new(name)
    mat.use_nodes = True
    nt = mat.node_tree
    nt.nodes.clear()
    out = nt.nodes.new("ShaderNodeOutputMaterial")
    return mat, nt, out


def _load_img(path: Path, colorspace: str = "Non-Color") -> bpy._BlenderProxy:
    if not path.is_file():
        raise FileNotFoundError(f"Missing required CC0 icon texture: {path}")
    img = bpy.data.images.load(str(path), check_existing=True)
    img.colorspace_settings.name = colorspace
    return img


def _add_box_image(
    nt: bpy._BlenderProxy, path: Path, vector_out: bpy._BlenderProxy, blend: float = 0.25
) -> bpy._BlenderProxy:
    node = nt.nodes.new("ShaderNodeTexImage")
    node.image = _load_img(path, "Non-Color")
    node.projection = "BOX"
    node.projection_blend = blend
    nt.links.new(vector_out, node.inputs["Vector"])
    return node


def _add_map_range(
    nt: bpy._BlenderProxy,
    src_out: bpy._BlenderProxy,
    from_range: tuple[float, float],
    to_range: tuple[float, float],
) -> bpy._BlenderProxy:
    node = nt.nodes.new("ShaderNodeMapRange")
    node.inputs["From Min"].default_value = from_range[0]
    node.inputs["From Max"].default_value = from_range[1]
    node.inputs["To Min"].default_value = to_range[0]
    node.inputs["To Max"].default_value = to_range[1]
    nt.links.new(src_out, node.inputs["Value"])
    return node


def _add_object_mapping(
    nt: bpy._BlenderProxy, tc: bpy._BlenderProxy, scale: float
) -> bpy._BlenderProxy:
    mapping = nt.nodes.new("ShaderNodeMapping")
    mapping.inputs["Scale"].default_value = (scale, scale, scale)
    nt.links.new(tc.outputs["Object"], mapping.inputs["Vector"])
    return mapping


def make_pbt_putty_4k_pbr(pbr_dir: Path) -> bpy._BlenderProxy:
    mat, nt, out = new_material_tree("Mat_PBT_Putty_4K")
    bsdf = nt.nodes.new("ShaderNodeBsdfPrincipled")
    putty_col = (0.87, 0.81, 0.69, 1.0)
    bsdf.inputs["IOR"].default_value = 1.49
    bsdf.inputs["Specular IOR Level"].default_value = 0.54
    bsdf.inputs["Subsurface Weight"].default_value = 0.04
    bsdf.inputs["Subsurface Scale"].default_value = 0.35
    bsdf.inputs["Subsurface Radius"].default_value = (0.90, 0.65, 0.40)
    bsdf.inputs["Coat Weight"].default_value = 0.14
    bsdf.inputs["Coat Roughness"].default_value = 0.22
    bsdf.inputs["Coat IOR"].default_value = 1.49

    tc = nt.nodes.new("ShaderNodeTexCoord")
    mapping = _add_object_mapping(nt, tc, 0.095)
    map_imp = _add_object_mapping(nt, tc, 0.065)

    p13_dir = pbr_dir / "Plastic013A"
    tex_disp = _add_box_image(
        nt, p13_dir / "Plastic013A_4K-PNG_Displacement.png", mapping.outputs["Vector"]
    )
    tex_rough = _add_box_image(
        nt, p13_dir / "Plastic013A_4K-PNG_Roughness.png", mapping.outputs["Vector"]
    )
    tex_imp = _add_box_image(
        nt,
        pbr_dir / "SurfaceImperfections002" / "SurfaceImperfections002_4K-PNG_Opacity.png",
        map_imp.outputs["Vector"],
        blend=0.35,
    )

    r_map = _add_map_range(nt, tex_rough.outputs["Color"], (0.28, 0.50), (0.24, 0.50))
    imp_map = _add_map_range(nt, tex_imp.outputs["Color"], (0.0, 1.0), (-0.03, 0.03))
    r_add = nt.nodes.new("ShaderNodeMath")
    r_add.operation = "ADD"
    r_add.use_clamp = True
    nt.links.new(r_map.outputs["Result"], r_add.inputs[0])
    nt.links.new(imp_map.outputs["Result"], r_add.inputs[1])
    nt.links.new(r_add.outputs["Value"], bsdf.inputs["Roughness"])

    bump = nt.nodes.new("ShaderNodeBump")
    bump.inputs["Strength"].default_value = 0.32
    bump.inputs["Distance"].default_value = 0.052
    nt.links.new(tex_disp.outputs["Color"], bump.inputs["Height"])
    nt.links.new(bump.outputs["Normal"], bsdf.inputs["Normal"])

    ao = nt.nodes.new("ShaderNodeAmbientOcclusion")
    ao.samples = 16
    ao.inputs["Distance"].default_value = 1.5
    ao_mix = nt.nodes.new("ShaderNodeMix")
    ao_mix.data_type = "RGBA"
    ao_mix.blend_type = "MULTIPLY"
    ao_mix.inputs[0].default_value = 0.38
    ao_mix.inputs[6].default_value = putty_col
    nt.links.new(ao.outputs["AO"], ao_mix.inputs[7])
    nt.links.new(ao_mix.outputs[2], bsdf.inputs["Base Color"])

    nt.links.new(bsdf.outputs["BSDF"], out.inputs["Surface"])
    return mat


def make_dark_fascia_4k_pbr(pbr_dir: Path, spec: DarkFasciaSpec) -> bpy._BlenderProxy:
    mat, nt, out = new_material_tree(spec.name)
    bsdf = nt.nodes.new("ShaderNodeBsdfPrincipled")
    bsdf.inputs["Base Color"].default_value = (*spec.base_rgb, 1.0)
    bsdf.inputs["IOR"].default_value = 1.50
    bsdf.inputs["Specular IOR Level"].default_value = 0.56

    tc = nt.nodes.new("ShaderNodeTexCoord")
    mapping = _add_object_mapping(nt, tc, 0.14)
    p12_dir = pbr_dir / "Plastic012A"
    tex_disp = _add_box_image(
        nt, p12_dir / "Plastic012A_4K-PNG_Displacement.png", mapping.outputs["Vector"]
    )
    tex_rough = _add_box_image(
        nt, p12_dir / "Plastic012A_4K-PNG_Roughness.png", mapping.outputs["Vector"]
    )

    r_map = _add_map_range(
        nt, tex_rough.outputs["Color"], (0.25, 0.55), (spec.rough_min, spec.rough_max)
    )
    nt.links.new(r_map.outputs["Result"], bsdf.inputs["Roughness"])

    bump = nt.nodes.new("ShaderNodeBump")
    bump.inputs["Strength"].default_value = spec.bump_strength
    bump.inputs["Distance"].default_value = 0.024
    nt.links.new(tex_disp.outputs["Color"], bump.inputs["Height"])
    nt.links.new(bump.outputs["Normal"], bsdf.inputs["Normal"])
    nt.links.new(bsdf.outputs["BSDF"], out.inputs["Surface"])
    return mat


def make_rubber_gasket_4k_pbr(pbr_dir: Path) -> bpy._BlenderProxy:
    mat, nt, out = new_material_tree("Mat_Rubber_Gasket_4K")
    bsdf = nt.nodes.new("ShaderNodeBsdfPrincipled")
    bsdf.inputs["Base Color"].default_value = (0.005, 0.006, 0.007, 1.0)
    bsdf.inputs["IOR"].default_value = 1.51
    bsdf.inputs["Specular IOR Level"].default_value = 0.30

    tc = nt.nodes.new("ShaderNodeTexCoord")
    mapping = _add_object_mapping(nt, tc, 0.22)
    r_dir = pbr_dir / "Rubber004"
    tex_disp = _add_box_image(
        nt, r_dir / "Rubber004_4K-PNG_Displacement.png", mapping.outputs["Vector"]
    )
    tex_rough = _add_box_image(
        nt, r_dir / "Rubber004_4K-PNG_Roughness.png", mapping.outputs["Vector"]
    )

    r_map = _add_map_range(nt, tex_rough.outputs["Color"], (0.1, 0.9), (0.65, 0.85))
    nt.links.new(r_map.outputs["Result"], bsdf.inputs["Roughness"])

    bump = nt.nodes.new("ShaderNodeBump")
    bump.inputs["Strength"].default_value = 0.16
    bump.inputs["Distance"].default_value = 0.02
    nt.links.new(tex_disp.outputs["Color"], bump.inputs["Height"])
    nt.links.new(bump.outputs["Normal"], bsdf.inputs["Normal"])
    nt.links.new(bsdf.outputs["BSDF"], out.inputs["Surface"])
    return mat


def make_optical_crt_glass_material(pbr_dir: Path) -> bpy._BlenderProxy:
    mat, nt, out = new_material_tree("Mat_Optical_CRT_Glass")
    glass = nt.nodes.new("ShaderNodeBsdfPrincipled")
    glass.inputs["Base Color"].default_value = (0.95, 0.99, 1.0, 1.0)
    glass.inputs["IOR"].default_value = 1.52
    glass.inputs["Transmission Weight"].default_value = 1.0
    glass.inputs["Specular IOR Level"].default_value = 0.44
    glass.inputs["Coat Weight"].default_value = 0.38
    glass.inputs["Coat Roughness"].default_value = 0.022

    tc = nt.nodes.new("ShaderNodeTexCoord")
    mapping = _add_object_mapping(nt, tc, 0.12)
    tex_imp = _add_box_image(
        nt,
        pbr_dir / "SurfaceImperfections002" / "SurfaceImperfections002_4K-PNG_Opacity.png",
        mapping.outputs["Vector"],
        blend=0.0,
    )
    r_map = _add_map_range(nt, tex_imp.outputs["Color"], (0.0, 1.0), (0.010, 0.028))
    nt.links.new(r_map.outputs["Result"], glass.inputs["Roughness"])

    lp = nt.nodes.new("ShaderNodeLightPath")
    transp = nt.nodes.new("ShaderNodeBsdfTransparent")
    transp.inputs["Color"].default_value = (0.96, 0.99, 1.0, 1.0)
    mix_sh = nt.nodes.new("ShaderNodeMixShader")
    nt.links.new(lp.outputs["Is Shadow Ray"], mix_sh.inputs["Fac"])
    nt.links.new(glass.outputs["BSDF"], mix_sh.inputs[1])
    nt.links.new(transp.outputs["BSDF"], mix_sh.inputs[2])
    nt.links.new(mix_sh.outputs["Shader"], out.inputs["Surface"])

    vol_abs = nt.nodes.new("ShaderNodeVolumeAbsorption")
    vol_abs.inputs["Color"].default_value = (0.76, 0.89, 0.92, 1.0)
    vol_abs.inputs["Density"].default_value = 0.14
    nt.links.new(vol_abs.outputs["Volume"], out.inputs["Volume"])
    return mat


def make_crt_phosphor_material(tex_path: Path) -> bpy._BlenderProxy:
    mat, nt, out = new_material_tree("Mat_CRT_Phosphor")
    tex = nt.nodes.new("ShaderNodeTexImage")
    tex.image = _load_img(tex_path, "sRGB")
    tex.extension = "EXTEND"

    lp = nt.nodes.new("ShaderNodeLightPath")
    mix_str = nt.nodes.new("ShaderNodeMix")
    mix_str.data_type = "FLOAT"
    mix_str.inputs[2].default_value = 4.50
    mix_str.inputs[3].default_value = 1.42
    nt.links.new(lp.outputs["Is Camera Ray"], mix_str.inputs[0])

    emis = nt.nodes.new("ShaderNodeEmission")
    nt.links.new(tex.outputs["Color"], emis.inputs["Color"])
    nt.links.new(mix_str.outputs[0], emis.inputs["Strength"])

    bsdf = nt.nodes.new("ShaderNodeBsdfPrincipled")
    bsdf.inputs["Base Color"].default_value = (0.002, 0.006, 0.009, 1.0)
    bsdf.inputs["Roughness"].default_value = 0.84
    bsdf.inputs["Specular IOR Level"].default_value = 0.04

    add = nt.nodes.new("ShaderNodeAddShader")
    nt.links.new(bsdf.outputs["BSDF"], add.inputs[0])
    nt.links.new(emis.outputs["Emission"], add.inputs[1])
    nt.links.new(add.outputs["Shader"], out.inputs["Surface"])
    return mat


def make_parabolic_reflector_material() -> bpy._BlenderProxy:
    mat, nt, out = new_material_tree("Mat_LED_Reflector_Alu")
    bsdf = nt.nodes.new("ShaderNodeBsdfPrincipled")
    bsdf.inputs["Base Color"].default_value = (0.84, 0.92, 0.87, 1.0)
    bsdf.inputs["Metallic"].default_value = 0.96
    bsdf.inputs["Roughness"].default_value = 0.22
    nt.links.new(bsdf.outputs["BSDF"], out.inputs["Surface"])
    return mat


def make_smd_led_die_material() -> bpy._BlenderProxy:
    mat, nt, out = new_material_tree("Mat_SMD_Emerald_Die")
    emis = nt.nodes.new("ShaderNodeEmission")
    emis.inputs["Color"].default_value = (0.002, 1.0, 0.34, 1.0)
    emis.inputs["Strength"].default_value = 6.8
    nt.links.new(emis.outputs["Emission"], out.inputs["Surface"])
    return mat


def make_frosted_pmma_jewel_material() -> bpy._BlenderProxy:
    mat, nt, out = new_material_tree("Mat_Frosted_PMMA_Jewel")
    bsdf = nt.nodes.new("ShaderNodeBsdfPrincipled")
    bsdf.inputs["Base Color"].default_value = (0.18, 0.96, 0.44, 1.0)
    bsdf.inputs["IOR"].default_value = 1.49
    bsdf.inputs["Transmission Weight"].default_value = 0.90
    bsdf.inputs["Roughness"].default_value = 0.24
    bsdf.inputs["Subsurface Weight"].default_value = 0.22
    bsdf.inputs["Subsurface Scale"].default_value = 0.26
    bsdf.inputs["Subsurface Radius"].default_value = (0.08, 0.95, 0.34)
    bsdf.inputs["Coat Weight"].default_value = 1.0
    bsdf.inputs["Coat Roughness"].default_value = 0.025
    bsdf.inputs["Coat IOR"].default_value = 1.49

    tc = nt.nodes.new("ShaderNodeTexCoord")
    sep = nt.nodes.new("ShaderNodeSeparateXYZ")
    nt.links.new(tc.outputs["Object"], sep.inputs["Vector"])
    abs_x = nt.nodes.new("ShaderNodeMath")
    abs_x.operation = "ABSOLUTE"
    nt.links.new(sep.outputs["X"], abs_x.inputs[0])

    falloff = _add_map_range(nt, abs_x.outputs["Value"], (0.10, 1.28), (0.20, 0.03))
    falloff.interpolation_type = "SMOOTHSTEP"
    bsdf.inputs["Emission Color"].default_value = (0.005, 1.0, 0.34, 1.0)
    nt.links.new(falloff.outputs["Result"], bsdf.inputs["Emission Strength"])
    nt.links.new(bsdf.outputs["BSDF"], out.inputs["Surface"])

    vol = nt.nodes.new("ShaderNodeVolumeAbsorption")
    vol.inputs["Color"].default_value = (0.05, 0.92, 0.36, 1.0)
    vol.inputs["Density"].default_value = 2.5
    nt.links.new(vol.outputs["Volume"], out.inputs["Volume"])
    return mat
