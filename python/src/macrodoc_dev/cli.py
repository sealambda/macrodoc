# SPDX-License-Identifier: MPL-2.0
"""Unified stdlib `argparse` CLI entrypoint for `macrodoc-dev` (`python3 -m macrodoc_dev`)."""

from __future__ import annotations

import argparse
import importlib
import sys
from collections.abc import Sequence
from pathlib import Path

from macrodoc_dev.blender import run_blender_script

# Map (group, subcommand) -> (module_path, callable_name, accepts_argv_param)
_DISPATCH: dict[tuple[str, str], tuple[str, str, bool]] = {
    ("qa", "verapdf"): ("macrodoc_dev.qa.verapdf_xml", "main", True),
    ("qa", "ppocr-keys"): ("macrodoc_dev.qa.onnx_hydrate", "main_ppocr_keys", True),
    ("qa", "png-to-ppm"): ("macrodoc_dev.qa.onnx_hydrate", "main_png_to_ppm", True),
    ("qa", "ios-bundles"): ("macrodoc_dev.qa.apple_audit", "main_ios_bundles", True),
    ("qa", "icon-meta"): ("macrodoc_dev.qa.apple_audit", "main_icon_meta", True),
    ("qa", "icon-manifest"): ("macrodoc_dev.qa.apple_audit", "main_icon_manifest", True),
    ("services", "git-http-lfs"): ("macrodoc_dev.services.git_http_lfs", "main", False),
    ("services", "packs-http"): ("macrodoc_dev.services.packs_http", "main", False),
    ("bench", "generate"): ("macrodoc_dev.bench.generate_printable_torture_pack", "main", False),
    ("bench", "score"): ("macrodoc_dev.bench.score_competitors", "main", False),
    ("bench", "blind-pack"): ("macrodoc_dev.bench.blind_panel_packager", "main", False),
    ("bench", "bradley-terry"): ("macrodoc_dev.bench.score_bradley_terry", "main", False),
    ("bench", "synthetic-gate"): ("macrodoc_dev.bench.synthetic_gate", "main", False),
    ("icon", "fetch"): ("macrodoc_dev.icon.fetch_icon_assets", "main", False),
    ("cleanroom", "assets"): ("macrodoc_dev.cleanroom.core.fetch_cc0_assets", "main", False),
    ("cleanroom", "corpus"): ("macrodoc_dev.cleanroom.core.generate_typst_corpus", "main", False),
    ("cleanroom", "render-pool"): ("macrodoc_dev.cleanroom.core.render_pool", "main", False),
    ("cleanroom", "patch-labels"): (
        "macrodoc_dev.cleanroom.blender.patch_shard_labels",
        "main",
        False,
    ),
    ("cleanroom", "docseg"): ("macrodoc_dev.cleanroom.train.train_docseg_320", "main", False),
    ("cleanroom", "uvdoc"): (
        "macrodoc_dev.cleanroom.train.train_uvdoc_crease_65x45",
        "main",
        False,
    ),
    ("cleanroom", "eval-holdout"): ("macrodoc_dev.verify.eval_real_holdout", "main", False),
    ("cleanroom", "parity"): ("macrodoc_dev.verify.verify_sensor_tensor_parity", "main", False),
    ("colab", "supervisor"): ("macrodoc_dev.colab_host.colab_supervisor", "main", False),
}

_BLENDER_MODULES: dict[tuple[str, str], Path] = {
    ("cleanroom", "render-blender"): (
        Path(__file__).resolve().parent
        / "cleanroom"
        / "blender"
        / "blender_origami_cloth_render.py"
    ),
    ("icon", "render"): Path(__file__).resolve().parent / "icon" / "render_keycap_aaa.py",
}


def _groups_help() -> str:
    grouped: dict[str, list[str]] = {}
    for grp, sub in sorted((*_DISPATCH.keys(), *_BLENDER_MODULES.keys())):
        grouped.setdefault(grp, []).append(sub)
    lines = ["Available command groups:"]
    for grp, subs in sorted(grouped.items()):
        lines.append(f"  {grp:10s} {{{', '.join(subs)}}}")
    return "\n".join(lines)


def main(argv: Sequence[str] | None = None) -> int:
    raw = list(sys.argv[1:] if argv is None else argv)
    parser = argparse.ArgumentParser(
        prog="macrodoc-dev",
        description="Unified internal Python CLI for Macrodoc QA, services, benchmarks, icon, and clean-room ML.",
        epilog=_groups_help(),
        formatter_class=argparse.RawDescriptionHelpFormatter,
        add_help=True,
    )
    parser.add_argument("group", nargs="?", help="Command group")
    parser.add_argument("subcommand", nargs="?", help="Subcommand within group")
    if not raw or raw[0] in ("-h", "--help"):
        parser.print_help()
        return 0
    if len(raw) < 2 or raw[1] in ("-h", "--help"):
        grp = raw[0]
        matches = sorted(
            sub for g, sub in (*_DISPATCH.keys(), *_BLENDER_MODULES.keys()) if g == grp
        )
        if not matches:
            parser.error(f"unknown command group {grp!r}\n\n{_groups_help()}")
        print(f"Usage: macrodoc-dev {grp} {{{'|'.join(matches)}}} [args...]")
        return 0

    key = (raw[0], raw[1])
    rest = raw[2:]
    if key in _BLENDER_MODULES:
        run_blender_script(_BLENDER_MODULES[key], rest)
        return 0

    entry = _DISPATCH.get(key)
    if entry is None:
        parser.error(f"unknown command '{raw[0]} {raw[1]}'\n\n{_groups_help()}")

    mod_name, fn_name, accepts_argv = entry
    mod = importlib.import_module(mod_name)
    fn = getattr(mod, fn_name)
    if accepts_argv:
        rc = fn(rest)
        return int(rc) if isinstance(rc, int) else 0

    saved_argv = sys.argv
    sys.argv = [f"macrodoc-dev {raw[0]} {raw[1]}", *rest]
    try:
        rc = fn()
        return int(rc) if isinstance(rc, int) else 0
    finally:
        sys.argv = saved_argv
