# Contributing to `Macrodoc`

Thank you for your interest in contributing to `Macrodoc`. Every contribution must preserve the project's zero-hallucination guarantees, offline privacy boundaries, license purity, and hermetic Nix reproducibility.

## 1. Local Setup (Hermetic Nix, Zero Host Pollution)

`Macrodoc` pins all compilers, Android SDK/NDK components, linters, Vale style packs, and the offline RustSec advisory database in `flake.nix`.

```bash
git clone https://github.com/sealambda/macrodoc.git
cd macrodoc
nix develop
env CARGO_NET_OFFLINE=false cargo fetch --locked
m-env-doctor
```

Entering `nix develop` installs `lefthook` local Git hooks and redirects every cache into `.direnv/`. Redirected paths include `CARGO_HOME`, `GRADLE_USER_HOME`, `UV_CACHE_DIR`, `UV_PROJECT_ENVIRONMENT`, `RUFF_CACHE_DIR`, `XDG_*`, `XCODE_DERIVED_DATA_PATH`, and `BLENDER_USER_*`. On a fresh clone, run `cargo fetch --locked` once to warm `.direnv/cache/cargo`, and run `m-android --online` once to populate `.direnv/cache/gradle`. Every subsequent run works 100% offline. Never configure tools to write outside `.direnv/` or create a repo-root `.venv`, `.ruff_cache`, or `.pytest_cache`.

## 2. Licensing, SPDX Headers, and `DCO 1.1`

- **License (`MPL-2.0`):** First-party source files use the [Mozilla Public License 2.0](LICENSE) (without Exhibit B). Every new `.rs`, `.py`, `.pyi`, `.swift`, `.kt`, `.kts`, `.sh`, `.nix`, `.h`, or `.c` file must begin with the `MPL-2.0` SPDX header line (verified by `reuse lint`). Register non-source assets, manifests, or Markdown files in `REUSE.toml`.

- **`DCO 1.1` sign-off (zero CLA):** `Macrodoc` requires **no** Contributor License Agreement. Every commit must include a [Developer Certificate of Origin 1.1](https://developercertificate.org/) trailer added by `git commit -s`:

  ```text
  Signed-off-by: Your Real Name <you@example.com>
  ```

- **Human author responsibility:** Contributors review, test, and stand behind every line they submit under `DCO 1.1`. The `commit-msg` hook blocks automated or AI `Co-authored-by:` trailers.

## 3. Clean-Room ML and Dependency Purity

Before adding any crate, Gradle dependency, Python package, or training asset, verify it against [`AGENTS.md`](AGENTS.md) Invariant 5 and [ADR-0007](docs/decisions/0007-mpl2-dco-osi-purity-and-cleanroom-ml.md):

- **Allowed code licenses (`deny.toml`):** `MPL-2.0`, `Apache-2.0`, `Apache-2.0 WITH LLVM-exception`, `MIT`, `MIT-0`, `BSD-2-Clause`, `BSD-3-Clause`, `ISC`, `Zlib`, `Unicode-3.0` (plus `CC0-1.0` / `blessing` for non-code assets and `SQLite`).
- **Strictly banned:** `OpenSSL`, `IJG` (`mozjpeg`, `libjpeg-turbo`, `jpeg-encoder`), `AGPL-3.0`, `GPL-*`, `LGPL-*`, `libgit2`, `PDFium`, and Google proprietary mobile SDKs (`com.google.android.gms:*`, `com.google.mlkit:*`, `androidx.appsearch:*`, `play-services`). Also banned: non-clean-room datasets (`Doc3D`, `WarpDoc`, `DIR300`, `Project Gutenberg`, `MakeHuman`/`MPFB`), pre-trained model hub imports, and binary artifacts (`.onnx`, `.gguf`, `.spv`, `.apk`, `.ipa`) in Git.
- **Android lockfile:** Any Gradle dependency change must update `apps/android/gradle/verification-metadata.xml` with SHA-256 digests and keep `dependenciesInfo.includeInApk = false`. Remove every `<component>` from the file, delete `.direnv/cache/gradle`, and run `m-android --online --skip-diffoscope --write-verification-metadata sha256 bundleRelease`. Then copy the Linux `aapt2` entry back, with the checksum of the new version if it changed, because Gradle records only the platform it runs on.

### Dependency Updates

Every Monday, [Renovate](https://docs.renovatebot.com/) opens pull requests for the dependencies that have a newer stable release. `renovate.json` holds its rules. Declare the oldest version you tested as a compatible range, such as `"1.2.3"` in Cargo or `>=1.2,<2` in Python, and let the lock file fix the exact version. Use an exact version only for Gradle dependencies and downloads, which have no lock file.

- **A version in a script or a Nix file:** put a `# renovate: datasource=<source> depName=<name>` comment on the line above it, so that Renovate finds it. Keep each version in one place and read it from there.
- **Long-term support:** the Android NDK, the JDK, and Blender follow their long-term support releases.
- **Android checksums:** after a Gradle dependency update, run `m-android --online --skip-diffoscope --write-verification-metadata sha256`, and review the new entries in `verification-metadata.xml`.
- **ONNX Runtime:** `nixpkgs` decides the version. `nix flake check` fails when `packaging/fdroid/ort-deps.sha256` lists another one, and its message says what to update.
- **Before you merge an update:** run `m-pdfa` on the branch, and `m-ios` and `m-android` when the update reaches the apps. CI runs its checks on Linux, so it does not compile the code for Apple platforms or build the apps.

## 4. Coding Standards and Architecture Decisions

- **Keep changes minimal and direct:** Prefer deleting redundant code over adding wrappers or speculative abstractions. Respect the 4-tier Rust crate DAG (`macrodoc-imaging -> macrodoc-ml/macrodoc-vault -> macrodoc-engine -> macrodoc-ffi/macrodoc-tools`) and the Python module DAG (`python/tests/test_import_dag.py`).
- **No lint-cheating suppressions:** Automated gates block inline `ast-grep` / `swiftlint` disable comments, `# ruff: noqa`, `# shellcheck disable=`, `# type: ignore`, and `#[allow(...)]` on safety-critical Rust lints (`unwrap_used`, `expect_used`, `panic`, `undocumented_unsafe_blocks`, `missing_safety_doc`).
- **Platform floors:** Do not add `< iOS 27` or `< Android API 37` compatibility shims or third-party Android OEM camera workarounds.
- **Documentation and ADRs:** Keep documentation aligned with [Diátaxis](docs/README.md). Any change that adds, relaxes, or alters one of the 12 invariants in [`AGENTS.md`](AGENTS.md) requires a matching [MADR 4.0](docs/decisions/README.md) ADR update.

## 5. Pre-PR Verification

Run these offline gates before opening a pull request and paste the results in the PR checklist:

```bash
nix flake check --no-write-lock-file --offline
nix develop --offline --command m-check
nix develop --offline --command m-pdfa
nix develop --offline --command m-env-doctor
```

When touching mobile or ML code, run the relevant target checks (`m-ios`, `m-android --skip-diffoscope`, `m-train parity --count 32`, or `m-services e2e`). Never paste personal device `UDIDs`, Apple Developer Team IDs, local home paths, or private scans into issues or pull requests.
