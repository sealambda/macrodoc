# SPDX-License-Identifier: MPL-2.0
"""Analytical all-quad geometry builders for the Macrodoc K1 Putty CRT keycap.

Constructs the SA Row 3 / MT3 keycap body with dual rounded apertures, beveled
sub-bezel and rubber gasket frames, curved optical CRT glass meniscus and
phosphor dome, and the 5-part backlit emerald PMMA jewel LED module.
"""

from __future__ import annotations

import math
from dataclasses import dataclass

import bmesh
import bpy
from mathutils import Vector

# =================================================================================================
# GEOMETRY CONSTANTS — Caliper-matched SA Row 3 / MT3 profile + dual rounded apertures (mm)
# =================================================================================================

H_TOP = 5.85
R_CORNER_TOP = 1.55
Z_CREST = 12.23
DISH_R = 38.0  # Deep SA / MT3 spherical finger scoop (~0.92 mm deep)

CRT_X0, CRT_X1 = -4.08, 4.08
CRT_Y0, CRT_Y1 = -1.96, 4.36
CRT_CY = 0.5 * (CRT_Y0 + CRT_Y1)
CRT_R_CORNER = 0.58

LED_X0, LED_X1 = -1.86, 1.86
LED_Y0, LED_Y1 = -4.56, -3.56
LED_CY = 0.5 * (LED_Y0 + LED_Y1)
LED_R_CORNER = 0.24

KEYCAP_XS_POS = (
    0.00,
    0.55,
    1.10,
    1.62,
    1.86,
    2.12,
    2.65,
    3.20,
    3.56,
    3.84,
    4.08,
    4.34,
    4.76,
    5.18,
    5.52,
    5.70,
    5.85,
)

KEYCAP_YS = (
    -5.85,
    -5.70,
    -5.48,
    -5.06,
    -4.80,
    -4.56,
    -4.32,
    -4.06,
    -3.80,
    -3.56,
    -3.32,
    -2.88,
    -2.42,
    -2.20,
    -1.96,
    -1.72,
    -1.36,
    -0.70,
    0.05,
    0.85,
    1.65,
    2.45,
    3.25,
    3.78,
    4.10,
    4.36,
    4.62,
    4.98,
    5.34,
    5.60,
    5.72,
    5.85,
)

SKIRT_RINGS_SPEC = (
    (6.02, 12.16, 1.56, 0.00),
    (6.18, 12.00, 1.54, 0.00),
    (6.38, 11.70, 1.50, 0.00),
    (6.68, 11.15, 1.44, 0.00),
    (7.14, 10.25, 1.38, 0.00),
    (7.80, 8.80, 1.30, 0.00),
    (8.60, 6.75, 1.24, 0.00),
    (9.45, 4.20, 1.18, 0.00),
    (10.30, 1.20, 1.14, 0.00),
    (11.20, -2.20, 1.10, 0.00),
    (12.30, -6.50, 1.04, 0.00),
    (13.40, -10.80, 1.00, 0.00),
)

CRT_CAVITY_RINGS = (
    (0.05, -0.04),
    (0.14, -0.15),
    (0.22, -0.45),
    (0.32, -1.35),
    (0.42, -3.60),
)

LED_CAVITY_RINGS = (
    (0.04, -0.03),
    (0.11, -0.12),
    (0.14, -0.35),
    (0.16, -1.10),
    (0.18, -2.20),
)

LED_CUP_SPEC = (
    (1.38, 0.22, 0.11, -0.62),
    (1.26, 0.18, 0.09, -1.02),
    (1.02, 0.12, 0.06, -1.36),
    (0.76, 0.08, 0.04, -1.50),
)

LED_LENS_PROFILE = (
    (0.00, 0.98, 0.94),
    (0.45, 1.00, 1.00),
    (0.76, 0.96, 0.90),
    (0.92, 0.88, 0.72),
    (1.00, 0.74, 0.44),
)


@dataclass(frozen=True)
class RectAperture:
    cx: float
    cy: float
    hx: float
    hy: float
    radius: float


