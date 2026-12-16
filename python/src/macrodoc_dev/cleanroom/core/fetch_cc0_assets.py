#!/usr/bin/env python3
# SPDX-License-Identifier: MPL-2.0
"""Fetch and verify SHA-256-pinned Poly Haven CC0-1.0 HDRIs, PBR counter textures,
and deterministic clean-room CC0-1.0 static margin thumb/hand .obj meshes.
"""

from __future__ import annotations

import argparse
import hashlib
import json
import math
import os
import subprocess
from pathlib import Path
from typing import Any

from macrodoc_dev.cleanroom.core.cc0_asset_catalog import (
    POLYHAVEN_2K_HDRI_MD5,
    POLYHAVEN_2K_TEXTURE_MD5,
    POLYHAVEN_API_BASE,
    POLYHAVEN_EXPANSION_HDRIS,
    POLYHAVEN_EXPANSION_TEXTURES,
    POLYHAVEN_HDRIS,
    POLYHAVEN_TEXTURES,
)
from macrodoc_dev.cleanroom.core.ml_pipeline_common import (
    BANNED_PROVENANCE_TOKENS,
    atomic_write_json,
    repo_root,
)
from macrodoc_dev.paths import cleanroom_data_dir


def _fetch_json_url(url: str) -> dict[str, Any]:
    res = subprocess.run(
        [
            "curl",
            "-fsSL",
            "--retry",
            "3",
            "--connect-timeout",
            "20",
            "-A",
            "Macrodoc-CleanRoom-ML/2.0",
            url,
        ],
        capture_output=True,
        text=True,
        check=True,
    )
    return json.loads(res.stdout)


def sync_polyhaven_expansion_catalog(
    assets_dir: Path,
    *,
    res: str,
    lock_json_path: Path,
    lock_sha_path: Path,
) -> dict[str, Any]:
    """Query Poly Haven public API for Wave-B2 expansion assets, verify CC0-1.0 & MD5,
    download into `assets_dir`, and atomically write pinned lockfiles (no fabricated hashes)."""
    synced_hdris: list[dict[str, Any]] = []
    synced_textures: list[dict[str, Any]] = []
    sha_entries: dict[str, str] = {}

    for item in POLYHAVEN_EXPANSION_HDRIS:
        hid = item["id"]
        files_meta = _fetch_json_url(f"{POLYHAVEN_API_BASE}/files/{hid}")
        hdr_entry = files_meta.get("hdri", {}).get(res, {}).get("hdr")
        if not isinstance(hdr_entry, dict) or not hdr_entry.get("url") or not hdr_entry.get("md5"):
            raise RuntimeError(f"Poly Haven API missing {res} HDRI metadata for {hid}")
        relpath = f"hdris/{hid}_{res}.hdr"
        target = assets_dir / relpath
        download_with_curl(str(hdr_entry["url"]), target, expected_md5=str(hdr_entry["md5"]))
        sha, md5 = digest_file(target)
        sha_entries[relpath] = sha
        synced_hdris.append(
            {
                "id": hid,
                "relpath": relpath,
                "url": str(hdr_entry["url"]),
                "md5": md5,
                "sha256": sha,
                "spdx": "CC0-1.0",
            }
        )

    for tex in POLYHAVEN_EXPANSION_TEXTURES:
        tid = str(tex["id"])
        files_meta = _fetch_json_url(f"{POLYHAVEN_API_BASE}/files/{tid}")
        maps_out: dict[str, list[str]] = {}
        for map_kind, api_keys in (
            ("diff", ("Diffuse", "diff", "col", "col_1", "coll1", "col1")),
            ("rough", ("Rough", "rough", "arm")),
            ("nor_gl", ("nor_gl", "Normal")),
        ):
            chosen = None
            for k in api_keys:
                node = files_meta.get(k, {}).get(res, {}).get("jpg")
                if isinstance(node, dict) and node.get("url") and node.get("md5"):
                    chosen = node
                    break
            if chosen is None:
                raise RuntimeError(
                    f"Poly Haven API missing {res} jpg map '{map_kind}' for texture '{tid}'"
                )
            relpath = f"textures/{tid}/{tid}_{map_kind}_{res}.jpg"
            target = assets_dir / relpath
            download_with_curl(str(chosen["url"]), target, expected_md5=str(chosen["md5"]))
            sha, md5 = digest_file(target)
            sha_entries[relpath] = sha
            maps_out[map_kind] = [relpath, str(chosen["url"]), md5, sha]
        synced_textures.append(
            {
                "id": tid,
                "category": str(tex["category"]),
                "is_white_negative": bool(tex["is_white_negative"]),
                "spdx": "CC0-1.0",
                "maps": maps_out,
            }
        )

    payload = {
        "schema_version": 1,
        "resolution": res,
        "source": "Poly Haven (https://polyhaven.com)",
        "license_policy": "CC0-1.0 only",
        "hdris": synced_hdris,
        "textures": synced_textures,
    }
    assert_clean_provenance(payload)
    atomic_write_json(lock_json_path, payload)
    sha_lines = [
        # REUSE-IgnoreStart
        "# SPDX-License-Identifier: CC0-1.0",
        # REUSE-IgnoreEnd
        f"# Pinned SHA-256 digests for MacroDoc-Synth3D-CC0 Wave-B2 expansion Poly Haven ({res}) assets",
    ]
    sha_lines.extend(f"{sha_entries[rel]}  {rel}" for rel in sorted(sha_entries))
    lock_sha_path.write_text("\n".join(sha_lines) + "\n", encoding="utf-8")
    return payload


