# SPDX-License-Identifier: MPL-2.0
"""Pure-NumPy projective homography, Meisters-Olech univalence, and sensor raster tensor ops.

Strictly Python 3.11+ compatible (embedded in Blender 4.5.17 LTS) with stdlib + NumPy only
(optional `scipy.ndimage` acceleration for signed Euclidean distance transforms).
"""

from __future__ import annotations

import importlib
import math
from collections.abc import Callable

import numpy as np


def _load_scipy_edt() -> Callable[[np.ndarray], np.ndarray] | None:
    try:
        mod = importlib.import_module("scipy.ndimage")
    except ImportError:
        return None
    fn = getattr(mod, "distance_transform_edt", None)
    return fn if callable(fn) else None


_scipy_edt = _load_scipy_edt()

GRID_ROWS = 65
GRID_COLS = 45
CREASE_ANGLE_THRESHOLD_DEG = 12.0
MIN_DET_J = 0.15

SENSOR_W = 960
SENSOR_H = 720
DOCSEG_W = 320
DOCSEG_H = 240
DOCSEG_OUT_W = 160
DOCSEG_OUT_H = 120
UVDOC_W = 512
UVDOC_H = 736

DEFORM_MODES = (
    "perspective",
    "origami_fold",
    "crumple",
    "receipt_curl",
    "book_spread",
)


def _orient2d(p0: np.ndarray, p1: np.ndarray, p2: np.ndarray) -> np.ndarray:
    return (p1[..., 0] - p0[..., 0]) * (p2[..., 1] - p0[..., 1]) - (p1[..., 1] - p0[..., 1]) * (
        p2[..., 0] - p0[..., 0]
    )


def _is_valid_positive_homography(h_mat: np.ndarray) -> bool:
    if h_mat.shape != (3, 3) or not np.all(np.isfinite(h_mat)):
        return False
    uv_test = np.array(
        [[0.0, 0.0, 1.0], [1.0, 0.0, 1.0], [1.0, 1.0, 1.0], [0.0, 1.0, 1.0], [0.5, 0.5, 1.0]],
        dtype=np.float64,
    )
    proj = uv_test @ h_mat.T
    if np.any(proj[:, 2] <= 1e-4):
        return False
    pts = proj[:4, :2] / proj[:4, 2:3]
    o1 = float(_orient2d(pts[0], pts[1], pts[2]))
    o2 = float(_orient2d(pts[0], pts[2], pts[3]))
    return o1 > 1e-8 and o2 > 1e-8


def solve_4corner_homography(
    tl: np.ndarray, tr: np.ndarray, br: np.ndarray, bl: np.ndarray
) -> np.ndarray | None:
    """Exact 8-DoF projective homography mapping [0,1]^2 corners (TL, TR, BR, BL) to 2D points."""
    corners = np.asarray([tl, tr, br, bl], dtype=np.float64)
    if corners.shape != (4, 2) or not np.all(np.isfinite(corners)):
        return None
    if float(_orient2d(corners[0], corners[1], corners[2])) <= 1e-8:
        return None
    if float(_orient2d(corners[0], corners[2], corners[3])) <= 1e-8:
        return None
    uv_pts = np.array([[0.0, 0.0], [1.0, 0.0], [1.0, 1.0], [0.0, 1.0]], dtype=np.float64)
    a = np.zeros((8, 8), dtype=np.float64)
    b = np.zeros((8,), dtype=np.float64)
    for i in range(4):
        u, v = uv_pts[i]
        x, y = corners[i]
        a[2 * i] = [u, v, 1.0, 0.0, 0.0, 0.0, -x * u, -x * v]
        b[2 * i] = x
        a[2 * i + 1] = [0.0, 0.0, 0.0, u, v, 1.0, -y * u, -y * v]
        b[2 * i + 1] = y
    try:
        sol = np.linalg.solve(a, b)
    except np.linalg.LinAlgError:
        return None
    h_mat = np.array(
        [[sol[0], sol[1], sol[2]], [sol[3], sol[4], sol[5]], [sol[6], sol[7], 1.0]],
        dtype=np.float64,
    )
    return h_mat if _is_valid_positive_homography(h_mat) else None