@dataclass(frozen=True)
class FrameSpec:
    name: str
    cx: float
    cy: float
    z_base: float
    z_lip: float
    outer_hx: float
    outer_hy: float
    outer_r: float
    inner_hx: float
    inner_hy: float
    inner_r: float
    inner_drop: float
    step_mid: bool = False
    segs: int = 22
    conform_dish: bool = False


@dataclass(frozen=True)
class DomeSpec:
    cx: float
    cy: float
    z_edge: float
    hx: float
    hy: float
    bulge: float
    thickness: float = 0.0
    nx: int = 52
    ny: int = 44


# =================================================================================================
# GEOMETRY HELPERS
# =================================================================================================


def sa_dish_z(x: float, y: float) -> float:
    r2 = x * x + y * y
    max_r2 = (H_TOP - R_CORNER_TOP + R_CORNER_TOP * 0.7071) ** 2 * 2.0
    dz_center = DISH_R - math.sqrt(max(1.0, DISH_R * DISH_R - min(r2, DISH_R * DISH_R * 0.5)))
    dz_max = DISH_R - math.sqrt(max(1.0, DISH_R * DISH_R - max_r2))
    return Z_CREST - (dz_max - dz_center)


def warp_square_to_rounded(
    x: float, y: float, hx: float, hy: float, radius: float
) -> tuple[float, float]:
    ax, ay = abs(x), abs(y)
    cx, cy = hx - radius, hy - radius
    if ax <= cx or ay <= cy:
        return x, y
    dx = ax - cx
    dy = ay - cy
    dist = math.hypot(dx, dy)
    if dist < 1e-9:
        return x, y
    scale = max(dx, dy) / dist
    return math.copysign(cx + dx * scale, x), math.copysign(cy + dy * scale, y)


def rounded_rect_loop(
    hx: float, hy: float, radius: float, segs_per_corner: int = 20
) -> list[tuple[float, float]]:
    clamped = min(radius, hx * 0.95, hy * 0.95)
    pts: list[tuple[float, float]] = []
    corners = (
        (hx - clamped, hy - clamped, 0.0, math.pi * 0.5),
        (-(hx - clamped), hy - clamped, math.pi * 0.5, math.pi),
        (-(hx - clamped), -(hy - clamped), math.pi, math.pi * 1.5),
        (hx - clamped, -(hy - clamped), math.pi * 1.5, math.pi * 2.0),
    )
    for cx, cy, a0, a1 in corners:
        for idx in range(segs_per_corner):
            angle = a0 + (a1 - a0) * (idx / float(segs_per_corner))
            pts.append((cx + clamped * math.cos(angle), cy + clamped * math.sin(angle)))
    return pts


def _ordered_boundary_loops(bm: bmesh._BMeshProxy) -> list[list[bmesh._BMeshProxy]]:
    b_edges = [edge for edge in bm.edges if len(edge.link_faces) == 1]
    adj: dict[bmesh._BMeshProxy, list[bmesh._BMeshProxy]] = {}
    for edge in b_edges:
        v0, v1 = edge.verts[0], edge.verts[1]
        adj.setdefault(v0, []).append(v1)
        adj.setdefault(v1, []).append(v0)

    visited: set[bmesh._BMeshProxy] = set()
    loops: list[list[bmesh._BMeshProxy]] = []
    for start in adj:
        if start in visited:
            continue
        loop = [start]
        visited.add(start)
        curr = start
        while True:
            nxt = [vert for vert in adj[curr] if vert not in visited]
            if not nxt:
                break
            curr = nxt[0]
            visited.add(curr)
            loop.append(curr)
        area = sum(
            float(loop[i].co.x) * float(loop[(i + 1) % len(loop)].co.y)
            - float(loop[(i + 1) % len(loop)].co.x) * float(loop[i].co.y)
            for i in range(len(loop))
        )
        if area < 0.0:
            loop.reverse()
        loops.append(loop)
    return loops


