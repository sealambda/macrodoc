# SPDX-License-Identifier: MPL-2.0
"""Holdout manifest validation, Rust-parity preprocessing, sample scoring, and A/B reporting.

Pure NumPy/PIL metric and schema helpers used by `eval_real_holdout.py`.
"""

from __future__ import annotations

import math
from dataclasses import dataclass, field
from pathlib import Path
from typing import Any

import numpy as np
from PIL import Image, ImageOps

from macrodoc_dev.cleanroom.core.origami_sensor_ops import (
    DOCSEG_H,
    DOCSEG_OUT_H,
    DOCSEG_OUT_W,
    DOCSEG_W,
    GRID_COLS,
    GRID_ROWS,
    UVDOC_H,
    UVDOC_W,
    pack_docseg_ycrcb_hp,
    resize_bilinear_rgb_float,
    sample_homography_grid,
    sensor_to_portrait_rgb,
    solve_4corner_homography,
)
from macrodoc_dev.cleanroom.train.train_docseg_320 import extract_projective_quad_corners

HOLDOUT_MANIFEST_SCHEMA_VERSION = 1
REQUIRED_SAMPLE_FIELDS = (
    "sample_id",
    "split",
    "sheet_id",
    "capture_session_id",
    "category",
    "photo_path",
    "surface",
    "is_white_negative",
    "deformation",
    "framing",
)


def _normalize_relpath(p: str) -> str:
    return Path(p).as_posix().lstrip("./")


@dataclass
class _SplitIndex:
    by_split: dict[str, list[dict[str, Any]]] = field(
        default_factory=lambda: {"dev": [], "test": []}
    )
    photos: dict[str, set[str]] = field(default_factory=lambda: {"dev": set(), "test": set()})
    sheets: dict[str, set[str]] = field(default_factory=lambda: {"dev": set(), "test": set()})
    sessions: dict[str, set[str]] = field(default_factory=lambda: {"dev": set(), "test": set()})


def _ingest_holdout_sample(
    idx: int,
    sample: object,
    seen_ids: set[str],
    splits: _SplitIndex,
    *,
    manifest_dir: Path | None,
    check_files_exist: bool,
) -> None:
    if not isinstance(sample, dict):
        raise TypeError(f"Sample #{idx} must be an object")
    missing = [k for k in REQUIRED_SAMPLE_FIELDS if k not in sample or sample[k] in (None, "")]
    if missing:
        raise ValueError(f"Sample #{idx} missing required fields: {missing}")

    sid = str(sample["sample_id"])
    if sid in seen_ids:
        raise ValueError(f"Duplicate sample_id '{sid}' in holdout manifest")
    seen_ids.add(sid)

    split = str(sample["split"])
    if split not in ("dev", "test"):
        raise ValueError(f"Sample '{sid}' has invalid split={split!r}; expected 'dev' or 'test'")

    photo_norm = _normalize_relpath(str(sample["photo_path"]))
    if photo_norm in splits.photos[split]:
        raise ValueError(f"Duplicate photo_path '{photo_norm}' within split '{split}'")
    splits.photos[split].add(photo_norm)
    splits.sheets[split].add(str(sample["sheet_id"]))
    splits.sessions[split].add(str(sample["capture_session_id"]))
    splits.by_split[split].append(sample)

    if sample.get("quad_corners_px") is not None:
        qc = np.asarray(sample["quad_corners_px"], dtype=np.float64)
        if qc.shape != (4, 2) or not np.all(np.isfinite(qc)):
            raise ValueError(f"Sample '{sid}' has invalid quad_corners_px (expected finite 4x2)")

    if check_files_exist and manifest_dir is not None:
        p_abs = (manifest_dir / str(sample["photo_path"])).resolve()
        if not p_abs.is_file():
            raise FileNotFoundError(f"Sample '{sid}' photo_path not found: {p_abs}")