def fit_dlt_homography_from_grid(g0_uv: np.ndarray) -> np.ndarray | None:
    """Exact Hartley-normalized 8-DoF projective DLT mirror of `arap_solver.rs::fit_dlt_homography_from_grid`."""
    if g0_uv.ndim != 3 or g0_uv.shape[0] != 2 or not np.all(np.isfinite(g0_uv)):
        return None
    rows, cols = int(g0_uv.shape[1]), int(g0_uv.shape[2])
    if rows < 2 or cols < 2:
        return None
    uv = np.transpose(g0_uv, (1, 2, 0)).astype(np.float64)  # (R, C, 2)
    pts = uv.reshape(-1, 2)
    mx, my = float(np.mean(pts[:, 0])), float(np.mean(pts[:, 1]))
    dx = pts[:, 0] - mx
    dy = pts[:, 1] - my
    rms = max(float(np.sqrt(np.mean(dx * dx + dy * dy))), 1e-4)
    s_xy = math.sqrt(2.0) / rms
    s_uv = 2.0

    v_1d = np.linspace(0.0, 1.0, rows, dtype=np.float64)
    u_1d = np.linspace(0.0, 1.0, cols, dtype=np.float64)
    vv, uu = np.meshgrid(v_1d, u_1d, indexing="ij")
    un = ((uu - 0.5) * s_uv).reshape(-1)
    vn = ((vv - 0.5) * s_uv).reshape(-1)
    xn = dx * s_xy
    yn = dy * s_xy

    n = un.shape[0]
    ones = np.ones(n, dtype=np.float64)
    zeros = np.zeros(n, dtype=np.float64)
    r0 = np.stack([un, vn, ones, zeros, zeros, zeros, -xn * un, -xn * vn], axis=1)
    r1 = np.stack([zeros, zeros, zeros, un, vn, ones, -yn * un, -yn * vn], axis=1)
    ata = r0.T @ r0 + r1.T @ r1
    atb = r0.T @ xn + r1.T @ yn

    try:
        hn = np.linalg.solve(ata, atb)
        hn_m = np.array(
            [[hn[0], hn[1], hn[2]], [hn[3], hn[4], hn[5]], [hn[6], hn[7], 1.0]],
            dtype=np.float64,
        )
        t_uv = np.array(
            [[s_uv, 0.0, -0.5 * s_uv], [0.0, s_uv, -0.5 * s_uv], [0.0, 0.0, 1.0]], dtype=np.float64
        )
        inv_s = 1.0 / s_xy
        t_xy_inv = np.array([[inv_s, 0.0, mx], [0.0, inv_s, my], [0.0, 0.0, 1.0]], dtype=np.float64)
        h_full = t_xy_inv @ hn_m @ t_uv
        denom = float(h_full[2, 2])
        if np.isfinite(denom) and abs(denom) > 1e-12:
            cand = h_full / denom
            if _is_valid_positive_homography(cand):
                return cand
    except np.linalg.LinAlgError:
        pass

    return solve_4corner_homography(uv[0, 0], uv[0, -1], uv[-1, -1], uv[-1, 0])


def sample_homography_grid(
    h_mat: np.ndarray, rows: int = GRID_ROWS, cols: int = GRID_COLS
) -> np.ndarray:
    """Evaluate 3x3 projective homography H across normalized [0,1]^2 -> (2, rows, cols) float32."""
    v_1d = np.linspace(0.0, 1.0, rows, dtype=np.float64)
    u_1d = np.linspace(0.0, 1.0, cols, dtype=np.float64)
    vv, uu = np.meshgrid(v_1d, u_1d, indexing="ij")
    h = np.asarray(h_mat, dtype=np.float64)
    xw = h[0, 0] * uu + h[0, 1] * vv + h[0, 2]
    yw = h[1, 0] * uu + h[1, 1] * vv + h[1, 2]
    w = h[2, 0] * uu + h[2, 1] * vv + h[2, 2]
    w_safe = np.where(np.abs(w) < 1e-6, np.where(w < 0.0, -1e-6, 1e-6), w)
    return np.stack([xw / w_safe, yw / w_safe], axis=0).astype(np.float32)