def _map_outer_ring(u: float, v: float, h_target: float, r_target: float) -> tuple[float, float]:
    ax, ay = abs(u), abs(v)
    c0 = (H_TOP - R_CORNER_TOP) / H_TOP
    if ax > c0 and ay > c0:
        dx, dy = ax - c0, ay - c0
        dist = math.hypot(dx, dy)
        if dist > 1e-9:
            c1 = h_target - r_target
            return (
                math.copysign(c1 + (dx / dist) * r_target, u),
                math.copysign(c1 + (dy / dist) * r_target, v),
            )
    return u * h_target, v * h_target


def _extrude_outer_skirt(bm: bmesh._BMeshProxy, outer_loop: list[bmesh._BMeshProxy]) -> None:
    outer_uvs = [(float(v.co.x) / H_TOP, float(v.co.y) / H_TOP) for v in outer_loop]
    prev_ring = outer_loop
    for h_t, z_t, r_t, y_sh in SKIRT_RINGS_SPEC:
        curr_ring = []
        for u, v in outer_uvs:
            nx_p, ny_p = _map_outer_ring(u, v, h_t, r_t)
            if z_t > 11.90:
                blend = (z_t - 11.90) / (12.23 - 11.90)
                dish_pt = sa_dish_z(nx_p * (H_TOP / h_t), ny_p * (H_TOP / h_t))
                z_val = z_t * (1.0 - 0.55 * blend) + (dish_pt - (12.23 - z_t)) * (0.55 * blend)
            else:
                z_val = z_t
            curr_ring.append(bm.verts.new((nx_p, ny_p + y_sh, z_val)))
        ring_len = len(prev_ring)
        for idx in range(ring_len):
            nxt = (idx + 1) % ring_len
            bm.faces.new((prev_ring[idx], curr_ring[idx], curr_ring[nxt], prev_ring[nxt]))
        prev_ring = curr_ring
    bm.faces.new(list(reversed(prev_ring)))


def _extrude_aperture_cavity(
    bm: bmesh._BMeshProxy,
    base_loop: list[bmesh._BMeshProxy],
    aperture: RectAperture,
    rings_spec: tuple[tuple[float, float], ...],
) -> None:
    prev_ring = base_loop
    for inset, zdrop in rings_spec:
        curr_ring = []
        sx = max(0.2, (aperture.hx - inset) / aperture.hx)
        sy = max(0.2, (aperture.hy - inset) / aperture.hy)
        for vert in base_loop:
            dx = float(vert.co.x)
            dy = float(vert.co.y) - aperture.cy
            curr_ring.append(
                bm.verts.new((dx * sx, aperture.cy + dy * sy, float(vert.co.z) + zdrop))
            )
        ring_len = len(prev_ring)
        for idx in range(ring_len):
            nxt = (idx + 1) % ring_len
            bm.faces.new((prev_ring[idx], prev_ring[nxt], curr_ring[nxt], curr_ring[idx]))
        prev_ring = curr_ring
    bm.faces.new(prev_ring)


def _relax_crt_corner_ring(
    bm: bmesh._BMeshProxy,
    crt_loop: list[bmesh._BMeshProxy],
    excluded: set[bmesh._BMeshProxy],
    crt_aperture: RectAperture,
) -> None:
    crt_set = set(crt_loop)
    for vert in list(bm.verts):
        if vert in excluded:
            continue
        if any(nv in crt_set for edge in vert.link_edges for nv in edge.verts):
            lx = abs(float(vert.co.x))
            ly = abs(float(vert.co.y) - CRT_CY)
            if lx > crt_aperture.hx - 0.85 and ly > crt_aperture.hy - 0.85:
                vert.co.x = float(vert.co.x) * 1.008
                vert.co.y = CRT_CY + (float(vert.co.y) - CRT_CY) * 1.008
                vert.co.z = sa_dish_z(float(vert.co.x), float(vert.co.y))