def _check_cross_split_leakage(splits: _SplitIndex) -> None:
    photo_overlap = splits.photos["dev"] & splits.photos["test"]
    if photo_overlap:
        raise ValueError(
            f"Cross-split photo_path leakage between dev and test: {sorted(photo_overlap)[:5]}"
        )
    sheet_overlap = splits.sheets["dev"] & splits.sheets["test"]
    if sheet_overlap:
        raise ValueError(
            f"Cross-split sheet_id leakage between dev and test (printed sheets must be disjoint): "
            f"{sorted(sheet_overlap)[:5]}"
        )
    session_overlap = splits.sessions["dev"] & splits.sessions["test"]
    if session_overlap:
        raise ValueError(
            f"Cross-split capture_session_id leakage between dev and test: {sorted(session_overlap)[:5]}"
        )


def _summarize_split(
    split: str,
    splits: _SplitIndex,
    *,
    allow_small_manifest: bool,
) -> dict[str, Any]:
    items = splits.by_split[split]
    n = len(items)
    white_cnt = sum(1 for it in items if bool(it["is_white_negative"]))
    white_frac = (white_cnt / float(n)) if n > 0 else 0.0
    cats = sorted({str(it["category"]) for it in items})
    deforms = sorted({str(it["deformation"]) for it in items})
    surfs = sorted({str(it["surface"]) for it in items})
    framings = sorted({str(it["framing"]) for it in items})
    if not allow_small_manifest:
        if not (80 <= n <= 150):
            raise ValueError(
                f"Split '{split}' has {n} samples; strict 100/100 holdout requires 80..150 "
                "(pass --allow-small-manifest for pilot sets)"
            )
        if white_frac < 0.35:
            raise ValueError(
                f"Split '{split}' white_on_white fraction={white_frac:.3f} < 0.35 minimum"
            )
        if len(cats) < 4:
            raise ValueError(f"Split '{split}' covers only {len(cats)} categories (< 4 required)")
        if len(deforms) < 3:
            raise ValueError(
                f"Split '{split}' covers only {len(deforms)} deformations (< 3 required)"
            )
        if len(surfs) < 3:
            raise ValueError(f"Split '{split}' covers only {len(surfs)} surfaces (< 3 required)")
    return {
        "count": n,
        "white_on_white_count": white_cnt,
        "white_on_white_fraction": round(white_frac, 4),
        "unique_sheets": len(splits.sheets[split]),
        "unique_sessions": len(splits.sessions[split]),
        "categories": cats,
        "deformations": deforms,
        "surfaces": surfs,
        "framings": framings,
    }


def validate_holdout_manifest(
    manifest: dict[str, Any],
    *,
    allow_small_manifest: bool = False,
    manifest_dir: Path | None = None,
    check_files_exist: bool = False,
) -> dict[str, Any]:
    """Validate strict stratified `dev` (~100) vs untouched `test` (~100) holdout schema."""
    if not isinstance(manifest, dict):
        raise TypeError("Holdout manifest root must be a JSON object")
    if int(manifest.get("schema_version", -1)) != HOLDOUT_MANIFEST_SCHEMA_VERSION:
        raise ValueError(
            f"Unsupported holdout manifest schema_version={manifest.get('schema_version')!r}; "
            f"expected {HOLDOUT_MANIFEST_SCHEMA_VERSION}"
        )
    samples = manifest.get("samples")
    if not isinstance(samples, list) or not samples:
        raise ValueError("Holdout manifest must contain a non-empty 'samples' list")

    seen_ids: set[str] = set()
    splits = _SplitIndex()
    for idx, sample in enumerate(samples):
        _ingest_holdout_sample(
            idx,
            sample,
            seen_ids,
            splits,
            manifest_dir=manifest_dir,
            check_files_exist=check_files_exist,
        )
    _check_cross_split_leakage(splits)

    return {
        "schema_version": HOLDOUT_MANIFEST_SCHEMA_VERSION,
        "splits": {
            split: _summarize_split(split, splits, allow_small_manifest=allow_small_manifest)
            for split in ("dev", "test")
        },
    }


