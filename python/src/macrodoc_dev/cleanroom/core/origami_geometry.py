# SPDX-License-Identifier: MPL-2.0
"""Pure-NumPy 65x45 3D paper deformation lattice, camera pose projection, and label replay.

Strictly Python 3.11+ compatible (embedded in Blender 4.5.17 LTS) with stdlib + NumPy only.
"""

from __future__ import annotations

import math
import random
from dataclasses import dataclass
from typing import Any

import numpy as np

from macrodoc_dev.cleanroom.core.ml_storage import derive_seed
from macrodoc_dev.cleanroom.core.origami_sensor_ops import (
    CREASE_ANGLE_THRESHOLD_DEG,
    DEFORM_MODES,
    DOCSEG_H,
    DOCSEG_W,
    GRID_COLS,
    GRID_ROWS,
    MIN_DET_J,
    SENSOR_H,
    SENSOR_W,
    check_boundary_injectivity,
    compute_min_mesh_det_j,
    compute_projective_decomposition,
    resize_bilinear_rgb_float,
)


def make_scene_rng(seed: int) -> random.Random:
    """Create deterministic Mersenne Twister RNG for clean-room procedural scene synthesis."""
    return random.Random(seed)  # noqa: S311  # non-cryptographic procedural dataset RNG


def _mark_dihedral_creases(
    x3: np.ndarray, y3: np.ndarray, z3: np.ndarray, c_crease: np.ndarray
) -> None:
    """Detect genuine C0 dihedral creases (> CREASE_ANGLE_THRESHOLD_DEG) along grid rows/cols."""
    dx_r = np.diff(x3, axis=0)
    dy_r = np.diff(y3, axis=0)
    dz_r = np.diff(z3, axis=0)
    t_r = np.stack([dx_r, dy_r, dz_r], axis=-1)
    n_r = np.maximum(np.linalg.norm(t_r, axis=-1, keepdims=True), 1e-7)
    t_r /= n_r
    cos_r = np.clip(np.sum(t_r[1:] * t_r[:-1], axis=-1), -1.0, 1.0)
    bend_r_deg = np.degrees(np.arccos(cos_r))
    c_crease[0, 1:-1, :] = np.where(
        bend_r_deg > CREASE_ANGLE_THRESHOLD_DEG, 1.0, c_crease[0, 1:-1, :]
    )

    dx_c = np.diff(x3, axis=1)
    dy_c = np.diff(y3, axis=1)
    dz_c = np.diff(z3, axis=1)
    t_c = np.stack([dx_c, dy_c, dz_c], axis=-1)
    n_c = np.maximum(np.linalg.norm(t_c, axis=-1, keepdims=True), 1e-7)
    t_c /= n_c
    cos_c = np.clip(np.sum(t_c[:, 1:] * t_c[:, :-1], axis=-1), -1.0, 1.0)
    bend_c_deg = np.degrees(np.arccos(cos_c))
    c_crease[1, :, 1:-1] = np.where(
        bend_c_deg > CREASE_ANGLE_THRESHOLD_DEG, 1.0, c_crease[1, :, 1:-1]
    )


@dataclass
class _PaperLattice:
    paper_w: float
    paper_h: float
    r_idx: np.ndarray
    c_idx: np.ndarray
    u_norm: np.ndarray
    v_norm: np.ndarray
    x3: np.ndarray
    y3: np.ndarray
    z3: np.ndarray
    c_crease: np.ndarray


def _sample_paper_dimensions(mode: str, rng: random.Random) -> tuple[float, float]:
    if mode == "receipt_curl":
        return rng.uniform(0.075, 0.128), rng.uniform(0.240, 0.315)
    if mode == "book_spread":
        return rng.uniform(0.245, 0.295), rng.uniform(0.200, 0.235)
    if mode == "perspective":
        return rng.choice(
            (
                (0.210, 0.297),  # A4
                (0.216, 0.279),  # ANSI Letter
                (0.148, 0.210),  # A5
                (0.216, 0.335),  # Legal-like
                (0.175, 0.265),  # B5-like
                (0.140, 0.195),  # Compact form
            )
        )
    return rng.uniform(0.195, 0.222), rng.uniform(0.272, 0.305)