def load_verified_extra_manifest(
    manifest_path: Path, expected_res: str
) -> tuple[list[dict[str, Any]], list[dict[str, Any]], dict[str, str]]:
    """Load an explicit verified CC0-1.0 expansion manifest JSON with pinned MD5 + SHA-256."""
    data = json.loads(manifest_path.read_text(encoding="utf-8"))
    assert_clean_provenance(data)
    if str(data.get("resolution", expected_res)) != expected_res:
        raise SystemExit(
            f"FAIL: extra manifest {manifest_path} has resolution={data.get('resolution')!r}, expected {expected_res!r}"
        )
    extra_hdris: list[dict[str, Any]] = []
    extra_textures: list[dict[str, Any]] = []
    extra_shas: dict[str, str] = {}

    for h in data.get("hdris", []):
        if h.get("spdx") != "CC0-1.0":
            raise SystemExit(f"FAIL: non-CC0-1.0 HDRI in {manifest_path}: {h}")
        if len(str(h.get("sha256", ""))) != 64 or len(str(h.get("md5", ""))) != 32:
            raise SystemExit(f"FAIL: unpinned HDRI hash in {manifest_path}: {h.get('id')}")
        extra_shas[str(h["relpath"])] = str(h["sha256"])
        extra_hdris.append(h)

    for t in data.get("textures", []):
        if t.get("spdx") != "CC0-1.0":
            raise SystemExit(f"FAIL: non-CC0-1.0 texture in {manifest_path}: {t}")
        maps_norm: dict[str, tuple[str, str, str]] = {}
        for mkind, entry in t.get("maps", {}).items():
            if not isinstance(entry, list) or len(entry) < 4:
                raise SystemExit(
                    f"FAIL: texture {t.get('id')}.{mkind} missing [relpath, url, md5, sha256]"
                )
            rel, url, md5, sha = str(entry[0]), str(entry[1]), str(entry[2]), str(entry[3])
            if len(sha) != 64 or len(md5) != 32:
                raise SystemExit(f"FAIL: unpinned texture hash for {t.get('id')}.{mkind}")
            extra_shas[rel] = sha
            maps_norm[mkind] = (rel, url, md5)
        extra_textures.append(
            {
                "id": str(t["id"]),
                "category": str(t["category"]),
                "is_white_negative": bool(t["is_white_negative"]),
                "spdx": "CC0-1.0",
                "maps": maps_norm,
            }
        )
    return extra_hdris, extra_textures, extra_shas


def digest_file(path: Path) -> tuple[str, str]:
    h_sha = hashlib.sha256()
    h_md5 = hashlib.md5(usedforsecurity=False)
    with path.open("rb") as f:
        while True:
            chunk = f.read(65536)
            if not chunk:
                break
            h_sha.update(chunk)
            h_md5.update(chunk)
    return h_sha.hexdigest(), h_md5.hexdigest()


