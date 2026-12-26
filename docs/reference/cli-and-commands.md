# CLI and Command Reference

`Macrodoc` exposes operator wrappers on `PATH` inside `nix develop` (defined in `scripts/m-*.sh` and packaged in `nix/scripts.nix`), a unified Python package CLI (`macrodoc-dev` / `python3 -m macrodoc_dev`), four host Rust binaries (`crates/macrodoc-tools/`), and a slim alias-only `justfile`.

## 1. Nix Operator Wrappers (`scripts/m-*.sh`)

| Command | Platform | Purpose |
| :--- | :--- | :--- |
| `m-env-doctor [--strict-host]` | macOS, Linux | Verifies `/nix/store` toolchains, `.direnv/` cache paths, and stray repo-root cache absence (`--strict-host` also requires absent host tool directories) |
| `m-check [--static-only \| --apple-only \| [--rust-only] [--cargo-profile NAME]]` | macOS, Linux | Runs the 12-stage formatting, SAST, lint, typing, licensing, DAG, and `nextest` suite, and on a Mac also the Swift, property list, and iOS `clippy` checks. CI runs the parts `--static-only`, `--rust-only`, and `--apple-only` in separate jobs, and `--apple-only` also tests the crates that differ on Apple platforms. The pre-push hook runs `--static-only`. The tests use the quick `dev` profile. Pass `--cargo-profile release` before a release: only that tests the exact build that ships |
| `m-pdfa` | macOS, Linux | Runs `macrodoc-pipeline-bench`, strict `verapdf --flavour 3u`, and `pdftoppm` checks |
| `m-ios [--bundle-core-cv]` | macOS | Cross-compiles iOS FFI, generates Xcode project, builds `Full`/`Sideload`, audits symbols/plists |
| `m-ios-deploy <build\|install\|stage-packs\|archive>` | macOS | Builds/installs signed apps, stages packs over USB-C, or archives for App Store Connect |
| `m-icon <fetch\|render\|audit\|install>` | macOS | Fetches 5 `CC0-1.0` assets, renders K1 key cap in Blender Cycles Metal, audits WCAG/APCA, installs `AppIcon.png` |
| `m-hw-ios [--dry-run]` | macOS | Runs `xcodebuild test` (`MemoryMetricsTests` `XCTMemoryMetric` + `SqlcipherLinkageTests`) on an attached iPhone |
| `m-android [--online] [--skip-diffoscope] [--bundle-core-cv] [--sign] [--aab]` | macOS, Linux | Builds static `SQLCipher` + Rust JNI `libmacrodoc_ffi.so`, checks `0x4000` ELF, runs Gradle tests/lint/APK/AAB, verifies `diffoscope` |
| `m-hw-android [--dry-run]` | macOS, Linux | Runs `adb` `dumpsys meminfo`, `foregroundServiceType=dataSync` checks, and optional `com.sealambda.macrodoc.benchmark` instrumentation |
| `m-services <up\|down\|status\|logs\|reset\|e2e\|packs-up\|packs-down\|packs-status>` | macOS, Linux | Manages isolated `Paperless-ngx`, `Redis`, `Git Smart HTTP/LFS`, and read-only LAN pack mirror |
| `m-models <hydrate\|pack\|verify\|clean>` | macOS, Linux | Hydrates `Apache-2.0` weights, signs deterministic `.tar.zst` packs, runs `live_models_e2e`, or clears local models |
| `m-train <setup\|assets\|corpus\|parity\|render\|docseg\|uvdoc\|eval-holdout\|verify\|cloud-auth\|cloud\|clean>` | macOS, Linux | Drives local `Blender`/`PyTorch` clean-room ML workflows and isolated Colab GPU runs |
| `m-bench <generate\|self-test\|score\|blind-pack\|bradley-terry>` | macOS, Linux | Generates printable `C1–C8` sheets, scores contenders at `300 DPI`, builds double-blind panels |
| `m-clean [--all]` | macOS, Linux | Removes temporary caches and test artifacts inside `.direnv/` and `target/` (preserves `cargo`/`gradle` caches unless `--all`) |

## 2. Unified Python CLI (`python/src/macrodoc_dev/`)