def order_quad_tl_tr_bl_br(pts: np.ndarray) -> np.ndarray:
    """Canonicalize 4 corner points to ordered [TL, TR, BL, BR]."""
    arr = [(float(p[0]), float(p[1])) for p in pts]
    by_y = sorted(arr, key=lambda p: p[1])
    top2 = sorted(by_y[:2], key=lambda p: p[0])
    bot2 = sorted(by_y[2:], key=lambda p: p[0])
    return np.asarray([top2[0], top2[1], bot2[0], bot2[1]], dtype=np.float32)


def rasterize_quad_mask(
    corners_tl_tr_bl_br: np.ndarray, out_h: int = DOCSEG_OUT_H, out_w: int = DOCSEG_OUT_W
) -> np.ndarray:
    """Rasterize ordered [TL, TR, BL, BR] quad in 320x240 pixel coords into [out_h, out_w] float32 mask."""
    sx = float(out_w) / float(DOCSEG_W)
    sy = float(out_h) / float(DOCSEG_H)
    tl, tr, bl, br = corners_tl_tr_bl_br.astype(np.float64)
    poly = np.array(
        [
            [tl[0] * sx, tl[1] * sy],
            [tr[0] * sx, tr[1] * sy],
            [br[0] * sx, br[1] * sy],
            [bl[0] * sx, bl[1] * sy],
        ],
        dtype=np.float64,
    )
    xs = np.arange(out_w, dtype=np.float64) + 0.5
    ys = np.arange(out_h, dtype=np.float64) + 0.5
    gx, gy = np.meshgrid(xs, ys)
    # Cross-product convex point-in-quad test (supports both CW and CCW winding)
    signs = []
    for k in range(4):
        a = poly[k]
        b = poly[(k + 1) % 4]
        cross = (b[0] - a[0]) * (gy - a[1]) - (b[1] - a[1]) * (gx - a[0])
        signs.append(cross)
    inside_pos = (signs[0] >= 0.0) & (signs[1] >= 0.0) & (signs[2] >= 0.0) & (signs[3] >= 0.0)
    inside_neg = (signs[0] <= 0.0) & (signs[1] <= 0.0) & (signs[2] <= 0.0) & (signs[3] <= 0.0)
    return (inside_pos | inside_neg).astype(np.float32)


def _rotate_points_ccw90(pts: np.ndarray, src_w: float, src_h: float) -> np.ndarray:
    """Transform pixel coords (x, y) under `np.rot90(img, k=1)` (90 deg CCW: (h,w)->(w,h))."""
    _ = src_h
    out = np.empty_like(pts, dtype=np.float64)
    out[:, 0] = pts[:, 1]
    out[:, 1] = (src_w - 1.0) - pts[:, 0]
    return out


def _rotate_points_cw90(pts: np.ndarray, src_w: float, src_h: float) -> np.ndarray:
    """Transform pixel coords (x, y) under `np.rot90(img, k=-1)` (90 deg CW: (h,w)->(w,h))."""
    _ = src_w
    out = np.empty_like(pts, dtype=np.float64)
    out[:, 0] = (src_h - 1.0) - pts[:, 1]
    out[:, 1] = pts[:, 0]
    return out


