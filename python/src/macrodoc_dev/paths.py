# SPDX-License-Identifier: MPL-2.0
"""Canonical repository-root and package-data path resolution (Blender 4.5 embedded Python 3.11 & Colab safe)."""

from __future__ import annotations

import os
from pathlib import Path


def python_src_root() -> Path:
    """Return the `src` root directory containing `macrodoc_dev`."""
    return Path(__file__).resolve().parent.parent


def repo_root() -> Path:
    """Resolve the Macrodoc repository root without depth-fragile `parents[N]` indexing."""
    env_root = os.environ.get("MACRODOC_REPO_ROOT")
    if env_root:
        return Path(env_root).resolve()
    here = Path(__file__).resolve()
    for parent in here.parents:
        if (parent / "Cargo.toml").is_file() and (parent / "flake.nix").is_file():
            return parent
    cwd = Path.cwd().resolve()
    for candidate in (cwd, *cwd.parents):
        if (candidate / "Cargo.toml").is_file() and (candidate / "flake.nix").is_file():
            return candidate
    return python_src_root().parent


def cleanroom_data_dir() -> Path:
    """Return the packaged CC0-1.0 clean-room asset manifest directory."""
    return Path(__file__).resolve().parent / "cleanroom" / "data"


def icon_data_dir() -> Path:
    """Return the packaged CC0-1.0 K1 icon asset manifest directory."""
    return Path(__file__).resolve().parent / "icon" / "data"