Invoked by `macrodoc-dev <group> <subcommand> [args...]` or `python3 -m macrodoc_dev <group> <subcommand> [args...]` (or through `macrodoc_py` in `scripts/m-common.sh`):

| Group | Subcommands |
| :--- | :--- |
| `qa` | `verapdf`, `ppocr-keys`, `png-to-ppm`, `ios-bundles`, `icon-meta`, `icon-manifest` |
| `services` | `git-http-lfs`, `packs-http` |
| `bench` | `generate`, `score`, `blind-pack`, `bradley-terry`, `synthetic-gate` |
| `icon` | `fetch`, `render` (launches scrubbed Blender 4.5 embedded Python 3.11) |
| `cleanroom` | `assets`, `corpus`, `render-pool`, `render-blender`, `patch-labels`, `docseg`, `uvdoc`, `eval-holdout`, `parity` |
| `colab` | `supervisor` |

## 3. Compiled Host Rust CLIs (`crates/macrodoc-tools/`)

| Binary | Responsibility |
| :--- | :--- |
| `macrodoc-pipeline-bench` | Executes `macrodoc_engine::page_pipeline` across synthetic `C1–C8` pages (`400 DPI`) |
| `macrodoc-validate-mesh` | Validates `UVDoc-Crease-65x45` `65×45` meshes against Rust `arap_solver` univalence |
| `macrodoc-bench-eval` | Scores any `300 DPI` PNG page with `rxing`, `PP-OCRv5`, and `GroundedExtraction` |
| `macrodoc-pack-tool` | Builds deterministic `tar.zst` model packs, `minisign` signatures, and LAN catalogs |

## 4. `justfile` Aliases

`justfile` contains zero load-bearing build logic; shared Android/iOS/UniFFI helpers live in `scripts/m-common.sh`.

- `just` / `just check` -> `m-check`
- `just verify-all` -> `m-check --cargo-profile release`, `m-pdfa`, Android `0x4000` ELF check, and Darwin iOS FFI check
- `just fmt` -> `treefmt --fail-on-change` + `just --fmt --unstable --check` (`just fmt-fix` applies fixes)
- `just bindgen-uniffi` -> regenerates Swift and Kotlin `UniFFI` bindings through `scripts/m-common.sh`
- `just ios`, `just ios-deploy`, `just icon`, `just android`, `just verify-pdfa`, `just verify-android-elf`, `just verify-ios-ffi`, `just services-up`, `just services-down`, `just services-e2e`, `just packs-up`, `just packs-down`, `just packs-status`, `just hw-ios`, `just hw-android`, `just train`, `just train-cloud-auth`, `just train-cloud`, `just bench`, `just models-hydrate`, `just models-pack`, `just models-verify`, `just models-clean`, `just env-doctor`, `just clean`

## 5. Isolated `.direnv/` Directory Layout

All caches, tools, datasets, models, and local service volumes stay under `$REPO_ROOT/.direnv/` (enforced by `m-env-doctor`). A linked Git worktree shares the `cargo` cache of its main checkout:

| Path | Contents |
| :--- | :--- |
| `.direnv/cache/{cargo,gradle,android,uv,ruff,pip,matplotlib,xdg,xcode,blender,gcloud,advisory-db,colab-*}` | Isolated toolchain, linter, Xcode `DerivedData`, Blender, and Colab caches |
| `.direnv/ml-venv/` | `UV_PROJECT_ENVIRONMENT` Python 3.14 ML virtual environment (`[ml]` extras) |
| `.direnv/tools/{blender,uv-tools}/` | Pinned local `Blender 4.5 LTS` and `google-colab-cli` tool binaries |
| `.direnv/datasets/` | Downloaded `CC0-1.0` PBR/HDRI/icon assets, `Typst` corpora, and holdout kits |
| `.direnv/models/{installed,packs,trained}/` | Hydrated `PP-OCRv5` weights, signed `.tar.zst` packs, and trained `core-cv` weights |
| `.direnv/services/` | Ephemeral `Apple container` app-root, `Paperless-ngx`/`Redis` state, Git bare repos, LAN pack logs |
| `.direnv/benchmarks/` | Local `C1–C8` torture packs, captured contender PDFs, and blind panels |