def _apply_origami_fold(lat: _PaperLattice, rng: random.Random) -> None:
    sub = rng.choices(
        ("single_horiz", "single_vert", "trifold_z", "quarter_cross"),
        weights=(0.35, 0.20, 0.25, 0.20),
        k=1,
    )[0]
    if sub == "single_horiz":
        fold_deg = rng.choice([-1.0, 1.0]) * rng.uniform(18.0, 56.0)
        theta = math.radians(fold_deg)
        fold_row = rng.randint(14, 50)
        hinge_y = -((fold_row / (GRID_ROWS - 1)) - 0.5) * lat.paper_h
        mask_below = lat.r_idx > fold_row
        dy = lat.y3 - hinge_y
        lat.y3 = np.where(mask_below, hinge_y + dy * math.cos(theta), lat.y3)
        lat.z3 = np.where(
            mask_below, np.abs(dy) * math.sin(abs(theta)) * (1.0 if fold_deg > 0 else 0.72), lat.z3
        )
        lat.c_crease[0, fold_row, :] = 1.0
    elif sub == "single_vert":
        fold_deg = rng.choice([-1.0, 1.0]) * rng.uniform(18.0, 54.0)
        theta = math.radians(fold_deg)
        fold_col = rng.randint(10, 34)
        hinge_x = ((fold_col / (GRID_COLS - 1)) - 0.5) * lat.paper_w
        mask_right = lat.c_idx > fold_col
        dx = lat.x3 - hinge_x
        lat.x3 = np.where(mask_right, hinge_x + dx * math.cos(theta), lat.x3)
        lat.z3 = np.where(mask_right, np.abs(dx) * math.sin(abs(theta)), lat.z3)
        lat.c_crease[1, :, fold_col] = 1.0
    elif sub == "trifold_z":
        r1 = rng.randint(16, 26)
        r2 = rng.randint(38, 49)
        a1 = math.radians(rng.uniform(16.0, 42.0))
        a2 = math.radians(rng.uniform(16.0, 42.0))
        sign2 = rng.choice((-1.0, 1.0))
        y_cur = lat.y3.copy()
        z_cur = lat.z3.copy()
        h1 = -((r1 / (GRID_ROWS - 1)) - 0.5) * lat.paper_h
        m1 = lat.r_idx < r1
        dy1 = y_cur - h1
        y_cur = np.where(m1, h1 + dy1 * math.cos(a1), y_cur)
        z_cur = np.where(m1, np.abs(dy1) * math.sin(a1), z_cur)
        h2 = -((r2 / (GRID_ROWS - 1)) - 0.5) * lat.paper_h
        m2 = lat.r_idx > r2
        dy2 = y_cur - h2
        y_cur = np.where(m2, h2 + dy2 * math.cos(a2), y_cur)
        z_cur = np.where(m2, sign2 * np.abs(dy2) * math.sin(a2) * 0.85, z_cur)
        lat.y3, lat.z3 = y_cur, z_cur
        lat.c_crease[0, r1, :] = 1.0
        lat.c_crease[0, r2, :] = 1.0
    else:
        fold_row = rng.randint(20, 44)
        fold_col = rng.randint(14, 30)
        a_r = math.radians(rng.uniform(16.0, 38.0))
        a_c = math.radians(rng.uniform(16.0, 38.0))
        hinge_y = -((fold_row / (GRID_ROWS - 1)) - 0.5) * lat.paper_h
        hinge_x = ((fold_col / (GRID_COLS - 1)) - 0.5) * lat.paper_w
        m_below = lat.r_idx > fold_row
        m_right = lat.c_idx > fold_col
        dy = lat.y3 - hinge_y
        dx = lat.x3 - hinge_x
        lat.y3 = np.where(m_below, hinge_y + dy * math.cos(a_r), lat.y3)
        lat.x3 = np.where(m_right, hinge_x + dx * math.cos(a_c), lat.x3)
        lat.z3 = np.where(m_below, np.abs(dy) * math.sin(a_r) * 0.85, 0.0) + np.where(
            m_right, np.abs(dx) * math.sin(a_c) * 0.85, 0.0
        )
        lat.c_crease[0, fold_row, :] = 1.0
        lat.c_crease[1, :, fold_col] = 1.0