def _project_rounded_aperture(loop: list[bmesh._BMeshProxy], aperture: RectAperture) -> None:
    icx = aperture.hx - aperture.radius
    icy = aperture.hy - aperture.radius
    for vert in loop:
        lx = float(vert.co.x) - aperture.cx
        ly = float(vert.co.y) - aperture.cy
        ax, ay = abs(lx), abs(ly)
        if ax > icx and ay > icy:
            dx = ax - icx
            dy = ay - icy
            dist = math.hypot(dx, dy)
            if dist > 1e-9:
                vert.co.x = aperture.cx + math.copysign(icx + (dx / dist) * aperture.radius, lx)
                vert.co.y = aperture.cy + math.copysign(icy + (dy / dist) * aperture.radius, ly)
                vert.co.z = sa_dish_z(float(vert.co.x), float(vert.co.y))


def _finalize_smooth_mesh(
    name: str, bm: bmesh._BMeshProxy, subsurf_render_levels: int = 0
) -> bpy._BlenderProxy:
    mesh = bpy.data.meshes.new(name + "Mesh")
    obj = bpy.data.objects.new(name, mesh)
    bpy.context.collection.objects.link(obj)
    bmesh.ops.recalc_face_normals(bm, faces=bm.faces)
    bm.to_mesh(mesh)
    bm.free()
    for poly in mesh.polygons:
        poly.use_smooth = True
    if subsurf_render_levels > 0:
        sub = obj.modifiers.new("Subsurf", "SUBSURF")
        sub.levels = 1
        sub.render_levels = subsurf_render_levels
    return obj


def build_all_quad_dual_aperture_keycap() -> bpy._BlenderProxy:
    """Build all-quad zero-boolean MT3/SA keycap with rounded CRT and LED cutouts."""
    bm = bmesh.new()
    xs = sorted({-x for x in KEYCAP_XS_POS if x > 0} | set(KEYCAP_XS_POS))
    ys = sorted(set(KEYCAP_YS))

    grid = [
        [
            bm.verts.new(
                (
                    *warp_square_to_rounded(x, y, H_TOP, H_TOP, R_CORNER_TOP),
                    sa_dish_z(*warp_square_to_rounded(x, y, H_TOP, H_TOP, R_CORNER_TOP)),
                )
            )
            for x in xs
        ]
        for y in ys
    ]

    for iy in range(len(ys) - 1):
        for ix in range(len(xs) - 1):
            cx = 0.5 * (xs[ix] + xs[ix + 1])
            cy = 0.5 * (ys[iy] + ys[iy + 1])
            in_crt = (CRT_X0 < cx < CRT_X1) and (CRT_Y0 < cy < CRT_Y1)
            in_led = (LED_X0 < cx < LED_X1) and (LED_Y0 < cy < LED_Y1)
            if not (in_crt or in_led):
                bm.faces.new(
                    (grid[iy][ix], grid[iy][ix + 1], grid[iy + 1][ix + 1], grid[iy + 1][ix])
                )

    for vert in [v for v in bm.verts if len(v.link_faces) == 0]:
        bm.verts.remove(vert)

    loops = _ordered_boundary_loops(bm)
    loops.sort(key=lambda lp: max(float(v.co.x) for v in lp) - min(float(v.co.x) for v in lp))
    led_loop, crt_loop, outer_loop = loops[0], loops[1], loops[2]

    crt_aperture = RectAperture(
        0.0, CRT_CY, 0.5 * (CRT_X1 - CRT_X0), 0.5 * (CRT_Y1 - CRT_Y0), CRT_R_CORNER
    )
    led_aperture = RectAperture(
        0.0, LED_CY, 0.5 * (LED_X1 - LED_X0), 0.5 * (LED_Y1 - LED_Y0), LED_R_CORNER
    )
    _project_rounded_aperture(crt_loop, crt_aperture)
    _project_rounded_aperture(led_loop, led_aperture)
    _relax_crt_corner_ring(
        bm, crt_loop, set(crt_loop) | set(led_loop) | set(outer_loop), crt_aperture
    )

    _extrude_outer_skirt(bm, outer_loop)
    _extrude_aperture_cavity(bm, crt_loop, crt_aperture, CRT_CAVITY_RINGS)
    _extrude_aperture_cavity(bm, led_loop, led_aperture, LED_CAVITY_RINGS)
    return _finalize_smooth_mesh("KeycapBody", bm, subsurf_render_levels=2)


