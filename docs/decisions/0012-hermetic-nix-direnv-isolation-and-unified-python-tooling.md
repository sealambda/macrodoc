# Hermetic Nix Flake, `.direnv/` Isolation, Zero-Trust QA, and `macrodoc-dev`

- **Status:** accepted
- **Date:** 2026-12-15
- **Scope:** `flake.nix`, `nix/`, `scripts/`, `python/`, `pyproject.toml`, `uv.lock`, `lefthook.yml`

## Context and Problem Statement

Developer toolchains, Python scripts, linters, and local caches drift easily across machines and pollute host `$HOME` directories. Unchecked trees also leak secrets or lint-disabling suppressions and fracture into flat scripts with `sys.path.insert` hacks and duplicated bash heredocs.

## Decision Drivers

- Reproduce every compiler, SDK, linter, Vale style pack, and RustSec advisory database 100% offline from `/nix/store`.
- Keep zero caches, virtual environments, or service volumes outside `$REPO_ROOT/.direnv/` (and never leak Nix compiler flags into host `xcodebuild`).
- Enforce canonical industry-standard SAST, formatting, typing, file-size, licensing, and prose gates without reinventing custom linters.
- Give every top-level directory one unmistakable responsibility with a proper `uv`-managed Python package (`macrodoc-dev`).

## Considered Options

- **Option 1:** Pin toolchains and QA tools in `flake.nix` + pure `.nix` modules (`nix/`) using `pkgs.mkShellNoCC`, with standalone `scripts/m-*.sh` wrappers, `scripts/m-common.sh`, and an alias-only `justfile`. Unify all Python tooling under root `pyproject.toml` + `uv.lock` (`python/src/macrodoc_dev/`, `setuptools.build_meta`, stdlib `argparse`, `pytest`, 6 embedded `python/typings/` stubs only, scrubbed Blender `--python-use-system-env` launcher). Enforce 12-stage `m-check`, `nix flake check`, and `lefthook` hooks.
- **Option 2:** Keep flat scripts scattered across `tools/`, `ci/`, and `nix/*.py` with manual `typings-offline/` stubs and duplicated `justfile` recipes.
- **Option 3:** Add third-party Python CLI wrappers (`click`/`typer`) and custom meta-linters instead of stdlib `argparse` and canonical upstream tools.

## Decision Outcome

Chosen option: **Option 1**. `pkgs.mkShellNoCC` protects host Xcode builds, while `setuptools.build_meta` and `pytest` resolve 100% offline in `/nix/store`. Stdlib `argparse` runs identically across host Python 3.14, Blender 4.5 embedded Python 3.11, and Colab with zero extra dependencies. Removing 20 manual `typings-offline/` stubs also eliminates silent drift against `PyTorch`/`ORT`/`SciPy`.

### Consequences

- Good, because `nix/` holds only `.nix` files, the layout deletes `tools/` and `ci/`, `test_import_dag.py` enforces the Python sub-package DAG, and `test_bundle_closed.py` proves Colab uploads stay closed inside `macrodoc_dev.cleanroom`.
- Good, because `m-env-doctor` catches host-path pollution (`~/Library/Android`, `~/.gradle`, `~/.config/colab-cli`, host Blender paths, repo-root `.venv` / `.pytest_cache` / `.ruff_cache`).
- Bad, because adding a new toolchain or Vale rule pack requires updating `flake.nix` and `flake.lock` explicitly rather than fetching tools ad hoc at runtime.

### Verification Seam

- `nix flake check --no-write-lock-file --offline` (`tooling-smoke` and `repo-static-qa`).
- `m-check`, `m-env-doctor`, `python3 -B -m pytest`, and `uv lock --locked --offline`.
