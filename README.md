# `Macrodoc`

`Macrodoc` is a local-first, zero-hallucination document scanner and encrypted archive for `iOS 27+` (`SwiftUI`) and `Google Pixel Android 17+` (`Jetpack Compose`), backed by a shared `#![forbid(unsafe_code)]`-first Rust core.

Every rectified pixel comes strictly from backward sampling camera measurements (`G = H + delta`). Every 1-bit foreground text mask uses lossless `JBIG2` `Segment Type 39` without symbol dictionaries. OCR runs visual `CTC` decoding without language-model auto-correction. Archived documents stay encrypted inside a `WhenUnlocked` `SQLCipher` + `MDOCSTR2` vault with zero cloud accounts, telemetry, or OS photo-roll leakage.

> [!NOTE]
> **Pre-Release Status (`v0.1.0` workspace on `main`; `v1.0.0` planned first release):**
>
> 1. No tagged binary releases exist yet (`packaging/altstore/source.json` ships `"versions": []`, while mobile app configs target the planned `1.0.0` release).
> 2. Flagship-only OS floors apply by design: `iOS 27.0+` (`Xcode 27`, `Swift 6.4`) and `Google Pixel Android 17+` (`API 37`, `NDK r30 LTS`, `arm64-v8a` only).
> 3. Physical `iPhone 16 Pro Max` (`iOS 27.2.1`) runs verify `4096×5120` capture (`879 ms` warm, `207.7 MiB` steady RSS, zero-warning `PDFKit`). Physical `Pixel` Android 17 profiling (`m-hw-android`) and the 24-sheet multi-app benchmark remain open pre-`1.0` gates.
> 4. Upstream `F-Droid` submission (`packaging/fdroid/com.sealambda.macrodoc.fdroid.yml`) waits on the blockers in [`packaging/fdroid/README.md`](packaging/fdroid/README.md). Any binary APK or IPA release must also bundle a generated third-party `NOTICE` file. Local offline `m-android` builds already pass `0x4000` ELF alignment, `zipalign -P 16`, and dual-build `diffoscope` reproducibility.
> 5. Zero `.onnx` weights live in Git. Clean-room `MobileNetV4-DocSeg-320` passed all accuracy and latency gates. Full 100k-scene `UVDoc-Crease-65x45` convergence (`<= 1.3–1.8 px` EPE) remains open; when absent, the engine uses its deterministic 4-corner `homography` fallback.

## Core Guarantees

- **Zero pixel or digit hallucination:** Single-pose `1.5×` `NV12` capture uses post-`OIS` shutter gating, backward `G = H + delta` `Lanczos-3` `resampling` (`det J_G / det J_H >= 0.15`), and linear-light envelope division. Archival output uses lossless `ITU-T T.88` `Segment Type 39` `JBIG2` in `PDF/A-3u` (`ISO 19005-3`), paired with LM-free `PP-OCRv5` `CTC` decoding and deterministic witnesses.
- **Two-tier encrypted vault:** `WhenUnlocked` `Secure Enclave` / `StrongBox` `K_vault` zeroes out in `0 s` on screen lock (`15 s` unlocked app-switch grace). `AfterFirstUnlock` ephemeral `K_job` envelopes (`MDOCSTR2` `64 KiB` `STREAM AEAD`) support background sync and shred on remote `ACK`. Share imports seal asymmetrically through `RFC 9180` `HPKE` (`MDOCHPK1`) without unlocking the vault.
- **Sovereign self-hosted sync:** In-process `reqwest` + `rustls` (`aws-lc-rs`; zero `OpenSSL`, zero `nsurlsessiond`, zero Android `dataSync` foreground services) syncs directly to `Paperless-ngx` (API `v10`/`v9`) and stateless `Git Smart HTTP(S) + Git LFS` (`128 KiB` constant-RAM `Packfile v2`, zero `libgit2`).
- **Hermetic offline builds and clean-room ML:** `flake.nix` pins every compiler, SDK, linter, Vale style pack, and the offline RustSec advisory database. All caches stay inside `.direnv/`, with zero proprietary Google GMS or non-clean-room ML assets.

## Architecture

```mermaid
flowchart LR
    IOS["apps/ios\n(SwiftUI + CryptoKit ShareExt)"] --> FFI["macrodoc-ffi\n(UniFFI + 15-fn C ABI + Rust JNI)"]
    AND["apps/android\n(Compose + API 37)"] --> FFI
    FFI --> ENG["macrodoc-engine\n(page_pipeline, governor, packs, outbox, sync)"]
    ENG --> IMG["macrodoc-imaging\n(G=H+delta, CPU tiles, JBIG2 Seg 39, PDF/A-3u)"]
    ENG --> ML["macrodoc-ml\n(ort, PP-OCRv5 CTC, rxing, witnesses)"]
    ENG --> VLT["macrodoc-vault\n(MDOCSTR2, HPKE, HKDF, SQLCipher/FTS5)"]
```

