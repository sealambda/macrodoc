# Tutorial: First Local Build and Synthetic Scan

This walkthrough takes a fresh clone of `Macrodoc` through the hermetic Nix development shell. You will verify host isolation, run all static and test gates, and build a `PDF/A-2b` document against synthetic `C1–C8` pages offline.

## Prerequisites

- macOS on Apple Silicon (`aarch64-darwin`) or Linux (`x86_64-linux`)
- [Nix](https://nixos.org/) with flakes enabled (`experimental-features = nix-command flakes`)
- On macOS, `Xcode 27.2+` installed for iOS targets (`m-ios` and `swiftlint` / `swift format`)

## 1. Clone and Enter the Hermetic Dev Shell

Clone the repository and enter the pinned Nix development shell. All caches (`CARGO_HOME`, `GRADLE_USER_HOME`, `UV_CACHE_DIR`, `RUFF_CACHE_DIR`, `XDG_*`, and `BLENDER_USER_*`) stay inside `.direnv/` inside the repository root.

```bash
git clone https://github.com/sealambda/macrodoc.git
cd macrodoc
nix develop
env CARGO_NET_OFFLINE=false cargo fetch --locked
```

The `cargo fetch --locked` step warms `.direnv/cache/cargo` once so all subsequent `m-check` and `m-pdfa` commands run 100% offline. If you use `direnv`, run `direnv allow` once and your shell activates the same `.envrc` automatically. On subsequent runs after the Nix store and Cargo cache are warm, pass `--offline`:

```bash
nix develop --offline
```

## 2. Verify Host Isolation

Run `m-env-doctor` to confirm every compiler, SDK, linter, and cache path resolves inside `/nix/store` and `.direnv/` with zero pollution in your home directory:

```bash
m-env-doctor
```

Expected final lines:

```text
HOST CLEAN (...)
m-env-doctor PASSED
```

## 3. Run the Full Quality and Test Gate

Run `m-check` to verify formatting, secrets, `REUSE` licensing, `ast-grep` rules, file sizes, and shell/Nix/C-header/config/Markdown linters. It also runs Python `ruff` + `ty` + `pytest`, Kotlin `detekt`, macOS Swift checks, Rust `clippy`, `rustdoc`, `cargo-deny`, `cargo-shear`, the 4-tier DAG, and `cargo-nextest`:

```bash
m-check
```

## 4. Run the Shipped Multi-Tile `PDF/A-2b` Pipeline

Run `m-pdfa` to execute the exact `macrodoc_engine::page_pipeline` binary (`macrodoc-pipeline-bench`) across synthetic `C1–C8` pages at `400 DPI` (`2048×2560`), verify lossless `Segment Type 39` `JBIG2` (`XOR == 0`), validate all 13 generated PDFs with `verapdf --flavour 2b`, and render them with `Poppler` `pdftoppm`:

```bash
m-pdfa
```

Inspect the generated PDFs and JSON metrics under `target/test-artifacts/pdfa-engine/`.

## Next Steps

- Build mobile targets with [Build and Deploy iOS](../how-to/build-and-deploy-ios.md) or [Build and Verify Android](../how-to/build-and-verify-android.md).
- Read [Workspace and FFI Reference](../reference/workspace-and-ffi.md) to trace how mobile shells call into `macrodoc-ffi` and `macrodoc-engine`.
- Review [CONTRIBUTING.md](../../CONTRIBUTING.md) before opening a pull request.