def prepare_photo_inputs(
    photo_rgb_u8: np.ndarray,
    *,
    quad_corners_px: np.ndarray | None = None,
    docseg_channels: int = 4,
) -> dict[str, Any]:
    """Build exact Rust-parity DocSeg (landscape 240x320) and UVDoc (portrait 3x736x512) inputs from any photo."""
    h, w, _ = photo_rgb_u8.shape
    is_portrait = h > w

    # 1. Landscape image for DocSeg [240, 320, C]
    if is_portrait:
        land_rgb = np.ascontiguousarray(np.rot90(photo_rgb_u8, k=1))
        land_corners = (
            _rotate_points_ccw90(quad_corners_px, float(w), float(h))
            if quad_corners_px is not None
            else None
        )
    else:
        land_rgb = np.ascontiguousarray(photo_rgb_u8)
        land_corners = quad_corners_px.astype(np.float64) if quad_corners_px is not None else None

    lh, lw, _ = land_rgb.shape
    if int(docseg_channels) == 4:
        docseg_x = pack_docseg_ycrcb_hp(land_rgb)
    else:
        resized = resize_bilinear_rgb_float(land_rgb.astype(np.float32), DOCSEG_W, DOCSEG_H)
        docseg_x = np.clip(resized + 0.5, 0.0, 255.0).astype(np.uint8)

    gt_corners_320 = None
    if land_corners is not None:
        scaled = np.empty((4, 2), dtype=np.float32)
        scaled[:, 0] = np.clip(
            land_corners[:, 0] * (float(DOCSEG_W) / float(lw)), 0.0, float(DOCSEG_W)
        )
        scaled[:, 1] = np.clip(
            land_corners[:, 1] * (float(DOCSEG_H) / float(lh)), 0.0, float(DOCSEG_H)
        )
        gt_corners_320 = order_quad_tl_tr_bl_br(scaled)

    # 2. Portrait image for UVDoc [3, 736, 512] float32 in [0, 1]
    if is_portrait:
        port_resized = resize_bilinear_rgb_float(photo_rgb_u8.astype(np.float32), UVDOC_W, UVDOC_H)
        uvdoc_x = np.clip(
            np.transpose(port_resized, (2, 0, 1)) * np.float32(1.0 / 255.0), 0.0, 1.0
        ).astype(np.float32)
        port_corners = quad_corners_px.astype(np.float64) if quad_corners_px is not None else None
        ph, pw = float(h), float(w)
    else:
        uvdoc_x = sensor_to_portrait_rgb(photo_rgb_u8)
        port_corners = (
            _rotate_points_cw90(quad_corners_px, float(w), float(h))
            if quad_corners_px is not None
            else None
        )
        ph, pw = float(w), float(h)

    gt_planar_g0_uv = None
    if port_corners is not None:
        ordered_p = order_quad_tl_tr_bl_br(port_corners)
        # Convert to [-1, 1] portrait UV coords matching UVDoc g0_uv convention
        tl, tr, bl, br = ordered_p
        uv_corners = np.stack(
            [
                np.array(
                    [
                        2.0 * (pt[0] / max(pw - 1.0, 1.0)) - 1.0,
                        2.0 * (pt[1] / max(ph - 1.0, 1.0)) - 1.0,
                    ]
                )
                for pt in (tl, tr, br, bl)
            ],
            axis=0,
        )
        h_mat = solve_4corner_homography(uv_corners[0], uv_corners[1], uv_corners[2], uv_corners[3])
        if h_mat is not None:
            gt_planar_g0_uv = sample_homography_grid(h_mat, rows=GRID_ROWS, cols=GRID_COLS)

    return {
        "docseg_x": docseg_x,
        "uvdoc_x": uvdoc_x,
        "gt_corners_320": gt_corners_320,
        "gt_planar_g0_uv": gt_planar_g0_uv,
        "is_portrait": is_portrait,
    }


def load_photo_rgb_u8(path: Path) -> np.ndarray:
    with Image.open(path) as im:
        im_t = ImageOps.exif_transpose(im).convert("RGB")
        return np.asarray(im_t, dtype=np.uint8)


def load_binary_mask_120x160(path: Path, *, is_portrait: bool) -> np.ndarray:
    with Image.open(path) as im:
        im_t = ImageOps.exif_transpose(im).convert("L")
        arr = np.asarray(im_t, dtype=np.uint8)
    if is_portrait:
        arr = np.ascontiguousarray(np.rot90(arr, k=1))
    im_r = Image.fromarray(arr).resize((DOCSEG_OUT_W, DOCSEG_OUT_H), Image.Resampling.BILINEAR)
    return (np.asarray(im_r, dtype=np.float32) / 255.0 >= 0.5).astype(np.float32)