| Directory / Crate | Role |
| :--- | :--- |
| [`crates/macrodoc-imaging`](crates/macrodoc-imaging/README.md) | Tier 0 (`#![forbid(unsafe_code)]`): types, `G = H + delta`, CPU tile pipeline, `Segment Type 39` `JBIG2`, `PDF/A-3u` |
| [`crates/macrodoc-ml`](crates/macrodoc-ml/README.md) | Tier 1 (`#![forbid(unsafe_code)]`): offline `ort`, LM-free `PP-OCRv5` `CTC`, `rxing`, grounded extraction, SHA-256 registry |
| [`crates/macrodoc-vault`](crates/macrodoc-vault/README.md) | Tier 1: `MDOCSTR2`, `MDOCHPK1`, `MDOCBAK1`, `HKDF` keyring, encrypted spool, `SQLCipher` + `FTS5` CAS |
| [`crates/macrodoc-engine`](crates/macrodoc-engine/README.md) | Tier 2 (`#![forbid(unsafe_code)]`): shipped `page_pipeline`, OS governor, signed model packs, `AFU` outbox, TLS/SSRF, PDF audit, sync |
| [`crates/macrodoc-ffi`](crates/macrodoc-ffi/README.md) | Tier 3: `UniFFI` `< 4 KiB` control plane, 15-function `extern "C"` data plane, direct Rust Android `JNI` |
| [`crates/macrodoc-tools`](crates/macrodoc-tools/README.md) | Tier 3: host CLIs (`macrodoc-pipeline-bench`, `macrodoc-validate-mesh`, `macrodoc-bench-eval`, `macrodoc-pack-tool`) |
| `apps/{ios,android}` | Native `iOS 27` (`SwiftUI`) and `Pixel Android 17` (`Jetpack Compose`) mobile shells |
| `python/src/macrodoc_dev` | Unified `uv`-managed Python CLI (`pyproject.toml` + `uv.lock`) for QA, local services, benchmarks, icon rendering, and clean-room ML |
| `packaging/{fdroid,altstore,obtainium}` | Reproducible F-Droid recipe, `AltStore PAL`/`SideStore` source feed, and `Obtainium` release feed |
| `scripts/` & `nix/` | Standalone `m-*` operator wrappers and pure Nix flake modules |

## Quickstart (Hermetic Nix)

Install [Nix](https://nixos.org/) with flakes enabled, clone the repository, fetch locked Rust crates into `.direnv/cache/cargo` once, and verify the entire offline stack:

```bash
git clone https://github.com/sealambda/macrodoc.git
cd macrodoc
nix develop --command env CARGO_NET_OFFLINE=false cargo fetch --locked
nix develop --offline --command m-env-doctor
nix develop --offline --command m-check && nix develop --offline --command m-pdfa
```

Start with [First Local Build and Synthetic Scan](docs/tutorials/first-local-build-and-scan.md) for the step-by-step walkthrough of `m-env-doctor`, `m-check`, and `m-pdfa`. Then follow the how-to guides for [iOS](docs/how-to/build-and-deploy-ios.md), [Android](docs/how-to/build-and-verify-android.md) (passing `m-android --online` once to populate `.direnv/cache/gradle`), [Model Packs](docs/how-to/provision-model-packs.md), and [Sync E2E & Benchmarks](docs/how-to/run-sync-e2e-and-benchmarks.md).

## Documentation

`Macrodoc` follows [Diátaxis](https://diataxis.fr/) and [MADR 4.0](https://adr.github.io/madr/):

- **Start here:** [`docs/README.md`](docs/README.md)
- **Tutorials:** [First Local Build and Synthetic Scan](docs/tutorials/first-local-build-and-scan.md)
- **How-To Guides:** [iOS](docs/how-to/build-and-deploy-ios.md) · [Android](docs/how-to/build-and-verify-android.md) · [Model Packs](docs/how-to/provision-model-packs.md) · [Sync E2E & Benchmarks](docs/how-to/run-sync-e2e-and-benchmarks.md) · [Clean-Room Training](docs/how-to/train-cleanroom-models.md)
- **Reference:** [CLI & Commands](docs/reference/cli-and-commands.md) · [Workspace & FFI](docs/reference/workspace-and-ffi.md) · [Crypto & Storage](docs/reference/cryptography-and-storage-formats.md) · [Provenance & Budgets](docs/reference/cleanroom-provenance-and-budgets.md) · [Hardware Benchmarks](docs/reference/hardware-benchmarks.md)
- **Explanation:** [Zero-Hallucination Pipeline](docs/explanation/zero-hallucination-pipeline.md) · [Security & Threat Model](docs/explanation/security-and-threat-model.md) · [Distribution & Sovereignty](docs/explanation/distribution-and-sovereignty.md)
- **Architecture Decisions:** [`docs/decisions/README.md`](docs/decisions/README.md) (`ADR-0001` through `ADR-0012`)

## License and Governance

- **First-party code:** [Mozilla Public License 2.0 (`MPL-2.0`)](LICENSE) without Exhibit B. It enforces file-level weak copyleft on distributed changes to Covered Software files, keeps Secondary-License compatibility, and imposes no trigger on internal local use.
- **Contributions:** Developer Certificate of Origin ([`DCO 1.1`](https://developercertificate.org/)) by `git commit -s` (zero CLA; contributors retain copyright). See [`CONTRIBUTING.md`](CONTRIBUTING.md).
- **Non-code assets and weights:** `sRGB-v4.icc`, clean-room manifests, and `MacroDoc-Synth3D-CC0` renders use `CC0-1.0` (`SQLite` uses `blessing`; neither is an `OSI`-approved license). `pdf.ttf` and out-of-Git `PP-OCRv5` / `core-cv` checkpoints use `Apache-2.0`. Full SPDX mappings live in [`REUSE.toml`](REUSE.toml). *(Informational summary, not legal advice.)*
- **Security and Conduct:** Report vulnerabilities privately through [`SECURITY.md`](SECURITY.md); community expectations live in [`CODE_OF_CONDUCT.md`](CODE_OF_CONDUCT.md).