def _frame_profile_loops(spec: FrameSpec) -> list[tuple[float, float, float, float, float]]:
    if spec.step_mid:
        mx = 0.5 * (spec.outer_hx + spec.inner_hx) + 0.14
        my = 0.5 * (spec.outer_hy + spec.inner_hy) + 0.14
        mr = 0.5 * (spec.outer_r + spec.inner_r) + 0.08
        z_step = spec.z_lip - 0.34
        return [
            (spec.outer_hx, spec.outer_hy, spec.outer_r, spec.z_base, 0.0),
            (spec.outer_hx, spec.outer_hy, spec.outer_r, spec.z_lip - 0.09, 1.0),
            (spec.outer_hx - 0.06, spec.outer_hy - 0.06, spec.outer_r - 0.04, spec.z_lip, 1.0),
            (mx + 0.14, my + 0.14, mr + 0.06, spec.z_lip, 0.85),
            (mx + 0.05, my + 0.05, mr + 0.02, spec.z_lip - 0.05, 0.70),
            (mx - 0.04, my - 0.04, mr - 0.02, z_step, 0.45),
            (spec.inner_hx + 0.22, spec.inner_hy + 0.22, spec.inner_r + 0.10, z_step, 0.20),
            (spec.inner_hx + 0.14, spec.inner_hy + 0.14, spec.inner_r + 0.06, z_step - 0.06, 0.10),
            (spec.inner_hx, spec.inner_hy, spec.inner_r, spec.z_lip - spec.inner_drop, 0.0),
            (spec.inner_hx, spec.inner_hy, spec.inner_r, spec.z_base, 0.0),
        ]
    return [
        (spec.outer_hx, spec.outer_hy, spec.outer_r, spec.z_base, 0.0),
        (spec.outer_hx, spec.outer_hy, spec.outer_r, spec.z_lip - 0.08, 0.0),
        (spec.outer_hx - 0.05, spec.outer_hy - 0.05, spec.outer_r - 0.03, spec.z_lip, 0.0),
        (spec.inner_hx + 0.15, spec.inner_hy + 0.15, spec.inner_r + 0.07, spec.z_lip, 0.0),
        (spec.inner_hx + 0.07, spec.inner_hy + 0.07, spec.inner_r + 0.03, spec.z_lip - 0.05, 0.0),
        (spec.inner_hx, spec.inner_hy, spec.inner_r, spec.z_lip - spec.inner_drop, 0.0),
        (spec.inner_hx, spec.inner_hy, spec.inner_r, spec.z_base, 0.0),
    ]


def build_beveled_frame(spec: FrameSpec) -> bpy._BlenderProxy:
    bm = bmesh.new()
    z_dish_ref = sa_dish_z(spec.cx, spec.cy - spec.outer_hy) if spec.conform_dish else 0.0
    rings = []
    for hx, hy, radius, z_pos, dish_w in _frame_profile_loops(spec):
        pts = rounded_rect_loop(hx, hy, max(0.05, radius), segs_per_corner=spec.segs)
        ring = []
        for x, y in pts:
            wx, wy = x + spec.cx, y + spec.cy
            dz = (
                (sa_dish_z(wx, wy) - z_dish_ref) * dish_w
                if (spec.conform_dish and dish_w > 0.0)
                else 0.0
            )
            ring.append(bm.verts.new((wx, wy, z_pos + dz)))
        rings.append(ring)

    ring_len = len(rings[0])
    ring_count = len(rings)
    for ri in range(ring_count):
        r0 = rings[ri]
        r1 = rings[(ri + 1) % ring_count]
        for idx in range(ring_len):
            nxt = (idx + 1) % ring_len
            bm.faces.new((r0[idx], r0[nxt], r1[nxt], r1[idx]))

    return _finalize_smooth_mesh(spec.name, bm, subsurf_render_levels=1)


