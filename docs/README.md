# `Macrodoc` Documentation

`Macrodoc` organizes its documentation using the [Diátaxis](https://diataxis.fr/) framework and [MADR 4.0](https://adr.github.io/madr/) architecture decision records. Pick the section that matches what you need to do.

## Tutorials (Learn by Doing)

- [First Local Build and Synthetic Scan](tutorials/first-local-build-and-scan.md): Enter the hermetic Nix environment, run `m-env-doctor`, verify all static and test gates, and build a `PDF/A-2b` document locally.

## How-To Guides (Task-Oriented Procedures)

- [Build and Deploy iOS](how-to/build-and-deploy-ios.md): Build `Macrodoc-Full` and `Macrodoc-Sideload`, sign and deploy to a physical iPhone, run `m-hw-ios`, and re-render the K1 key cap app icon.
- [Build and Verify Android](how-to/build-and-verify-android.md): Build reproducible `arm64-v8a` `API 37` `APKs` offline with `16 KiB` ELF alignment, run `diffoscope`, and execute `m-hw-android`.
- [Configure Release Signing](how-to/release-signing.md): Configure `Apple Cloud-Managed Distribution`, `App Store Connect` `.p8` keys, and `Google Play` two-key `PEPK` signing inside `.direnv/secrets/`.
- [Provision Model Packs](how-to/provision-model-packs.md): Hydrate out-of-Git weights and sign deterministic `.tar.zst` packs. Pair devices over a LAN QR mirror, or side-load through Files, SAF, or USB-C.
- [Run Sync End-to-End Tests and Benchmarks](how-to/run-sync-e2e-and-benchmarks.md): Run live `Paperless-ngx` and `Git Smart HTTP + LFS` containers with `m-services` and score `C1–C8` documents with `m-bench`.
- [Train Clean-Room Models](how-to/train-cleanroom-models.md): Run local `Blender` + `PyTorch` parity checks and launch isolated GPU training runs for `MobileNetV4-DocSeg-320` and `UVDoc-Crease-65x45`.

## Reference (Technical Specifications)

- [CLI and Command Reference](reference/cli-and-commands.md): Complete catalog of `m-*` wrappers, `macrodoc-dev` Python subcommands, `macrodoc-tools` Rust CLIs, `just` aliases, and `.direnv/` isolation paths.
- [Workspace and FFI Reference](reference/workspace-and-ffi.md): Six-crate dependency DAG, `UniFFI` control plane, 15-function `extern "C"` data plane, and direct Rust Android `JNI` exports.
- [Cryptography and Storage Formats](reference/cryptography-and-storage-formats.md): `MDOCSTR2`, `MDOCHPK1`, `MDOCBAK1`, `HKDF` key tree, `SQLCipher` v2 schema, `Paperless-ngx` v10/v9 rules, and `Git Packfile v2` wire framing.
- [Clean-Room Provenance and Budgets](reference/cleanroom-provenance-and-budgets.md): License allowlists, banned dependencies and datasets, model tensor contracts, and latency/RSS/size gates.
- [Hardware Benchmarks](reference/hardware-benchmarks.md): Dated physical `iPhone 16 Pro Max` (`A18 Pro`, `iOS 27.2.1`) `4096×5120` performance, `XCTMemoryMetric`, and binary size progression.

## Explanation (Architecture and Trade-Offs)

- [Zero-Hallucination Capture and Digitization Pipeline](explanation/zero-hallucination-pipeline.md): Why `Macrodoc` uses `1.5×` optical framing, post-`OIS` gating, backward `G = H + delta` geometry, lossless `Segment Type 39` `JBIG2`, and LM-free `CTC` decoding.
- [Security and Threat Model](explanation/security-and-threat-model.md): Protected asset tiers, `WhenUnlocked` versus `AFU` key separation, zero-leakage OS controls, hostile PDF/barcode defenses, and explicit non-goals.
- [Distribution and Platform Sovereignty](explanation/distribution-and-sovereignty.md): App-store-free channels (`AltStore PAL`, `SideStore`, `Obtainium`, `F-Droid` deferral status) and the free-Apple-ID entitlement degradation matrix.

## Architecture Decision Records (`MADR 4.0`)

- [Decision Index](decisions/README.md): All 12 active architectural decisions ([ADR-0001](decisions/0001-native-shells-and-two-plane-rust-ffi.md) through [ADR-0012](decisions/0012-hermetic-nix-direnv-isolation-and-unified-python-tooling.md)) and the [MADR 4.0 template](decisions/template.md).

## Crate Guides

- [`macrodoc-imaging`](../crates/macrodoc-imaging/README.md)
- [`macrodoc-ml`](../crates/macrodoc-ml/README.md)
- [`macrodoc-vault`](../crates/macrodoc-vault/README.md)
- [`macrodoc-engine`](../crates/macrodoc-engine/README.md)
- [`macrodoc-ffi`](../crates/macrodoc-ffi/README.md)
- [`macrodoc-tools`](../crates/macrodoc-tools/README.md)