def _sample_tube_spine(
    pts: list[tuple[float, float, float, float, float]],
    rings: int,
    mirror_x: bool,
) -> list[tuple[float, float, float, float, float]]:
    samples: list[tuple[float, float, float, float, float]] = []
    n_seg = len(pts) - 1
    for i in range(rings):
        t_all = i / max(rings - 1, 1)
        seg_f = min(t_all * n_seg, n_seg - 1e-6)
        s_idx = int(seg_f)
        lt = seg_f - s_idx
        p0, p1 = pts[s_idx], pts[s_idx + 1]
        cx = p0[0] + (p1[0] - p0[0]) * lt
        cy = p0[1] + (p1[1] - p0[1]) * lt
        cz = p0[2] + (p1[2] - p0[2]) * lt
        rx = p0[3] + (p1[3] - p0[3]) * lt
        rz = p0[4] + (p1[4] - p0[4]) * lt
        if i == rings - 1:
            rx *= 0.12
            rz *= 0.12
        elif i > rings - 4:
            cap = math.cos(((i - (rings - 4)) / 3.0) * (math.pi * 0.45))
            rx *= cap
            rz *= cap
        if mirror_x:
            cx = -cx
        samples.append((cx, cy, cz, rx, rz))
    return samples


def _append_lofted_tube(
    pts: list[tuple[float, float, float, float, float]],
    rings: int,
    slices: int,
    mirror_x: bool,
    verts: list[tuple[float, float, float]],
    uvs: list[tuple[float, float]],
    faces: list[tuple[int, int, int]],
) -> None:
    base_idx = len(verts) + 1
    samples = _sample_tube_spine(pts, rings, mirror_x)
    for r_i, (cx, cy, cz, rx, rz) in enumerate(samples):
        v_coord = r_i / max(rings - 1, 1)
        for s_i in range(slices):
            ang = (2.0 * math.pi * s_i) / slices
            u_coord = s_i / slices
            z_scale = 0.85 if math.sin(ang) < 0.0 else 1.0
            verts.append((cx + rx * math.cos(ang), cy, cz + rz * z_scale * math.sin(ang)))
            uvs.append((u_coord, v_coord))

    for r_i in range(rings - 1):
        for s_i in range(slices):
            s_next = (s_i + 1) % slices
            a = base_idx + r_i * slices + s_i
            b = base_idx + r_i * slices + s_next
            c = base_idx + (r_i + 1) * slices + s_next
            d = base_idx + (r_i + 1) * slices + s_i
            faces.append((a, b, c))
            faces.append((a, c, d))

    prox_center = len(verts) + 1
    p_first = samples[0]
    verts.append((p_first[0], p_first[1], p_first[2]))
    uvs.append((0.5, 0.0))
    faces.extend(
        (prox_center, base_idx + (s_i + 1) % slices, base_idx + s_i) for s_i in range(slices)
    )

    dist_center = len(verts) + 1
    p_last = samples[-1]
    verts.append((p_last[0], p_last[1], p_last[2]))
    uvs.append((0.5, 1.0))
    last_ring = base_idx + (rings - 1) * slices
    faces.extend(
        (dist_center, last_ring + s_i, last_ring + (s_i + 1) % slices) for s_i in range(slices)
    )


def build_lofted_digit_obj(
    name: str,
    spine_pts: list[tuple[float, float, float, float, float]],
    rings: int = 24,
    slices: int = 20,
    mirror_x: bool = False,
    secondary_branch: list[tuple[float, float, float, float, float]] | None = None,
) -> str:
    """Builds a clean-room parametric static CC0-1.0 margin thumb/finger .obj mesh.

    Each spine entry is (x, y, z, rx, rz) in meters relative to document margin.
    """
    verts: list[tuple[float, float, float]] = []
    uvs: list[tuple[float, float]] = []
    faces: list[tuple[int, int, int]] = []

    _append_lofted_tube(spine_pts, rings, slices, mirror_x, verts, uvs, faces)
    if secondary_branch is not None:
        _append_lofted_tube(secondary_branch, rings, slices, mirror_x, verts, uvs, faces)

    lines = [
        f"# Macrodoc Clean-Room Static Margin Hand Mesh: {name}",
        "# License: CC0-1.0",
        f"o {name}",
    ]
    lines.extend(f"v {vx:.6f} {vy:.6f} {vz:.6f}" for vx, vy, vz in verts)
    lines.extend(f"vt {u_c:.6f} {v_c:.6f}" for u_c, v_c in uvs)
    lines.extend(f"f {i1}/{i1} {i2}/{i2} {i3}/{i3}" for i1, i2, i3 in faces)
    lines.append("")
    return "\n".join(lines)