def compute_projective_decomposition(g0_uv: np.ndarray) -> dict[str, np.ndarray]:
    """Compute exact projective decomposition `G = H + delta` (`h_mat`, `h_inv`, `h_uv`, `delta_uv`)."""
    rows, cols = int(g0_uv.shape[1]), int(g0_uv.shape[2])
    h_mat = fit_dlt_homography_from_grid(g0_uv)
    if h_mat is None:
        h_mat = np.array([[1.6, 0.0, -0.8], [0.0, 1.6, -0.8], [0.0, 0.0, 1.0]], dtype=np.float64)
    h_uv = sample_homography_grid(h_mat, rows=rows, cols=cols)
    delta_uv = (g0_uv.astype(np.float32) - h_uv).astype(np.float32)
    try:
        h_inv = np.linalg.inv(h_mat)
        if abs(float(h_inv[2, 2])) > 1e-8:
            h_inv = h_inv / float(h_inv[2, 2])
    except np.linalg.LinAlgError:
        h_inv = np.eye(3, dtype=np.float64)
    return {
        "h_mat": h_mat.astype(np.float32),
        "h_inv": h_inv.astype(np.float32),
        "h_uv": h_uv,
        "delta_uv": delta_uv,
    }


def compute_min_mesh_det_j(g0_uv: np.ndarray, h_uv: np.ndarray | None = None) -> float:
    """Exact projective `det J_G / det J_H` mirror of `arap_solver.rs::compute_min_mesh_det_j`."""
    if g0_uv.shape != (2, GRID_ROWS, GRID_COLS) or not np.all(np.isfinite(g0_uv)):
        return -1.0
    uv = np.transpose(g0_uv, (1, 2, 0)).astype(np.float64)  # (65, 45, 2)
    if (
        float(_orient2d(uv[0, 0], uv[0, -1], uv[-1, -1])) <= 0.0
        or float(_orient2d(uv[0, 0], uv[-1, -1], uv[-1, 0])) <= 0.0
    ):
        return -1.0

    if h_uv is None:
        h_mat = fit_dlt_homography_from_grid(g0_uv)
        if h_mat is None:
            return -1.0
        h_grid = np.transpose(
            sample_homography_grid(h_mat, GRID_ROWS, GRID_COLS), (1, 2, 0)
        ).astype(np.float64)
    else:
        h_grid = np.transpose(h_uv, (1, 2, 0)).astype(np.float64)

    ref1 = _orient2d(h_grid[:-1, :-1], h_grid[:-1, 1:], h_grid[1:, 1:])
    ref2 = _orient2d(h_grid[:-1, :-1], h_grid[1:, 1:], h_grid[1:, :-1])
    if np.any(ref1 <= 1e-10) or np.any(ref2 <= 1e-10):
        return -1.0

    det1 = _orient2d(uv[:-1, :-1], uv[:-1, 1:], uv[1:, 1:]) / ref1
    det2 = _orient2d(uv[:-1, :-1], uv[1:, 1:], uv[1:, :-1]) / ref2
    if not (np.all(np.isfinite(det1)) and np.all(np.isfinite(det2))):
        return -1.0
    return float(min(np.min(det1), np.min(det2)))


def check_boundary_injectivity(g0_uv: np.ndarray) -> bool:
    """Exact closed perimeter non-self-intersection check matching `arap_solver.rs::check_boundary_injectivity`."""
    if g0_uv.shape != (2, GRID_ROWS, GRID_COLS) or not np.all(np.isfinite(g0_uv)):
        return False
    uv = np.transpose(g0_uv, (1, 2, 0)).astype(np.float64)
    ring = np.concatenate(
        [
            uv[0, :],
            uv[1:, -1],
            uv[-1, -2::-1],
            uv[-2:0:-1, 0],
        ],
        axis=0,
    )
    a1 = ring
    a2 = np.roll(ring, -1, axis=0)
    lens = np.hypot(a2[:, 0] - a1[:, 0], a2[:, 1] - a1[:, 1])
    if not bool(np.all(lens > 1e-5)):
        return False

    # Vectorized segment-segment intersection test across all non-adjacent edge pairs (i, j)
    n = ring.shape[0]
    ii, jj = np.triu_indices(n, k=2)
    keep = ~((ii == 0) & (jj == n - 1))
    ii = ii[keep]
    jj = jj[keep]

    p1 = a1[ii]
    p2 = a2[ii]
    q1 = a1[jj]
    q2 = a2[jj]

    # Bounding-box reject first
    overlap = (
        (np.maximum(p1[:, 0], p2[:, 0]) >= np.minimum(q1[:, 0], q2[:, 0]))
        & (np.maximum(q1[:, 0], q2[:, 0]) >= np.minimum(p1[:, 0], p2[:, 0]))
        & (np.maximum(p1[:, 1], p2[:, 1]) >= np.minimum(q1[:, 1], q2[:, 1]))
        & (np.maximum(q1[:, 1], q2[:, 1]) >= np.minimum(p1[:, 1], p2[:, 1]))
    )
    if not np.any(overlap):
        return True
    p1, p2, q1, q2 = p1[overlap], p2[overlap], q1[overlap], q2[overlap]
    o1 = _orient2d(p1, p2, q1)
    o2 = _orient2d(p1, p2, q2)
    o3 = _orient2d(q1, q2, p1)
    o4 = _orient2d(q1, q2, p2)
    hit = (o1 * o2 <= 0.0) & (o3 * o4 <= 0.0)
    return not bool(np.any(hit))