def dewarp_rgb_numpy(
    uvdoc_chw: np.ndarray, g0_uv: np.ndarray, out_h: int = 256, out_w: int = 192
) -> np.ndarray:
    """Pure-NumPy bilinear backward sample of portrait RGB [3, H, W] using predicted g0_uv [2, 65, 45]."""
    img_hwc = np.transpose(uvdoc_chw, (1, 2, 0)).astype(np.float32)
    ih, iw, _ = img_hwc.shape
    uv_hwc = np.transpose(g0_uv, (1, 2, 0)).astype(np.float32)
    uv_up = resize_bilinear_rgb_float(uv_hwc, out_w, out_h)
    gx = np.clip((uv_up[..., 0] + 1.0) * 0.5 * (iw - 1.0), 0.0, iw - 1.001)
    gy = np.clip((uv_up[..., 1] + 1.0) * 0.5 * (ih - 1.0), 0.0, ih - 1.001)
    x0 = np.floor(gx).astype(np.int32)
    y0 = np.floor(gy).astype(np.int32)
    x1 = np.minimum(x0 + 1, iw - 1)
    y1 = np.minimum(y0 + 1, ih - 1)
    fx = (gx - x0)[..., None]
    fy = (gy - y0)[..., None]
    top = img_hwc[y0, x0] * (1.0 - fx) + img_hwc[y0, x1] * fx
    bot = img_hwc[y1, x0] * (1.0 - fx) + img_hwc[y1, x1] * fx
    return (top * (1.0 - fy) + bot * fy).astype(np.float32)


def sobel_edge_l1(pred_hwc: np.ndarray, ref_hwc: np.ndarray) -> float:
    """Illumination-robust Sobel gradient L1 between rectified photo and flatbed reference."""
    p_l = (0.299 * pred_hwc[..., 0] + 0.587 * pred_hwc[..., 1] + 0.114 * pred_hwc[..., 2]).astype(
        np.float32
    )
    r_l = (0.299 * ref_hwc[..., 0] + 0.587 * ref_hwc[..., 1] + 0.114 * ref_hwc[..., 2]).astype(
        np.float32
    )
    # Normalize contrast per image so exposure differences do not dominate geometry error
    p_l = (p_l - float(np.mean(p_l))) / max(float(np.std(p_l)), 1e-3)
    r_l = (r_l - float(np.mean(r_l))) / max(float(np.std(r_l)), 1e-3)
    gx_p = p_l[:, 2:] - p_l[:, :-2]
    gy_p = p_l[2:, :] - p_l[:-2, :]
    gx_r = r_l[:, 2:] - r_l[:, :-2]
    gy_r = r_l[2:, :] - r_l[:-2, :]
    return float(np.mean(np.abs(gx_p - gx_r)) + np.mean(np.abs(gy_p - gy_r)))


@dataclass
class DocsegHoldoutAccum:
    all_ious: list[float] = field(default_factory=list)
    white_ious: list[float] = field(default_factory=list)
    corner_errs: list[float] = field(default_factory=list)
    finger_tp: float = 0.0
    finger_fn: float = 0.0
    by_category: dict[str, list[float]] = field(default_factory=dict)
    by_surface: dict[str, list[float]] = field(default_factory=dict)