def generate_static_cc0_hand_meshes(assets_dir: Path) -> list[dict]:
    hands_dir = assets_dir / "hands"
    hands_dir.mkdir(parents=True, exist_ok=True)

    thumb_right_pts = [
        (-0.045, -0.020, 0.018, 0.019, 0.016),
        (-0.025, -0.012, 0.015, 0.015, 0.013),
        (-0.008, -0.004, 0.012, 0.012, 0.010),
        (0.006, 0.002, 0.010, 0.0105, 0.009),
        (0.018, 0.006, 0.0085, 0.009, 0.0075),
    ]
    index_pts = [
        (-0.050, 0.025, 0.020, 0.017, 0.015),
        (-0.028, 0.022, 0.016, 0.012, 0.011),
        (-0.008, 0.018, 0.012, 0.010, 0.009),
        (0.010, 0.014, 0.009, 0.0085, 0.0075),
        (0.022, 0.011, 0.0075, 0.0075, 0.0065),
    ]
    specs = [
        ("margin_thumb_left", "hands/margin_thumb_left.obj", thumb_right_pts, False, None),
        ("margin_thumb_right", "hands/margin_thumb_right.obj", thumb_right_pts, True, None),
        ("margin_pinch_grip", "hands/margin_pinch_grip.obj", thumb_right_pts, False, index_pts),
    ]

    records = []
    for name, relpath, pts, mirror_x, branch in specs:
        out_path = assets_dir / relpath
        content = build_lofted_digit_obj(
            name=name,
            spine_pts=pts,
            mirror_x=mirror_x,
            secondary_branch=branch,
        )
        out_path.write_text(content, encoding="utf-8")
        sha, md5 = digest_file(out_path)
        records.append(
            {
                "id": name,
                "relpath": relpath,
                "source": "Macrodoc clean-room parametric lofted geometry",
                "spdx": "CC0-1.0",
                "sha256": sha,
                "md5": md5,
                "bytes": out_path.stat().st_size,
            }
        )
    return records


def load_pinned_sha256(sha_file: Path) -> dict[str, str]:
    if not sha_file.is_file():
        return {}
    mapping: dict[str, str] = {}
    for raw_line in sha_file.read_text(encoding="utf-8").splitlines():
        stripped = raw_line.strip()
        if not stripped or stripped.startswith("#"):
            continue
        parts = stripped.split()
        if len(parts) >= 2:
            mapping[parts[1]] = parts[0]
    return mapping


def download_with_curl(url: str, dest: Path, expected_md5: str | None = None) -> None:
    dest.parent.mkdir(parents=True, exist_ok=True)
    tmp = dest.with_name(f"{dest.name}.part.{os.getpid()}")
    if tmp.exists():
        tmp.unlink()
    try:
        subprocess.run(
            ["curl", "-fsSL", "--retry", "3", "--retry-delay", "2", "-o", str(tmp), url],
            check=True,
        )
        if expected_md5 is not None:
            _, actual_md5 = digest_file(tmp)
            if actual_md5 != expected_md5:
                raise RuntimeError(
                    f"MD5 mismatch for {url}: expected {expected_md5}, got {actual_md5}"
                )
        tmp.replace(dest)
    finally:
        if tmp.exists():
            tmp.unlink()


def assert_clean_provenance(payload: dict) -> None:
    serialized = json.dumps(payload).lower()
    for tok in BANNED_PROVENANCE_TOKENS:
        if tok in serialized:
            raise ValueError(f"Banned provenance token detected: {tok}")