def pack_docseg_ycrcb_hp(sensor_rgb_u8: np.ndarray) -> np.ndarray:
    """Exact match with frame_plane.rs::downsample_roi_rgb8 + build_docseg_ycrcb_hp."""
    src_h, src_w, _ = sensor_rgb_u8.shape
    sx = np.minimum((np.arange(DOCSEG_W, dtype=np.int64) * src_w) // DOCSEG_W, src_w - 1)
    sy = np.minimum((np.arange(DOCSEG_H, dtype=np.int64) * src_h) // DOCSEG_H, src_h - 1)

    rgb = sensor_rgb_u8[sy[:, None], sx[None, :]].astype(np.int32)
    r, g, b = rgb[..., 0], rgb[..., 1], rgb[..., 2]

    y = np.clip((77 * r + 150 * g + 29 * b) >> 8, 0, 255)
    cb = np.clip(((-43 * r - 85 * g + 128 * b) >> 8) + 128, 0, 255)
    cr = np.clip(((128 * r - 107 * g - 21 * b) >> 8) + 128, 0, 255)
    yn = np.empty_like(y)
    yn[:-1, :] = y[1:, :]
    yn[-1, :] = y[-1, :]
    hp = np.clip(np.abs(y - yn) * 4, 0, 255)

    return np.stack([y, cb, cr, hp], axis=-1).astype(np.uint8)


_BILIN_CACHE: dict[
    tuple[int, int, int, int],
    tuple[np.ndarray, np.ndarray, np.ndarray, np.ndarray, np.ndarray, np.ndarray],
] = {}
_EDT_D2_CACHE: dict[int, np.ndarray] = {}


def _get_bilinear_tables(
    src_h: int, src_w: int, dst_h: int, dst_w: int
) -> tuple[np.ndarray, np.ndarray, np.ndarray, np.ndarray, np.ndarray, np.ndarray]:
    key = (src_h, src_w, dst_h, dst_w)
    cached = _BILIN_CACHE.get(key)
    if cached is not None:
        return cached
    gx = np.linspace(0.0, src_w - 1.0, dst_w, dtype=np.float32)
    gy = np.linspace(0.0, src_h - 1.0, dst_h, dtype=np.float32)
    x0 = np.floor(gx).astype(np.int32)
    y0 = np.floor(gy).astype(np.int32)
    x1 = np.minimum(x0 + 1, src_w - 1)
    y1 = np.minimum(y0 + 1, src_h - 1)
    fx = (gx - x0)[None, :, None]
    fy = (gy - y0)[:, None, None]
    cached = (y0, y1, x0, x1, fy, fx)
    _BILIN_CACHE[key] = cached
    return cached


def resize_bilinear_rgb_float(img_hwc: np.ndarray, dst_w: int, dst_h: int) -> np.ndarray:
    """Pure-NumPy cached separable bilinear resize of (H, W, C) -> float32 (dst_h, dst_w, C)."""
    src_h, src_w, _ = img_hwc.shape
    y0, y1, x0, x1, fy, fx = _get_bilinear_tables(src_h, src_w, dst_h, dst_w)
    # Separable 2-pass bilinear is algebraically identical to 2D bilinear with ~3x fewer gathers.
    h_pass = img_hwc[:, x0, :] * (np.float32(1.0) - fx) + img_hwc[:, x1, :] * fx
    return (h_pass[y0] * (np.float32(1.0) - fy) + h_pass[y1] * fy).astype(np.float32, copy=False)


def sensor_to_portrait_rgb(sensor_rgb_u8: np.ndarray) -> np.ndarray:
    """Rotates landscape camera sensor frame 90-deg CW to portrait and resizes to [3, 736, 512] float32."""
    portrait_u8 = np.rot90(sensor_rgb_u8, k=-1)
    resized = resize_bilinear_rgb_float(portrait_u8, UVDOC_W, UVDOC_H)
    return np.clip(np.transpose(resized, (2, 0, 1)) * np.float32(1.0 / 255.0), 0.0, 1.0).astype(
        np.float32
    )


def sensor_to_portrait_rgb_u8(sensor_rgb_u8: np.ndarray) -> np.ndarray:
    """Rotates landscape camera sensor frame 90-deg CW to portrait and resizes to [3, 736, 512] uint8."""
    portrait_u8 = np.rot90(sensor_rgb_u8, k=-1)
    resized = resize_bilinear_rgb_float(portrait_u8, UVDOC_W, UVDOC_H)
    chw = np.transpose(resized, (2, 0, 1))
    return np.clip(chw + np.float32(0.5), 0.0, 255.0).astype(np.uint8)


def sensor_to_unshaded_u8(
    diffcol_rgb_u8: np.ndarray, out_h: int = 256, out_w: int = 192
) -> np.ndarray:
    """Rotates landscape camera DiffCol frame 90-deg CW to portrait and resizes to [3, 256, 192] uint8."""
    portrait_u8 = np.rot90(diffcol_rgb_u8, k=-1)
    resized = resize_bilinear_rgb_float(portrait_u8, out_w, out_h)
    chw = np.transpose(resized, (2, 0, 1))
    return np.clip(chw + np.float32(0.5), 0.0, 255.0).astype(np.uint8)


def _edt_1d_rows(f: np.ndarray) -> np.ndarray:
    n = f.shape[1]
    d2 = _EDT_D2_CACHE.get(n)
    if d2 is None:
        idx = np.arange(n, dtype=np.float32)
        d2 = (idx[:, None] - idx[None, :]) ** 2
        _EDT_D2_CACHE[n] = d2
    return np.min(d2[None, :, :] + f[:, None, :], axis=2)


def compute_signed_edge_distance(p_doc: np.ndarray) -> np.ndarray:
    """Computes exact normalized signed Euclidean distance to document boundary on 120x160 grid."""
    h, w = p_doc.shape
    mask = p_doc >= 0.5
    padded = np.pad(mask, 1, mode="constant", constant_values=False)
    edge = (
        (padded[1:-1, 1:-1] != padded[:-2, 1:-1])
        | (padded[1:-1, 1:-1] != padded[2:, 1:-1])
        | (padded[1:-1, 1:-1] != padded[1:-1, :-2])
        | (padded[1:-1, 1:-1] != padded[1:-1, 2:])
    )
    if not np.any(edge):
        return np.zeros((h, w), dtype=np.float32)
    if _scipy_edt is not None:
        dist = np.asarray(_scipy_edt(~edge), dtype=np.float32) / float(max(h, w))
    else:
        # Exact O(H*W) 1D horizontal pass followed by cached vertical squared-distance envelope.
        inf = np.int32(1_000_000)
        d_col = np.empty((h, w), dtype=np.int32)
        cur = np.full(h, inf, dtype=np.int32)
        for x in range(w):
            cur = np.where(edge[:, x], 0, cur + 1)
            d_col[:, x] = cur
        cur = np.full(h, inf, dtype=np.int32)
        for x in range(w - 1, -1, -1):
            cur = np.where(edge[:, x], 0, cur + 1)
            d_col[:, x] = np.minimum(d_col[:, x], cur)
        g1 = np.where(d_col >= inf // 2, np.float32(1e12), d_col.astype(np.float32) ** 2)
        d2 = _edt_1d_rows(g1.T).T
        dist = np.sqrt(d2, dtype=np.float32) / float(max(h, w))
    sdf = np.where(mask, dist, -dist)
    return np.clip(sdf, -1.0, 1.0).astype(np.float32)