def score_docseg_sample(
    sample: dict[str, Any],
    manifest_dir: Path,
    prep: dict[str, Any],
    preds: tuple[np.ndarray, np.ndarray, np.ndarray],
    acc: DocsegHoldoutAccum,
) -> None:
    p_doc_pred, d_edge_pred, p_fng_pred = preds
    gt_mask = None
    if sample.get("mask_path"):
        gt_mask = load_binary_mask_120x160(
            manifest_dir / str(sample["mask_path"]), is_portrait=prep["is_portrait"]
        )
    elif prep["gt_corners_320"] is not None:
        gt_mask = rasterize_quad_mask(prep["gt_corners_320"])

    if gt_mask is not None:
        pred_mask = p_doc_pred[0, 0] >= 0.5
        gt_b = gt_mask >= 0.5
        inter = float(np.logical_and(pred_mask, gt_b).sum())
        union = float(np.logical_or(pred_mask, gt_b).sum())
        iou = inter / union if union > 0 else 1.0
        acc.all_ious.append(iou)
        acc.by_category.setdefault(str(sample["category"]), []).append(iou)
        acc.by_surface.setdefault(str(sample["surface"]), []).append(iou)
        if bool(sample["is_white_negative"]):
            acc.white_ious.append(iou)

    if prep["gt_corners_320"] is not None:
        pr_corners = extract_projective_quad_corners(p_doc_pred[0, 0], d_edge_pred[0, 0])
        if pr_corners is not None:
            acc.corner_errs.append(
                float(np.mean(np.linalg.norm(pr_corners - prep["gt_corners_320"], axis=-1)))
            )
        else:
            acc.corner_errs.append(160.0)

    if sample.get("finger_mask_path"):
        gt_fng = (
            load_binary_mask_120x160(
                manifest_dir / str(sample["finger_mask_path"]), is_portrait=prep["is_portrait"]
            )
            >= 0.5
        )
        if np.any(gt_fng):
            pred_fng = p_fng_pred[0, 0] >= 0.5
            acc.finger_tp += float(np.logical_and(pred_fng, gt_fng).sum())
            acc.finger_fn += float(np.logical_and(~pred_fng, gt_fng).sum())


@dataclass
class UvdocHoldoutAccum:
    epe_px_list: list[float] = field(default_factory=list)
    f1_list: list[float] = field(default_factory=list)
    dewarp_sobel_list: list[float] = field(default_factory=list)
    mesh_samples: list[dict[str, Any]] = field(default_factory=list)


def score_uvdoc_sample(
    sample: dict[str, Any],
    manifest_dir: Path,
    prep: dict[str, Any],
    preds: tuple[np.ndarray, np.ndarray, np.ndarray],
    acc: UvdocHoldoutAccum,
) -> None:
    w_pred, g0_pred, c_pred = preds
    gt_uv = None
    if sample.get("gt_g0_uv_path"):
        gt_uv = np.load(manifest_dir / str(sample["gt_g0_uv_path"]), allow_pickle=False).astype(
            np.float32
        )
    elif prep["gt_planar_g0_uv"] is not None and str(sample["deformation"]).startswith(
        ("flat", "perspective")
    ):
        gt_uv = prep["gt_planar_g0_uv"]

    if gt_uv is not None:
        du = (g0_pred[0, 0] - gt_uv[0]) * 0.5 * float(UVDOC_W)
        dv = (g0_pred[0, 1] - gt_uv[1]) * 0.5 * float(UVDOC_H)
        acc.epe_px_list.append(float(np.mean(np.hypot(du, dv))))

    gt_crease = None
    if sample.get("gt_c_crease_path"):
        gt_crease = np.load(
            manifest_dir / str(sample["gt_c_crease_path"]), allow_pickle=False
        ).astype(np.float32)
    elif str(sample["deformation"]).startswith(("flat", "perspective")):
        gt_crease = np.zeros((2, GRID_ROWS, GRID_COLS), dtype=np.float32)

    if gt_crease is not None:
        pred_c = c_pred[0] >= 0.5
        gt_c = gt_crease >= 0.5
        tp = float(np.logical_and(pred_c, gt_c).sum())
        fp = float(np.logical_and(pred_c, ~gt_c).sum())
        fn = float(np.logical_and(~pred_c, gt_c).sum())
        f1 = (
            1.0
            if (tp == 0 and fp == 0 and fn == 0)
            else (0.0 if tp == 0 else (2.0 * tp) / (2.0 * tp + fp + fn))
        )
        acc.f1_list.append(f1)

    if sample.get("flatbed_gt_path"):
        fb_path = manifest_dir / str(sample["flatbed_gt_path"])
        if fb_path.is_file():
            fb_rgb = load_photo_rgb_u8(fb_path).astype(np.float32) * (1.0 / 255.0)
            fb_256 = resize_bilinear_rgb_float(fb_rgb, 192, 256)
            dewarp_256 = dewarp_rgb_numpy(prep["uvdoc_x"], g0_pred[0], out_h=256, out_w=192)
            acc.dewarp_sobel_list.append(sobel_edge_l1(dewarp_256, fb_256))

    entry: dict[str, Any] = {
        "id": str(sample["sample_id"]),
        "width_px": float(UVDOC_W),
        "height_px": float(UVDOC_H),
        "w_3d": w_pred[0].tolist(),
        "g0_uv": g0_pred[0].tolist(),
        "c_crease": c_pred[0].tolist(),
    }
    if gt_uv is not None:
        entry["gt_uv"] = gt_uv.tolist()
    if gt_crease is not None:
        entry["gt_crease"] = gt_crease.tolist()
    acc.mesh_samples.append(entry)