def _apply_crumple(lat: _PaperLattice, rng: random.Random, physics_level: str) -> None:
    amp1 = rng.uniform(0.005, 0.015 if physics_level == "full" else 0.012)
    amp2 = rng.uniform(0.004, 0.012 if physics_level == "full" else 0.010)
    phase1 = rng.uniform(0.0, 2.0 * math.pi)
    phase2 = rng.uniform(0.0, 2.0 * math.pi)
    ang1 = rng.uniform(-0.8, 0.8)
    off1 = rng.uniform(-0.15, 0.15)
    ridge1 = rng.uniform(0.005, 0.012) * np.maximum(
        0.0, 1.0 - np.abs(lat.u_norm * math.cos(ang1) + lat.v_norm * math.sin(ang1) - off1) * 5.5
    )
    ridge2 = rng.uniform(0.004, 0.010) * np.maximum(
        0.0, 1.0 - np.abs(0.7 * lat.u_norm - lat.v_norm - rng.uniform(-0.2, 0.2)) * 6.0
    )
    corner_sign_u = rng.choice((-1.0, 1.0))
    corner_sign_v = rng.choice((-1.0, 1.0))
    corner_curl = (
        rng.uniform(0.004, 0.013)
        * np.maximum(0.0, (corner_sign_u * lat.u_norm + corner_sign_v * lat.v_norm - 0.42)) ** 1.5
    )
    z3 = (
        amp1 * np.sin(2.5 * math.pi * lat.u_norm + phase1) * np.cos(1.8 * math.pi * lat.v_norm)
        + amp2 * np.cos(3.2 * math.pi * lat.v_norm + phase2)
        + ridge1
        + ridge2
        + corner_curl
    )
    if physics_level == "full":
        z3 = z3 + 0.003 * np.sin(4.4 * math.pi * lat.u_norm + phase2)
    _mark_dihedral_creases(lat.x3, lat.y3, z3, lat.c_crease)
    lat.z3 = z3 - np.min(z3)


def _apply_receipt_curl(lat: _PaperLattice, rng: random.Random) -> None:
    curl_kind = rng.choice(("cylindrical_v", "s_wave", "end_curl"))
    if curl_kind == "cylindrical_v":
        radius = rng.uniform(0.11, 0.24)
        s = lat.v_norm * lat.paper_h
        lat.y3 = -radius * np.sin(s / radius)
        lat.z3 = radius * (1.0 - np.cos(s / radius))
    elif curl_kind == "s_wave":
        amp = rng.uniform(0.008, 0.018)
        freq = rng.uniform(1.6, 2.4)
        lat.z3 = amp * np.sin(freq * math.pi * lat.v_norm + rng.uniform(-0.4, 0.4))
    else:
        r_end = rng.uniform(0.06, 0.12)
        tail = np.maximum(0.0, np.abs(lat.v_norm) - 0.22) * lat.paper_h
        lat.z3 = r_end * (1.0 - np.cos(np.minimum(tail / r_end, 1.0)))


def _apply_book_spread(lat: _PaperLattice, rng: random.Random, physics_level: str) -> None:
    open_deg = rng.uniform(22.0, 84.0 if physics_level == "full" else 76.0)
    half_ang = math.radians(open_deg * 0.5)
    spine_c = GRID_COLS // 2 if rng.random() < 0.55 else rng.randint(15, 29)
    spine_u = (spine_c / float(GRID_COLS - 1)) - 0.5
    du = lat.u_norm - spine_u
    dist_c = np.abs(du) * lat.paper_w
    arch_l = rng.uniform(0.009, 0.019 if physics_level == "full" else 0.014)
    arch_r = rng.uniform(0.009, 0.019 if physics_level == "full" else 0.014)
    span_l = max(spine_u + 0.5, 0.15)
    span_r = max(0.5 - spine_u, 0.15)
    phase_u = np.where(
        du < 0.0, np.minimum(np.abs(du) / span_l, 1.0), np.minimum(np.abs(du) / span_r, 1.0)
    )
    arch_amp = np.where(du < 0.0, arch_l, arch_r)
    arch = arch_amp * np.sin(phase_u * math.pi)
    outer_curl = (
        rng.uniform(0.0, 0.006)
        * (np.abs(lat.v_norm) * 2.0) ** 2
        * np.maximum(0.0, np.abs(du) * 2.0 - 0.4)
    )
    lat.x3 = spine_u * lat.paper_w + np.sign(du) * dist_c * math.cos(half_ang)
    lat.z3 = (
        dist_c * math.sin(half_ang) * (0.42 if physics_level == "full" else 0.35)
        + arch
        + outer_curl
    )
    lat.c_crease[1, :, spine_c] = 1.0
    if physics_level == "full":
        if spine_c - 1 >= 0:
            lat.c_crease[1, :, spine_c - 1] = 0.6
        if spine_c + 1 < GRID_COLS:
            lat.c_crease[1, :, spine_c + 1] = 0.6