def build_solid_curved_crt_glass(spec: DomeSpec) -> bpy._BlenderProxy:
    """Build watertight curved optical CRT glass meniscus dome behind the rubber gasket."""
    bm = bmesh.new()
    top_grid, bot_grid = [], []
    for iy in range(spec.ny + 1):
        v = (iy / float(spec.ny)) * 2.0 - 1.0
        row_t, row_b = [], []
        for ix in range(spec.nx + 1):
            u = (ix / float(spec.nx)) * 2.0 - 1.0
            dome = max(0.0, 1.0 - 0.34 * (u * u + v * v) - 0.08 * (u**4 + v**4))
            zt = spec.z_edge + spec.bulge * dome
            row_t.append(bm.verts.new((u * spec.hx + spec.cx, v * spec.hy + spec.cy, zt)))
            row_b.append(
                bm.verts.new((u * spec.hx + spec.cx, v * spec.hy + spec.cy, zt - spec.thickness))
            )
        top_grid.append(row_t)
        bot_grid.append(row_b)

    for iy in range(spec.ny):
        for ix in range(spec.nx):
            bm.faces.new(
                (
                    top_grid[iy][ix],
                    top_grid[iy][ix + 1],
                    top_grid[iy + 1][ix + 1],
                    top_grid[iy + 1][ix],
                )
            )
            bm.faces.new(
                (
                    bot_grid[iy][ix],
                    bot_grid[iy + 1][ix],
                    bot_grid[iy + 1][ix + 1],
                    bot_grid[iy][ix + 1],
                )
            )
    for ix in range(spec.nx):
        bm.faces.new((top_grid[0][ix + 1], top_grid[0][ix], bot_grid[0][ix], bot_grid[0][ix + 1]))
        bm.faces.new(
            (
                top_grid[spec.ny][ix],
                top_grid[spec.ny][ix + 1],
                bot_grid[spec.ny][ix + 1],
                bot_grid[spec.ny][ix],
            )
        )
    for iy in range(spec.ny):
        bm.faces.new((top_grid[iy][0], top_grid[iy + 1][0], bot_grid[iy + 1][0], bot_grid[iy][0]))
        bm.faces.new(
            (
                top_grid[iy + 1][spec.nx],
                top_grid[iy][spec.nx],
                bot_grid[iy][spec.nx],
                bot_grid[iy + 1][spec.nx],
            )
        )
    return _finalize_smooth_mesh("CrtGlassSolid", bm)


def build_curved_crt_phosphor(spec: DomeSpec) -> bpy._BlenderProxy:
    bm = bmesh.new()
    uv_layer = bm.loops.layers.uv.new("UVMap")
    grid = []
    for iy in range(spec.ny + 1):
        v = (iy / float(spec.ny)) * 2.0 - 1.0
        row = []
        for ix in range(spec.nx + 1):
            u = (ix / float(spec.nx)) * 2.0 - 1.0
            dome = max(0.0, 1.0 - 0.48 * (u * u + v * v) - 0.14 * (u**4 + v**4))
            row.append(
                bm.verts.new(
                    (u * spec.hx + spec.cx, v * spec.hy + spec.cy, spec.z_edge + spec.bulge * dome)
                )
            )
        grid.append(row)

    for iy in range(spec.ny):
        for ix in range(spec.nx):
            face = bm.faces.new(
                (grid[iy][ix], grid[iy][ix + 1], grid[iy + 1][ix + 1], grid[iy + 1][ix])
            )
            uvs = (
                (ix / float(spec.nx), iy / float(spec.ny)),
                ((ix + 1) / float(spec.nx), iy / float(spec.ny)),
                ((ix + 1) / float(spec.nx), (iy + 1) / float(spec.ny)),
                (ix / float(spec.nx), (iy + 1) / float(spec.ny)),
            )
            for loop, uv in zip(face.loops, uvs, strict=True):
                loop[uv_layer].uv = uv
    return _finalize_smooth_mesh("CrtPhosphor", bm)


def _loft_rings(bm: bmesh._BMeshProxy, rings: list[list[bmesh._BMeshProxy]]) -> None:
    ring_len = len(rings[0])
    for ri in range(len(rings) - 1):
        r0, r1 = rings[ri], rings[ri + 1]
        for idx in range(ring_len):
            nxt = (idx + 1) % ring_len
            bm.faces.new((r0[idx], r0[nxt], r1[nxt], r1[idx]))