def format_ab_comparison(
    arm_a_name: str,
    arm_a: dict[str, Any],
    arm_b_name: str,
    arm_b: dict[str, Any],
) -> tuple[dict[str, Any], str]:
    """Build structured deltas (Arm B - Arm A) and a compact human-readable A/B report table."""
    specs: list[tuple[str, str, tuple[str, ...], bool]] = [
        # (label, section, path, higher_is_better)
        ("DocSeg Mean IoU", "docseg", ("mean_iou",), True),
        ("DocSeg White-on-White IoU", "docseg", ("white_on_white_iou",), True),
        ("DocSeg Corner Error (px)", "docseg", ("corner_error_px",), False),
        ("DocSeg CPU Latency (ms)", "docseg", ("provider_latency", "cpu", "mean_ms"), False),
        ("DocSeg CoreML Latency (ms)", "docseg", ("provider_latency", "coreml", "mean_ms"), False),
        ("UVDoc EPE (px)", "uvdoc", ("raw_uv_epe_px",), False),
        ("UVDoc Crease F1", "uvdoc", ("raw_crease_f1",), True),
        ("UVDoc Min det(J_G)/det(J_H)", "uvdoc", ("min_det_j",), True),
        ("UVDoc Mesh Pass Rate", "uvdoc", ("mesh_pass_rate",), True),
        ("UVDoc Dewarp Sobel L1", "uvdoc", ("dewarp_sobel_l1",), False),
        ("UVDoc CPU Latency (ms)", "uvdoc", ("provider_latency", "cpu", "mean_ms"), False),
        ("UVDoc CoreML Latency (ms)", "uvdoc", ("provider_latency", "coreml", "mean_ms"), False),
    ]

    def _dig(root: dict[str, Any], sec: str, keys: tuple[str, ...]) -> float | None:
        cur: Any = root.get(sec)
        for k in keys:
            if not isinstance(cur, dict):
                return None
            cur = cur.get(k)
        return float(cur) if isinstance(cur, (int, float)) and math.isfinite(cur) else None

    rows: list[dict[str, Any]] = []
    lines = [
        f"{'Metric':<30} | {arm_a_name:>12} | {arm_b_name:>12} | {'Delta(B-A)':>12} | {'Better':<8}",
        "-" * 86,
    ]
    for label, sec, keys, higher_better in specs:
        va = _dig(arm_a, sec, keys)
        vb = _dig(arm_b, sec, keys)
        if va is None and vb is None:
            continue
        delta = (vb - va) if (va is not None and vb is not None) else None
        winner = "n/a"
        if delta is not None:
            if abs(delta) < 1e-6:
                winner = "tie"
            elif (delta > 0.0) == higher_better:
                winner = arm_b_name
            else:
                winner = arm_a_name
        rows.append(
            {
                "metric": label,
                arm_a_name: va,
                arm_b_name: vb,
                "delta_b_minus_a": round(delta, 4) if delta is not None else None,
                "winner": winner,
            }
        )
        sa = f"{va:.4f}" if va is not None else "n/a"
        sb = f"{vb:.4f}" if vb is not None else "n/a"
        sd = f"{delta:+.4f}" if delta is not None else "n/a"
        lines.append(f"{label:<30} | {sa:>12} | {sb:>12} | {sd:>12} | {winner:<8}")

    return {"arm_a": arm_a_name, "arm_b": arm_b_name, "metrics": rows}, "\n".join(lines)