def synthesize_deformed_grid(
    mode: str, rng: random.Random, physics_level: str = "fast"
) -> dict[str, Any]:
    """Builds exact 65x45 3D paper coordinates W_3d [3, 65, 45] and C0 crease map c_crease [2, 65, 45]."""
    paper_w, paper_h = _sample_paper_dimensions(mode, rng)
    r_1d = np.arange(GRID_ROWS, dtype=np.float32)
    c_1d = np.arange(GRID_COLS, dtype=np.float32)
    r_idx, c_idx = np.meshgrid(r_1d, c_1d, indexing="ij")
    v_norm = (r_idx / (GRID_ROWS - 1)) - 0.5  # -0.5 top to +0.5 bottom
    u_norm = (c_idx / (GRID_COLS - 1)) - 0.5  # -0.5 left to +0.5 right

    # Blender world: +X right, +Y up (top of page), +Z toward camera
    x3 = u_norm * paper_w
    y3 = -v_norm * paper_h
    lat = _PaperLattice(
        paper_w=paper_w,
        paper_h=paper_h,
        r_idx=r_idx,
        c_idx=c_idx,
        u_norm=u_norm,
        v_norm=v_norm,
        x3=x3,
        y3=y3,
        z3=np.zeros_like(x3),
        c_crease=np.zeros((2, GRID_ROWS, GRID_COLS), dtype=np.float32),
    )

    if mode == "perspective":
        if rng.random() < 0.35:
            bow = rng.uniform(0.0005, 0.0022)
            lat.z3 = bow * np.cos(math.pi * u_norm) * np.cos(math.pi * v_norm)
    elif mode == "origami_fold":
        _apply_origami_fold(lat, rng)
    elif mode == "crumple":
        _apply_crumple(lat, rng, physics_level)
    elif mode == "receipt_curl":
        _apply_receipt_curl(lat, rng)
    elif mode == "book_spread":
        _apply_book_spread(lat, rng, physics_level)

    # Keep sheet resting >= 0 above desk plane (Z=0)
    z3 = lat.z3 - float(np.min(lat.z3)) + 0.0005
    w_3d = np.stack([lat.x3, lat.y3, z3], axis=0).astype(np.float32)

    # Analytical camera projection for --validate-geometry standalone checks
    focal = 1.65
    depth = focal + 0.35 - z3
    u_proj = np.clip((focal * lat.x3 / depth) * 4.2, -0.95, 0.95)
    v_proj = np.clip((focal * (-lat.y3) / depth) * 4.2, -0.95, 0.95)
    g0_uv = np.stack([u_proj, v_proj], axis=0).astype(np.float32)

    return {
        "mode": mode,
        "paper_w": paper_w,
        "paper_h": paper_h,
        "w_3d": w_3d,
        "g0_uv": g0_uv,
        "c_crease": lat.c_crease,
    }


def synthesize_folded_grid(fold_angle_deg: float, fold_row: int = 22) -> dict[str, Any]:
    """Backward-compatible helper matching original --validate-geometry API."""
    theta = math.radians(fold_angle_deg)
    r_1d = np.arange(GRID_ROWS, dtype=np.float32)
    c_1d = np.arange(GRID_COLS, dtype=np.float32)
    r_idx, c_idx = np.meshgrid(r_1d, c_1d, indexing="ij")
    v_norm = (r_idx / (GRID_ROWS - 1)) - 0.5
    u_norm = (c_idx / (GRID_COLS - 1)) - 0.5
    hinge_y = (fold_row / (GRID_ROWS - 1)) - 0.5
    dy = v_norm - hinge_y
    y3 = np.where(r_idx <= fold_row, v_norm, hinge_y + dy * math.cos(theta))
    z3 = np.where(r_idx <= fold_row, 0.0, dy * math.sin(theta))
    x3 = u_norm * 0.72
    depth = 1.65 + 0.35 - z3
    u_proj = np.clip((1.65 * x3 / depth) * 0.75, -0.98, 0.98)
    v_proj = np.clip((1.65 * y3 / depth) * 0.75, -0.98, 0.98)
    c_crease = np.zeros((2, GRID_ROWS, GRID_COLS), dtype=np.float32)
    if abs(fold_angle_deg) > CREASE_ANGLE_THRESHOLD_DEG:
        c_crease[0, fold_row, :] = 1.0
    g0_uv = np.stack([u_proj, v_proj], axis=0).astype(np.float32)
    return {
        "rows": GRID_ROWS,
        "cols": GRID_COLS,
        "fold_angle_deg": fold_angle_deg,
        "fold_row": fold_row,
        "vertices_3d": np.stack([x3, y3, z3], axis=-1).reshape(-1, 3).tolist(),
        "uv_cam": np.stack([u_proj, v_proj], axis=-1).reshape(-1, 2).tolist(),
        "crease_mask": c_crease[0].tolist(),
        "det_j_min": compute_min_mesh_det_j(g0_uv),
    }


