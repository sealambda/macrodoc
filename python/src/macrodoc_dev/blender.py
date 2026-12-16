# SPDX-License-Identifier: MPL-2.0
"""Canonical Blender launcher with scrubbed Python 3.11 environment isolation."""

from __future__ import annotations

import os
import shutil
import subprocess
from collections.abc import Mapping, Sequence
from pathlib import Path

from macrodoc_dev.paths import python_src_root, repo_root


def resolve_blender_bin(explicit: str | None = None) -> Path | None:
    """Locate the hermetic Blender binary without touching host `/Applications`."""
    candidates: list[Path] = []
    if explicit:
        candidates.append(Path(explicit))
    env_bin = os.environ.get("MACRODOC_BLENDER_BIN")
    if env_bin:
        candidates.append(Path(env_bin))
    candidates.append(
        repo_root()
        / ".direnv"
        / "tools"
        / "blender"
        / "Blender.app"
        / "Contents"
        / "MacOS"
        / "Blender"
    )
    for cand in candidates:
        if cand.is_file() and os.access(cand, os.X_OK):
            return cand
    found = shutil.which("blender")
    return Path(found) if found else None


def scrubbed_blender_env(
    *,
    src_root: Path | None = None,
    extra_env: Mapping[str, str] | None = None,
) -> dict[str, str]:
    """Build a child environment safe for Blender's embedded CPython 3.11 interpreter.

    Drops inherited `PYTHON*` variables so Nix CPython 3.14 binary wheels never leak into
    Blender 4.5's embedded Python 3.11 when `--python-use-system-env` is enabled, then sets
    `PYTHONPATH` strictly to the pure-Python `macrodoc_dev` source root and disables user
    site-packages.
    """
    env = {k: v for k, v in os.environ.items() if not k.startswith("PYTHON") and k != "VIRTUAL_ENV"}
    env["PYTHONPATH"] = str((src_root or python_src_root()).resolve())
    env["PYTHONNOUSERSITE"] = "1"
    env["PYTHONDONTWRITEBYTECODE"] = "1"

    root = repo_root()
    if (root / "Cargo.toml").is_file():
        bcache = root / ".direnv" / "cache" / "blender"
        dirs = {
            "BLENDER_USER_CONFIG": bcache / "config",
            "BLENDER_USER_SCRIPTS": bcache / "scripts",
            "BLENDER_USER_DATAFILES": bcache / "datafiles",
            "BLENDER_USER_EXTENSIONS": bcache / "extensions",
            "BLENDER_USER_RESOURCES": bcache / "resources",
            "TMPDIR": bcache / "tmp",
        }
        for key, path in dirs.items():
            env.setdefault(key, str(path))
            Path(env[key]).mkdir(parents=True, exist_ok=True)
        home_dir = bcache / "home"
        home_dir.mkdir(parents=True, exist_ok=True)
        env["HOME"] = str(home_dir)

    if extra_env:
        env.update(extra_env)
    return env


def build_blender_command(
    script_path: Path,
    script_args: Sequence[str],
    *,
    blender_bin: Path | None = None,
) -> list[str]:
    """Assemble a hermetic `--background --factory-startup --python-use-system-env` argv."""
    exe = blender_bin or resolve_blender_bin()
    if exe is None:
        raise FileNotFoundError(
            "Blender binary not found under .direnv/tools/blender; run 'm-train setup' first"
        )
    return [
        str(exe),
        "--background",
        "--factory-startup",
        "--python-use-system-env",
        "--python-exit-code",
        "1",
        "-P",
        str(script_path.resolve()),
        "--",
        *script_args,
    ]


def run_blender_script(
    script_path: Path,
    script_args: Sequence[str],
    *,
    blender_bin: Path | None = None,
    src_root: Path | None = None,
    extra_env: Mapping[str, str] | None = None,
) -> subprocess.CompletedProcess[bytes]:
    """Execute a Blender Python script cleanly with scrubbed CPython 3.11 isolation."""
    cmd = build_blender_command(script_path, script_args, blender_bin=blender_bin)
    env = scrubbed_blender_env(src_root=src_root, extra_env=extra_env)
    return subprocess.run(cmd, env=env, check=True)