def _build_asset_arg_parser() -> argparse.ArgumentParser:
    parser = argparse.ArgumentParser(
        description="Fetch and verify Poly Haven CC0-1.0 + static hand assets"
    )
    parser.add_argument(
        "--out-dir",
        type=Path,
        default=repo_root() / ".direnv" / "datasets" / "cc0-assets",
        help="Destination directory under .direnv/datasets/cc0-assets",
    )
    parser.add_argument(
        "--res",
        choices=("1k", "2k"),
        default="1k",
        help="Poly Haven asset resolution ('1k' default local/offline, '2k' for Colab GPU training)",
    )
    parser.add_argument(
        "--sha256-file",
        type=Path,
        default=None,
        help="Pinned SHA-256 manifest file (defaults to cc0_assets.sha256 or cc0_assets_2k.sha256 by --res)",
    )
    parser.add_argument(
        "--provenance-file",
        type=Path,
        default=cleanroom_data_dir() / "cc0_provenance.json",
        help="Provenance metadata JSON path",
    )
    parser.add_argument(
        "--bootstrap-pins",
        action="store_true",
        help="Verify Poly Haven MD5s and write pinned SHA-256 + provenance files",
    )
    parser.add_argument(
        "--check-only",
        action="store_true",
        help="Verify existing files against pinned SHA-256 manifest without downloading",
    )
    parser.add_argument(
        "--catalog",
        choices=("core", "expanded"),
        default="core",
        help="Asset catalog tier ('core' uses repo-pinned 6 HDRIs / 10 surfaces; 'expanded' adds synced Wave-B2 lockfile)",
    )
    parser.add_argument(
        "--extra-manifest",
        type=Path,
        default=None,
        help="Optional explicit verified CC0-1.0 expansion manifest JSON (with pinned MD5 + SHA-256)",
    )
    parser.add_argument(
        "--sync-catalog",
        action="store_true",
        help="Online: query Poly Haven public API, verify CC0-1.0 & MD5, download Wave-B2 expansion assets, and write pinned lockfiles",
    )
    parser.add_argument(
        "--dry-run",
        "--print-catalog",
        dest="dry_run",
        action="store_true",
        help="Offline catalog & provenance summary without downloading or modifying files",
    )
    return parser


def _print_dry_run_catalog(args: argparse.Namespace, default_expanded_json: Path) -> int:
    core_white = sum(1 for t in POLYHAVEN_TEXTURES if t["is_white_negative"])
    exp_white = sum(1 for t in POLYHAVEN_EXPANSION_TEXTURES if t["is_white_negative"])
    summary = {
        "resolution": args.res,
        "catalog": args.catalog,
        "core_pinned": {
            "hdris": len(POLYHAVEN_HDRIS),
            "surfaces": len(POLYHAVEN_TEXTURES),
            "white_negative_surfaces": core_white,
            "white_negative_fraction": round(core_white / len(POLYHAVEN_TEXTURES), 4),
            "static_hand_meshes": 3,
        },
        "wave_b2_expansion_catalog": {
            "hdris": len(POLYHAVEN_EXPANSION_HDRIS),
            "surfaces": len(POLYHAVEN_EXPANSION_TEXTURES),
            "white_negative_surfaces": exp_white,
            "combined_hdris": len(POLYHAVEN_HDRIS) + len(POLYHAVEN_EXPANSION_HDRIS),
            "combined_surfaces": len(POLYHAVEN_TEXTURES) + len(POLYHAVEN_EXPANSION_TEXTURES),
            "combined_white_negative_fraction": round(
                (core_white + exp_white)
                / (len(POLYHAVEN_TEXTURES) + len(POLYHAVEN_EXPANSION_TEXTURES)),
                4,
            ),
            "expanded_lockfile_present": default_expanded_json.is_file(),
            "expanded_lockfile_path": str(default_expanded_json),
        },
    }
    assert_clean_provenance(summary)
    print(json.dumps(summary, indent=2))
    return 0


def _ensure_remote_asset(
    assets_dir: Path,
    pinned: dict[str, str],
    *,
    relpath: str,
    url: str,
    expected_md5: str,
    extra: dict,
    check_only: bool,
) -> dict:
    target = assets_dir / relpath
    expected_sha = pinned.get(relpath)

    if target.is_file():
        sha, md5 = digest_file(target)
        if expected_sha and sha != expected_sha:
            if check_only:
                raise SystemExit(
                    f"FAIL: SHA-256 mismatch for {relpath}: expected {expected_sha}, got {sha}"
                )
            target.unlink()
        elif md5 != expected_md5:
            if check_only:
                raise SystemExit(
                    f"FAIL: MD5 mismatch for {relpath}: expected {expected_md5}, got {md5}"
                )
            target.unlink()

    if not target.is_file():
        if check_only:
            raise SystemExit(f"FAIL: missing asset {target}")
        print(f"Fetching CC0-1.0 asset: {relpath}")
        download_with_curl(url, target, expected_md5=expected_md5)

    sha, md5 = digest_file(target)
    if expected_sha and sha != expected_sha:
        raise SystemExit(
            f"FAIL: SHA-256 mismatch for {relpath}: expected {expected_sha}, got {sha}"
        )
    if md5 != expected_md5:
        raise SystemExit(f"FAIL: MD5 mismatch for {relpath}: expected {expected_md5}, got {md5}")

    return {
        "relpath": relpath,
        "url": url,
        "md5": md5,
        "sha256": sha,
        "bytes": target.stat().st_size,
        **extra,
    }