def perspective_matrix_blender(
    lens_mm: float,
    *,
    sensor_w: float = 36.0,
    res_x: int = SENSOR_W,
    res_y: int = SENSOR_H,
    clip_start: float = 0.1,
    clip_end: float = 100.0,
) -> np.ndarray:
    """Exact closed-form match for Blender `cam_obj.calc_matrix_camera(depsgraph, x=res_x, y=res_y)`."""
    aspect = float(res_x) / float(res_y)
    fx = (2.0 * float(lens_mm)) / float(sensor_w)
    fy = fx * aspect
    a = -(clip_end + clip_start) / (clip_end - clip_start)
    b = -(2.0 * clip_end * clip_start) / (clip_end - clip_start)
    return np.array(
        [
            [fx, 0.0, 0.0, 0.0],
            [0.0, fy, 0.0, 0.0],
            [0.0, 0.0, a, b],
            [0.0, 0.0, -1.0, 0.0],
        ],
        dtype=np.float64,
    )


def is_val_doc_idx(doc_idx: int) -> bool:
    return (((int(doc_idx) % 8) * 3 + (int(doc_idx) // 8)) % 10) == 9


def _extract_partial_visible_subgrid(
    w_3d: np.ndarray,
    uv_grid: np.ndarray,
    c_crease: np.ndarray,
    *,
    limit: float = 0.992,
    min_frac: float = 0.60,
) -> tuple[np.ndarray, np.ndarray, np.ndarray] | None:
    """Find maximal interior sub-rectangle inside [-limit, limit] and resample cleanly to 65x45."""
    inside = (np.abs(uv_grid[0]) <= limit) & (np.abs(uv_grid[1]) <= limit)
    if np.all(inside):
        return w_3d, uv_grid, c_crease
    r0, r1 = 0, GRID_ROWS - 1
    c0, c1 = 0, GRID_COLS - 1
    min_r = max(12, round(min_frac * (GRID_ROWS - 1)))
    min_c = max(10, round(min_frac * (GRID_COLS - 1)))
    while (r1 - r0) >= min_r and (c1 - c0) >= min_c:
        sub = inside[r0 : r1 + 1, c0 : c1 + 1]
        if bool(np.all(sub)):
            break
        scores = (
            float(np.mean(~sub[0, :])),
            float(np.mean(~sub[-1, :])),
            float(np.mean(~sub[:, 0])),
            float(np.mean(~sub[:, -1])),
        )
        worst = int(np.argmax(scores))
        if scores[worst] <= 0.0:
            r0 += 1
            r1 -= 1
            c0 += 1
            c1 -= 1
        elif worst == 0:
            r0 += 1
        elif worst == 1:
            r1 -= 1
        elif worst == 2:
            c0 += 1
        else:
            c1 -= 1
    if (r1 - r0) < min_r or (c1 - c0) < min_c:
        return None
    if not bool(np.all(inside[r0 : r1 + 1, c0 : c1 + 1])):
        return None

    sub_w = np.transpose(w_3d[:, r0 : r1 + 1, c0 : c1 + 1], (1, 2, 0))
    sub_uv = np.transpose(uv_grid[:, r0 : r1 + 1, c0 : c1 + 1], (1, 2, 0))
    res_w = np.transpose(resize_bilinear_rgb_float(sub_w, GRID_COLS, GRID_ROWS), (2, 0, 1)).astype(
        np.float32
    )
    res_uv = np.transpose(
        resize_bilinear_rgb_float(sub_uv, GRID_COLS, GRID_ROWS), (2, 0, 1)
    ).astype(np.float32)

    rr = np.rint(np.linspace(r0, r1, GRID_ROWS)).astype(np.int64)
    cc = np.rint(np.linspace(c0, c1, GRID_COLS)).astype(np.int64)
    res_c = c_crease[:, rr[:, None], cc[None, :]].astype(np.float32)
    return res_w, res_uv, res_c


def quad_corners_320_from_g0_uv(g0_uv: np.ndarray) -> np.ndarray:
    """Map the 4 portrait [-1, 1] corners of g0_uv back to ordered [TL, TR, BL, BR] in 320x240 sensor coords."""
    corners = np.array(
        [
            g0_uv[:, 0, 0],
            g0_uv[:, 0, -1],
            g0_uv[:, -1, 0],
            g0_uv[:, -1, -1],
        ],
        dtype=np.float64,
    )
    px = np.clip(0.5 * (corners[:, 1] + 1.0) * DOCSEG_W, 0.0, float(DOCSEG_W))
    py = np.clip(0.5 * (1.0 - corners[:, 0]) * DOCSEG_H, 0.0, float(DOCSEG_H))
    pts = [(float(px[k]), float(py[k])) for k in range(4)]
    by_y = sorted(pts, key=lambda p: p[1])
    top2 = sorted(by_y[:2], key=lambda p: p[0])
    bot2 = sorted(by_y[2:], key=lambda p: p[0])
    return np.asarray([top2[0], top2[1], bot2[0], bot2[1]], dtype=np.float32)


def _sample_attempt_camera_pose(
    framing_mode: str, attempt: int, rng: random.Random
) -> tuple[np.ndarray, np.ndarray]:
    scale_t = max(0.20, 1.0 - attempt * 0.09)
    tilt_x = math.radians(rng.uniform(-35.0, 35.0) * scale_t)
    tilt_y = math.radians(rng.uniform(-35.0, 35.0) * scale_t)
    roll_d = math.radians(rng.uniform(-16.0, 16.0) * scale_t)

    if framing_mode == "off_center" and attempt < 7:
        cam_dist = rng.uniform(0.46, 0.64) + attempt * 0.015
        tx = rng.uniform(-0.065, 0.065) * scale_t
        ty = rng.uniform(-0.085, 0.085) * scale_t
    elif framing_mode == "partial_page" and attempt < 5:
        cam_dist = rng.uniform(0.32, 0.42) + attempt * 0.018
        tx = rng.uniform(-0.085, 0.085) * scale_t
        ty = rng.uniform(-0.105, 0.105) * scale_t
    else:
        cam_dist = rng.uniform(0.42, 0.56) + attempt * 0.018
        tx = rng.uniform(-0.022, 0.022) * scale_t
        ty = rng.uniform(-0.022, 0.022) * scale_t

    loc = np.array(
        [
            cam_dist * math.sin(tilt_y),
            -cam_dist * math.sin(tilt_x),
            cam_dist * math.cos(tilt_x) * math.cos(tilt_y),
        ],
        dtype=np.float64,
    )
    target = np.array([tx, ty, 0.0], dtype=np.float64)
    forward = target - loc
    forward /= np.linalg.norm(forward)
    up_hint = np.array([math.cos(roll_d), math.sin(roll_d), 0.0], dtype=np.float64)
    right = np.cross(forward, up_hint)
    right /= np.linalg.norm(right)
    cam_up = np.cross(right, forward)
    cam_up /= np.linalg.norm(cam_up)
    return loc, np.column_stack([right, cam_up, -forward])


def _project_grid_to_portrait_uv(
    pts_grid_h: np.ndarray, pmat: np.ndarray, loc: np.ndarray, rot_mat: np.ndarray
) -> np.ndarray:
    w2c = np.eye(4, dtype=np.float64)
    w2c[:3, :3] = rot_mat.T
    w2c[:3, 3] = -(rot_mat.T @ loc)
    clip = pts_grid_h @ (pmat @ w2c).T
    if np.any(clip[:, 3] <= 1e-4):
        return np.full((2, GRID_ROWS, GRID_COLS), 2.0, dtype=np.float32)
    ndc = clip[:, :2] / clip[:, 3:4]
    uv = (0.5 * ndc + 0.5).reshape(GRID_ROWS, GRID_COLS, 2)
    u_port = (2.0 * uv[..., 1] - 1.0).astype(np.float32)
    v_port = (2.0 * uv[..., 0] - 1.0).astype(np.float32)
    return np.stack([u_port, v_port], axis=0)


def sample_camera_pose_and_labels(
    w_3d: np.ndarray,
    c_crease: np.ndarray,
    rng: random.Random,
    *,
    pmat: np.ndarray,
    scene_idx: int,
) -> dict[str, Any]:
    """Shared deterministic camera pose search (up to +/-35 deg tilt, off-center & partial-page framing).

    Used identically by Blender Cycles `_render_range` and pure-CPU `recompute_scene_labels`.
    """
    framing_mode = rng.choices(
        ("centered", "off_center", "partial_page"), weights=(0.45, 0.40, 0.15), k=1
    )[0]
    pts_grid_3d = np.transpose(w_3d, (1, 2, 0)).reshape(-1, 3).astype(np.float64)
    pts_grid_h = np.concatenate(
        [pts_grid_3d, np.ones((pts_grid_3d.shape[0], 1), dtype=np.float64)], axis=1
    )

    g0_uv: np.ndarray | None = None
    out_w_3d = w_3d.astype(np.float32)
    out_c_crease = c_crease.astype(np.float32)
    det_j_min = -1.0
    final_loc: np.ndarray | None = None
    final_rot: np.ndarray | None = None
    actual_framing = framing_mode

    for attempt in range(10):
        loc, rot_mat = _sample_attempt_camera_pose(framing_mode, attempt, rng)
        uv_grid = _project_grid_to_portrait_uv(pts_grid_h, pmat, loc, rot_mat)
        cand_w, cand_c, cand_uv = w_3d, c_crease, uv_grid
        cand_framing = (
            "centered" if (framing_mode == "partial_page" and attempt >= 5) else framing_mode
        )

        if np.any(np.abs(uv_grid) > 0.992):
            if framing_mode != "partial_page" or attempt >= 5:
                continue
            extracted = _extract_partial_visible_subgrid(
                w_3d, uv_grid, c_crease, limit=0.992, min_frac=0.60
            )
            if extracted is None:
                continue
            cand_w, cand_uv, cand_c = extracted
            cand_framing = "partial_page"

        u_ok = float(cand_uv[0, :, 0].mean()) < float(cand_uv[0, :, -1].mean())
        v_ok = float(cand_uv[1, 0, :].mean()) < float(cand_uv[1, -1, :].mean())
        if not (u_ok and v_ok and check_boundary_injectivity(cand_uv)):
            continue
        dmin = compute_min_mesh_det_j(cand_uv)
        if dmin >= MIN_DET_J:
            g0_uv = np.clip(cand_uv, -1.0, 1.0).astype(np.float32)
            out_w_3d = cand_w.astype(np.float32)
            out_c_crease = cand_c.astype(np.float32)
            det_j_min = float(dmin)
            final_loc, final_rot = loc, rot_mat
            actual_framing = cand_framing
            break

    if g0_uv is None or final_loc is None or final_rot is None:
        final_loc = np.array([0.0, 0.0, 0.52], dtype=np.float64)
        final_rot = np.array([[0.0, 1.0, 0.0], [-1.0, 0.0, 0.0], [0.0, 0.0, 1.0]], dtype=np.float64)
        uv_grid = _project_grid_to_portrait_uv(pts_grid_h, pmat, final_loc, final_rot)
        g0_uv = np.clip(uv_grid, -1.0, 1.0).astype(np.float32)
        det_j_min = float(compute_min_mesh_det_j(g0_uv))
        actual_framing = "centered"
        if det_j_min < MIN_DET_J or not check_boundary_injectivity(g0_uv):
            raise RuntimeError(
                f"Scene {scene_idx} fallback pose failed det_j_min >= {MIN_DET_J}: {det_j_min}"
            )

    decomp = compute_projective_decomposition(g0_uv)
    quad_corners_320 = quad_corners_320_from_g0_uv(g0_uv)
    return {
        "loc": final_loc,
        "rot_mat": final_rot,
        "framing_mode": actual_framing,
        "w_3d": out_w_3d,
        "g0_uv": g0_uv,
        "h_mat": decomp["h_mat"],
        "h_inv": decomp["h_inv"],
        "delta_uv": decomp["delta_uv"],
        "c_crease": out_c_crease,
        "det_j_min": np.float32(det_j_min),
        "quad_corners_320": quad_corners_320,
    }


def split_pool_train_val(items: list[Any]) -> tuple[list[Any], list[Any]]:
    n_val = max(1, len(items) // 5) if len(items) >= 2 else 0
    return items[:-n_val], items[-n_val:]


def build_deterministic_scene_pools(
    docs_count: int,
    *,
    num_hdris: int = 6,
    num_white_surfaces: int = 5,
    num_dark_surfaces: int = 5,
    num_hands: int = 3,
    template_names: tuple[str, ...] = (
        "invoice_receipt",
        "dense_legal_tax",
        "financial_statement",
        "book_spread",
        "barcode_sheet",
        "specimen_id_mrz",
        "annotated_sheet",
        "multilingual_prose",
    ),
) -> dict[str, Any]:
    """Build deterministic split pools matching `render_with_blender` for zero-Blender label replay."""
    corpus_items = [
        {"doc_idx": i, "template": template_names[i % len(template_names)]}
        for i in range(int(docs_count))
    ]
    train_docs = [it for it in corpus_items if not is_val_doc_idx(int(it["doc_idx"]))]
    val_docs = [it for it in corpus_items if is_val_doc_idx(int(it["doc_idx"]))]
    tr_h, va_h = split_pool_train_val(list(range(num_hdris)))
    tr_w, va_w = split_pool_train_val(list(range(num_white_surfaces)))
    tr_d, va_d = split_pool_train_val(list(range(num_dark_surfaces)))
    return {
        "train_docs": train_docs,
        "val_docs": val_docs,
        "train_hdris": tr_h,
        "val_hdris": va_h,
        "train_white": tr_w,
        "val_white": va_w,
        "train_dark": tr_d,
        "val_dark": va_d,
        "hands": list(range(num_hands)),
    }


def recompute_scene_labels(
    scene_idx: int,
    *,
    seed: int = 20261213,
    physics_level: str = "full",
    pools: dict[str, Any] | None = None,
    docs_count: int = 4000,
) -> dict[str, Any]:
    """Pure-CPU deterministic replay of `(w_3d, g0_uv, h_mat, h_inv, delta_uv, c_crease, det_j_min, quad_corners_320)`.

    Reproduces Blender Cycles scene geometry & camera projection to `< 1e-6` UV error (`0.0` crease error)
    without launching Blender or re-rendering pixels.
    """
    if pools is None:
        pools = build_deterministic_scene_pools(docs_count)
    rng = make_scene_rng(derive_seed(seed, scene_idx, "scene"))
    is_val = (scene_idx % 10) == 9
    split = "val" if is_val else "train"
    split_idx = (scene_idx // 10) if is_val else (scene_idx - (scene_idx // 10))
    is_white_neg = (split_idx % 5) < 2

    doc_pool = pools["val_docs"] if is_val else pools["train_docs"]
    doc_entry = rng.choice(doc_pool)
    _ = rng.choice(pools["val_hdris"] if is_val else pools["train_hdris"])
    surf_pool = (
        (pools["val_white"] if is_val else pools["train_white"])
        if is_white_neg
        else (pools["val_dark"] if is_val else pools["train_dark"])
    )
    _ = rng.choice(surf_pool)
    deform_mode = DEFORM_MODES[((split_idx // 5) + split_idx) % len(DEFORM_MODES)]

    # Advance RNG identically to `_render_range` (HDRI rot/strength, Desk UV scale/rot/HSV jitter)
    _ = rng.uniform(0.0, 2.0 * math.pi)
    _ = rng.uniform(0.35, 0.72)
    _ = rng.uniform(1.5, 3.6)
    _ = rng.uniform(1.5, 3.6)
    _ = rng.uniform(0.0, 2.0 * math.pi)
    for _ in range(3):
        rng.uniform(0.0, 1.0)

    geom = synthesize_deformed_grid(deform_mode, rng, physics_level=physics_level)
    w_3d = geom["w_3d"]
    c_crease = geom["c_crease"]

    if physics_level == "full" and rng.random() < 0.45:
        _ = rng.choice(doc_pool)
        _ = rng.uniform(0.04, 0.10)

    is_glossy = (doc_entry.get("template") == "specimen_id_mrz") or (rng.random() < 0.25)
    _ = rng.uniform(0.08, 0.22) if is_glossy else rng.uniform(0.55, 0.85)

    hands = pools["hands"]
    if hands and rng.random() < 0.35:
        _ = rng.choice(hands)
        _ = rng.uniform(-geom["paper_h"] * 0.25, geom["paper_h"] * 0.25)
        _ = rng.uniform(-0.25, 0.25)
        _ = rng.choice((0, 1, 2, 3))
        _ = rng.uniform(0.42, 0.62)

    # Key light (energy, size, lx, ly, lz) + phone occluder
    for _ in range(5):
        rng.uniform(0.0, 1.0)
    _ = rng.random() < 0.55
    lens = rng.uniform(24.0, 38.0)
    pmat = perspective_matrix_blender(lens)

    pose = sample_camera_pose_and_labels(w_3d, c_crease, rng, pmat=pmat, scene_idx=scene_idx)

    return {
        "scene_idx": int(scene_idx),
        "doc_idx": int(doc_entry["doc_idx"]),
        "split": split,
        "is_white_negative": bool(is_white_neg),
        "deform_mode": deform_mode,
        "framing_mode": pose["framing_mode"],
        "w_3d": pose["w_3d"],
        "g0_uv": pose["g0_uv"],
        "h_mat": pose["h_mat"],
        "h_inv": pose["h_inv"],
        "delta_uv": pose["delta_uv"],
        "c_crease": pose["c_crease"],
        "det_j_min": pose["det_j_min"],
        "quad_corners_320": pose["quad_corners_320"],
    }