def _build_led_reflector(cx: float, cy: float, z_dish: float) -> bpy._BlenderProxy:
    bm = bmesh.new()
    rings = [
        [
            bm.verts.new((x + cx, y + cy, z_dish + dz))
            for x, y in rounded_rect_loop(hx, hy, rad, segs_per_corner=14)
        ]
        for hx, hy, rad, dz in LED_CUP_SPEC
    ]
    _loft_rings(bm, rings)
    bm.faces.new(rings[-1])
    return _finalize_smooth_mesh("LedReflector", bm)


def _build_led_smd_die(cx: float, cy: float, z_dish: float) -> bpy._BlenderProxy:
    mesh = bpy.data.meshes.new("LedSmdDieMesh")
    obj = bpy.data.objects.new("LedSmdDie", mesh)
    bpy.context.collection.objects.link(obj)
    bm = bmesh.new()
    bmesh.ops.create_cube(bm, size=1.0)
    for vert in bm.verts:
        vert.co.x = float(vert.co.x) * 1.85 + cx
        vert.co.y = float(vert.co.y) * 0.18 + cy
        vert.co.z = float(vert.co.z) * 0.12 + (z_dish - 1.34)
    bm.to_mesh(mesh)
    bm.free()
    return obj


def _build_led_jewel_lens(cx: float, cy: float, z_dish: float) -> bpy._BlenderProxy:
    bm = bmesh.new()
    z_bot = z_dish - 0.62
    thick = 0.48
    rings = [
        [
            bm.verts.new((x + cx, y + cy, z_bot + thick * t))
            for x, y in rounded_rect_loop(
                1.26 * sx, 0.175 * sy, max(0.035, 0.095 * sy), segs_per_corner=16
            )
        ]
        for t, sx, sy in LED_LENS_PROFILE
    ]
    _loft_rings(bm, rings)
    bm.faces.new(rings[-1])
    bm.faces.new(list(reversed(rings[0])))
    return _finalize_smooth_mesh("LedJewelLens", bm, subsurf_render_levels=1)


def _add_led_internal_emitter(cx: float, cy: float, z_dish: float) -> None:
    light_data = bpy.data.lights.new("LedInternalEmitter", type="AREA")
    light_data.shape = "RECTANGLE"
    light_data.size = 1.80
    light_data.size_y = 0.16
    light_data.energy = 0.026
    light_data.color = (0.005, 1.0, 0.36)
    light_data.spread = math.radians(105.0)
    light_obj = bpy.data.objects.new("LedInternalEmitter", light_data)
    bpy.context.collection.objects.link(light_obj)
    light_obj.location = Vector((cx, cy, z_dish - 1.22))
    light_obj.rotation_euler = Vector((0.0, 0.0, 1.0)).to_track_quat("-Z", "Y").to_euler()


def build_physical_led_module(
    cx: float, cy: float
) -> tuple[bpy._BlenderProxy, bpy._BlenderProxy, bpy._BlenderProxy, bpy._BlenderProxy]:
    """Build 5-part backlit emerald PMMA jewel LED module."""
    z_dish = sa_dish_z(cx, cy)
    led_bezel = build_beveled_frame(
        FrameSpec(
            name="LedRecessBezel",
            cx=cx,
            cy=cy,
            z_base=z_dish - 1.95,
            z_lip=z_dish - 0.04,
            outer_hx=1.84,
            outer_hy=0.49,
            outer_r=0.25,
            inner_hx=1.34,
            inner_hy=0.20,
            inner_r=0.11,
            inner_drop=0.95,
            step_mid=False,
            segs=18,
        )
    )
    refl_obj = _build_led_reflector(cx, cy, z_dish)
    die_obj = _build_led_smd_die(cx, cy, z_dish)
    lens_obj = _build_led_jewel_lens(cx, cy, z_dish)
    _add_led_internal_emitter(cx, cy, z_dish)
    return led_bezel, refl_obj, die_obj, lens_obj