def _collect_all_asset_records(
    assets_dir: Path,
    pinned: dict[str, str],
    *,
    res: str,
    check_only: bool,
    extra_hdris: list[dict[str, Any]],
    extra_textures: list[dict[str, Any]],
) -> tuple[list[dict], list[dict]]:
    all_records: list[dict] = []
    for hdri in POLYHAVEN_HDRIS:
        hid = hdri["id"]
        if res == "2k":
            relpath = f"hdris/{hid}_2k.hdr"
            url = f"https://dl.polyhaven.org/file/ph-assets/HDRIs/hdr/2k/{hid}_2k.hdr"
            md5 = POLYHAVEN_2K_HDRI_MD5[hid]
        else:
            relpath, url, md5 = hdri["relpath"], hdri["url"], hdri["md5"]
        all_records.append(
            _ensure_remote_asset(
                assets_dir,
                pinned,
                relpath=relpath,
                url=url,
                expected_md5=md5,
                extra={
                    "id": hid,
                    "kind": "hdri",
                    "resolution": res,
                    "source": "Poly Haven",
                    "spdx": hdri["spdx"],
                },
                check_only=check_only,
            )
        )

    all_records.extend(
        _ensure_remote_asset(
            assets_dir,
            pinned,
            relpath=str(hdri["relpath"]),
            url=str(hdri["url"]),
            expected_md5=str(hdri["md5"]),
            extra={
                "id": str(hdri["id"]),
                "kind": "hdri",
                "resolution": res,
                "source": "Poly Haven",
                "spdx": "CC0-1.0",
            },
            check_only=check_only,
        )
        for hdri in extra_hdris
    )

    for tex in POLYHAVEN_TEXTURES:
        tid = tex["id"]
        for map_kind, (rel_1k, url_1k, md5_1k) in tex["maps"].items():
            if res == "2k":
                relpath = f"textures/{tid}/{tid}_{map_kind}_2k.jpg"
                url = f"https://dl.polyhaven.org/file/ph-assets/Textures/jpg/2k/{tid}/{tid}_{map_kind}_2k.jpg"
                md5 = POLYHAVEN_2K_TEXTURE_MD5[tid][map_kind]
            else:
                relpath, url, md5 = rel_1k, url_1k, md5_1k
            all_records.append(
                _ensure_remote_asset(
                    assets_dir,
                    pinned,
                    relpath=relpath,
                    url=url,
                    expected_md5=md5,
                    extra={
                        "id": tid,
                        "map": map_kind,
                        "kind": "pbr_texture",
                        "resolution": res,
                        "category": tex["category"],
                        "is_white_negative": tex["is_white_negative"],
                        "source": "Poly Haven",
                        "spdx": tex["spdx"],
                    },
                    check_only=check_only,
                )
            )

    for tex in extra_textures:
        tid = str(tex["id"])
        for map_kind, (relpath, url, md5) in tex["maps"].items():
            all_records.append(
                _ensure_remote_asset(
                    assets_dir,
                    pinned,
                    relpath=relpath,
                    url=url,
                    expected_md5=md5,
                    extra={
                        "id": tid,
                        "map": map_kind,
                        "kind": "pbr_texture",
                        "resolution": res,
                        "category": tex["category"],
                        "is_white_negative": tex["is_white_negative"],
                        "source": "Poly Haven",
                        "spdx": tex["spdx"],
                    },
                    check_only=check_only,
                )
            )

    hand_records = generate_static_cc0_hand_meshes(assets_dir)
    for rec in hand_records:
        expected_sha = pinned.get(rec["relpath"])
        if expected_sha and rec["sha256"] != expected_sha:
            raise SystemExit(
                f"FAIL: SHA-256 mismatch for static hand {rec['relpath']}: "
                f"expected {expected_sha}, got {rec['sha256']}"
            )
        rec["kind"] = "static_hand_mesh"
        all_records.append(rec)
    return all_records, hand_records


