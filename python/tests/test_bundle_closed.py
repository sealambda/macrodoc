# SPDX-License-Identifier: MPL-2.0
"""Closure and safety tests for the Colab clean-room upload bundle."""

from __future__ import annotations

import ast
from pathlib import Path

from macrodoc_dev.paths import python_src_root

_BUNDLED_TOP_FILES = (
    "macrodoc_dev/__init__.py",
    "macrodoc_dev/paths.py",
    "macrodoc_dev/blender.py",
)

_FORBIDDEN_BUNDLE_PREFIXES = (
    "macrodoc_dev.colab_host",
    "macrodoc_dev.verify",
    "macrodoc_dev.bench",
    "macrodoc_dev.icon",
    "macrodoc_dev.services",
    "macrodoc_dev.qa",
    "macrodoc_dev.cli",
)

_ALLOWED_BUNDLE_DATA_SUFFIXES = {".py", ".sha256", ".json"}


def _iter_bundle_files(src_root: Path) -> list[Path]:
    files = [src_root / rel for rel in _BUNDLED_TOP_FILES]
    cleanroom_root = src_root / "macrodoc_dev" / "cleanroom"
    for p in sorted(cleanroom_root.rglob("*")):
        if not p.is_file():
            continue
        if "__pycache__" in p.parts or p.name.startswith(".") or p.suffix == ".pyc":
            continue
        files.append(p)
    return files


def test_cleanroom_bundle_is_closed_and_clean() -> None:
    """Every file packaged for Colab stays inside clean-room boundaries with zero blobs."""
    src_root = python_src_root()
    bundle_files = _iter_bundle_files(src_root)
    assert len(bundle_files) >= 30

    bad_suffixes: list[str] = []
    bad_imports: list[str] = []

    for p in bundle_files:
        rel = p.relative_to(src_root).as_posix()
        if p.suffix not in _ALLOWED_BUNDLE_DATA_SUFFIXES:
            bad_suffixes.append(rel)
            continue
        if p.suffix != ".py":
            continue
        source = p.read_text(encoding="utf-8")
        tree = ast.parse(source, filename=rel)
        compile(tree, filename=rel, mode="exec")
        for node in ast.walk(tree):
            if isinstance(node, ast.Import):
                mods = [a.name for a in node.names]
            elif isinstance(node, ast.ImportFrom) and node.module:
                mods = [node.module]
            else:
                continue
            bad_imports.extend(
                f"{rel}:{node.lineno} imports {mod}"
                for mod in mods
                if any(
                    mod == pref or mod.startswith(f"{pref}.") for pref in _FORBIDDEN_BUNDLE_PREFIXES
                )
            )

    assert not bad_suffixes, f"Unexpected non-allowlisted files in cleanroom/: {bad_suffixes}"
    assert not bad_imports, "Cleanroom bundle imports host-only modules:\n" + "\n".join(bad_imports)


def test_remote_blender_probe_and_tar_extract_safety() -> None:
    """`BLENDER_GPU_PROBE` parses cleanly and cleanroom/colab_host never call unguarded `extractall`."""
    src_root = python_src_root()
    remote_py = src_root / "macrodoc_dev" / "cleanroom" / "colab" / "remote_colab_pipeline.py"
    tree = ast.parse(remote_py.read_text(encoding="utf-8"), filename=str(remote_py))

    probe_src: str | None = None
    for node in tree.body:
        if isinstance(node, ast.Assign):
            for target in node.targets:
                if isinstance(target, ast.Name) and target.id == "BLENDER_GPU_PROBE":
                    val = ast.literal_eval(node.value)
                    assert isinstance(val, str)
                    probe_src = val

    assert probe_src is not None
    assert "OPTIX" in probe_src
    ast.parse(probe_src)

    scan_roots = (
        src_root / "macrodoc_dev" / "cleanroom",
        src_root / "macrodoc_dev" / "colab_host",
    )
    unguarded: list[str] = []
    for root in scan_roots:
        for py_path in sorted(root.rglob("*.py")):
            for idx, line in enumerate(py_path.read_text(encoding="utf-8").splitlines(), 1):
                if "extractall(" in line and "filter=" not in line:
                    unguarded.append(f"{py_path.relative_to(src_root)}:{idx}")
    assert not unguarded, f"Unguarded extractall() calls: {unguarded}"
