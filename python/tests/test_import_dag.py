# SPDX-License-Identifier: MPL-2.0
"""Structural tests enforcing the strict acyclic subpackage DAG of `macrodoc_dev`."""

from __future__ import annotations

import ast
from pathlib import Path

from macrodoc_dev.paths import python_src_root

# Allowed one-way inter-layer imports (same-layer imports are always permitted).
_ALLOWED_DEPS: dict[str, set[str]] = {
    "root": set(),
    "main": {"cli"},
    "paths": set(),
    "blender": {"paths"},
    "cli": {"paths", "blender"},
    "qa": {"paths"},
    "services": {"paths"},
    "bench": {"paths"},
    "icon": {"paths", "blender"},
    "cleanroom": set(),
    "cleanroom.core": {"paths", "blender"},
    "cleanroom.blender": {"paths", "blender", "cleanroom.core"},
    "cleanroom.train": {"paths", "cleanroom.core"},
    "cleanroom.colab": {
        "paths",
        "blender",
        "cleanroom.core",
        "cleanroom.blender",
        "cleanroom.train",
    },
    "colab_host": {"paths", "cleanroom.core"},
    "verify": {
        "paths",
        "blender",
        "cleanroom.core",
        "cleanroom.blender",
        "cleanroom.train",
        "colab_host",
    },
}


def _layer_for_module(module: str) -> str:
    parts = module.split(".")
    if not parts or parts[0] != "macrodoc_dev":
        raise ValueError(f"Unexpected module outside macrodoc_dev: {module}")
    if len(parts) == 1:
        return "root"
    if parts[1] == "__init__":
        return "root"
    if parts[1] == "__main__":
        return "main"
    if parts[1] in (
        "paths",
        "blender",
        "cli",
        "qa",
        "services",
        "bench",
        "icon",
        "colab_host",
        "verify",
    ):
        return parts[1]
    if parts[1] == "cleanroom":
        if len(parts) == 2 or parts[2] == "__init__":
            return "cleanroom"
        return f"cleanroom.{parts[2]}"
    raise ValueError(f"Unclassified macrodoc_dev module layer: {module}")


def _module_name_for_path(src_root: Path, py_path: Path) -> str:
    rel = py_path.relative_to(src_root).with_suffix("")
    return ".".join(rel.parts)


def _iter_macrodoc_imports(py_path: Path) -> list[str]:
    tree = ast.parse(py_path.read_text(encoding="utf-8"), filename=str(py_path))
    found: list[str] = []
    for node in ast.walk(tree):
        if isinstance(node, ast.Import):
            found.extend(
                alias.name
                for alias in node.names
                if alias.name == "macrodoc_dev" or alias.name.startswith("macrodoc_dev.")
            )
        elif isinstance(node, ast.ImportFrom):
            mod = node.module or ""
            if mod == "macrodoc_dev" or mod.startswith("macrodoc_dev."):
                found.append(mod)
    return found


def test_subpackage_import_dag() -> None:
    """Every module under `macrodoc_dev` respects the declared one-way subpackage DAG."""
    src_root = python_src_root()
    pkg_root = src_root / "macrodoc_dev"
    violations: list[str] = []

    for py_path in sorted(pkg_root.rglob("*.py")):
        mod_name = _module_name_for_path(src_root, py_path)
        src_layer = _layer_for_module(mod_name)
        assert src_layer in _ALLOWED_DEPS, f"Missing DAG rule for layer {src_layer}"
        allowed = _ALLOWED_DEPS[src_layer] | {src_layer}
        for target in _iter_macrodoc_imports(py_path):
            dst_layer = _layer_for_module(target)
            if dst_layer not in allowed:
                violations.append(
                    f"{mod_name} ({src_layer}) imports {target} ({dst_layer}); "
                    f"allowed: {sorted(allowed)}"
                )

    assert not violations, "Subpackage DAG violations:\n" + "\n".join(violations)


def test_no_sys_path_mutation_in_package() -> None:
    """Production modules must never mutate `sys.path` via `insert`/`append`."""
    pkg_root = python_src_root() / "macrodoc_dev"
    offenders: list[str] = []

    for py_path in sorted(pkg_root.rglob("*.py")):
        tree = ast.parse(py_path.read_text(encoding="utf-8"), filename=str(py_path))
        for node in ast.walk(tree):
            if not isinstance(node, ast.Call) or not isinstance(node.func, ast.Attribute):
                continue
            if node.func.attr not in ("insert", "append"):
                continue
            val = node.func.value
            if (
                isinstance(val, ast.Attribute)
                and val.attr == "path"
                and isinstance(val.value, ast.Name)
                and val.value.id == "sys"
            ):
                offenders.append(f"{py_path.relative_to(pkg_root)}:{node.lineno}")

    assert not offenders, f"Forbidden sys.path mutation in: {offenders}"