def main() -> int:
    args = _build_asset_arg_parser().parse_args()
    data_dir = cleanroom_data_dir()
    default_expanded_json = data_dir / f"cc0_assets_expanded_{args.res}.json"
    default_expanded_sha = data_dir / f"cc0_assets_expanded_{args.res}.sha256"

    if args.dry_run:
        return _print_dry_run_catalog(args, default_expanded_json)

    sha256_file = args.sha256_file
    if sha256_file is None:
        fname = "cc0_assets_2k.sha256" if args.res == "2k" else "cc0_assets.sha256"
        sha256_file = data_dir / fname

    assets_dir: Path = args.out_dir
    assets_dir.mkdir(parents=True, exist_ok=True)
    pinned = load_pinned_sha256(sha256_file)

    if args.sync_catalog:
        sync_polyhaven_expansion_catalog(
            assets_dir,
            res=args.res,
            lock_json_path=args.extra_manifest or default_expanded_json,
            lock_sha_path=default_expanded_sha,
        )

    extra_manifest_path = args.extra_manifest
    if extra_manifest_path is None and (args.catalog == "expanded" or args.sync_catalog):
        if default_expanded_json.is_file():
            extra_manifest_path = default_expanded_json
        else:
            raise SystemExit(
                f"FAIL: --catalog expanded requires pinned manifest {default_expanded_json}. "
                f"Run `m-train assets --sync-catalog --res {args.res}` online first."
            )

    extra_hdris: list[dict[str, Any]] = []
    extra_textures: list[dict[str, Any]] = []
    if extra_manifest_path is not None:
        extra_hdris, extra_textures, extra_shas = load_verified_extra_manifest(
            extra_manifest_path, args.res
        )
        pinned.update(extra_shas)

    if not args.bootstrap_pins and not pinned:
        raise SystemExit(f"FAIL: missing or empty pinned checksum manifest {sha256_file}")

    all_records, hand_records = _collect_all_asset_records(
        assets_dir,
        pinned,
        res=args.res,
        check_only=args.check_only,
        extra_hdris=extra_hdris,
        extra_textures=extra_textures,
    )

    active_hdris = list(POLYHAVEN_HDRIS) + extra_hdris
    active_textures = list(POLYHAVEN_TEXTURES) + extra_textures
    white_surfaces = [t for t in active_textures if t["is_white_negative"]]
    provenance = {
        "schema_version": 1,
        "corpus": "MacroDoc-Synth3D-CC0",
        "catalog": args.catalog if extra_manifest_path is None else "expanded",
        "resolution": args.res,
        "license_policy": "CC0-1.0 only (0 banned tokens)",
        "hdri_count": len(active_hdris),
        "texture_surface_count": len(active_textures),
        "white_negative_surface_count": len(white_surfaces),
        "white_negative_fraction": len(white_surfaces) / len(active_textures),
        "static_hand_mesh_count": len(hand_records),
        "assets": all_records,
    }
    assert_clean_provenance(provenance)

    if args.bootstrap_pins:
        sha_lines = [
            # REUSE-IgnoreStart
            "# SPDX-License-Identifier: CC0-1.0",
            # REUSE-IgnoreEnd
            f"# Pinned SHA-256 digests for MacroDoc-Synth3D-CC0 Poly Haven ({args.res}) CC0-1.0 & static hand assets",
        ]
        sha_lines.extend(
            f"{rec['sha256']}  {rec['relpath']}"
            for rec in sorted(all_records, key=lambda r: r["relpath"])
        )
        sha256_file.write_text("\n".join(sha_lines) + "\n", encoding="utf-8")
        args.provenance_file.write_text(json.dumps(provenance, indent=2) + "\n", encoding="utf-8")

    (assets_dir / "cc0_provenance.json").write_text(
        json.dumps(provenance, indent=2) + "\n", encoding="utf-8"
    )
    print(
        f"Verified {len(all_records)} CC0-1.0 assets under {assets_dir} "
        f"({len(active_hdris)} HDRIs, {len(active_textures)} surfaces "
        f"[{len(white_surfaces)} white-on-white], {len(hand_records)} static hand .obj meshes)"
    )
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
