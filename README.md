# Macrodoc

<p align="center">
  <img src="docs/assets/macrodoc-icon.png" alt="Macrodoc app icon: a key cap whose display shows a document under a scan line" width="128">
</p>

<p align="center">
  <strong>A document scanner and encrypted archive that never invents a pixel or a digit.</strong><br>
  Native apps for iOS and Pixel Android on a shared Rust core. No account, no cloud, no telemetry.
</p>

<p align="center">
  <a href="LICENSE"><img src="https://img.shields.io/badge/license-MPL--2.0-blue" alt="License: MPL-2.0"></a>
  <a href="https://github.com/sealambda/macrodoc/actions/workflows/ci.yml"><img src="https://github.com/sealambda/macrodoc/actions/workflows/ci.yml/badge.svg?branch=main" alt="CI status"></a>
</p>

<p align="center">
  <a href="docs/README.md">Documentation</a> ·
  <a href="#quickstart">Quickstart</a> ·
  <a href="CONTRIBUTING.md">Contributing</a> ·
  <a href="SECURITY.md">Security</a>
</p>

## Status

> [!NOTE]
> Macrodoc is pre-release: no tagged build exists yet, and the first release will be `1.0.0`.

- **Platforms:** iOS 27 or later, and Google Pixel on Android 17 (`arm64-v8a`) or later. Older systems are out of scope by design.
- **Measured:** capture at `4096×5120` runs on a physical iPhone 16 Pro Max. [Hardware Benchmarks](docs/reference/hardware-benchmarks.md) holds the numbers and lists the device gates that are still open.
- **Distribution:** [Distribution and Sovereignty](docs/explanation/distribution-and-sovereignty.md) covers the store-free channels, and [`packaging/fdroid/README.md`](packaging/fdroid/README.md) lists what blocks the F-Droid submission.

## What it guarantees

- **No invented content.** Every output pixel comes from a camera measurement. Text masks use lossless compression, and OCR reads characters without a language model that "corrects" them. See [Zero-Hallucination Pipeline](docs/explanation/zero-hallucination-pipeline.md).
- **An archive that stays encrypted.** Documents live in an encrypted vault, and the app wipes its key when the screen locks. The archive format is `PDF/A-3u`. See [Security and Threat Model](docs/explanation/security-and-threat-model.md).
- **Sync only to servers you run.** Macrodoc talks directly to your own `Paperless-ngx` or Git server and to nothing else. See [Distribution and Sovereignty](docs/explanation/distribution-and-sovereignty.md).
- **Builds you can reproduce.** One Nix flake pins every tool, builds run offline, and the models train on clean-room data under open licenses. See [Clean-Room Provenance and Budgets](docs/reference/cleanroom-provenance-and-budgets.md).

## Architecture

```mermaid
flowchart LR
    IOS["apps/ios\n(SwiftUI)"] --> FFI["macrodoc-ffi\n(UniFFI, C ABI, JNI)"]
    AND["apps/android\n(Jetpack Compose)"] --> FFI
    FFI --> ENG["macrodoc-engine\n(page pipeline, sync)"]
    ENG --> IMG["macrodoc-imaging\n(geometry, JBIG2, PDF/A-3u)"]
    ENG --> ML["macrodoc-ml\n(OCR, barcodes, extraction)"]
    ENG --> VLT["macrodoc-vault\n(encrypted storage, search)"]
```

| Path | Role |
| :--- | :--- |
| [`crates/macrodoc-imaging`](crates/macrodoc-imaging/README.md) | Geometry, the CPU tile pipeline, lossless `JBIG2`, and `PDF/A-3u` output |
| [`crates/macrodoc-ml`](crates/macrodoc-ml/README.md) | Offline OCR, barcodes, and grounded field extraction |
| [`crates/macrodoc-vault`](crates/macrodoc-vault/README.md) | Encrypted storage formats, key handling, backups, and search |
| [`crates/macrodoc-engine`](crates/macrodoc-engine/README.md) | The page pipeline, memory governor, model packs, and sync |
| [`crates/macrodoc-ffi`](crates/macrodoc-ffi/README.md) | The control plane and the zero-copy frame plane for both apps |
| [`crates/macrodoc-tools`](crates/macrodoc-tools/README.md) | Host command-line tools for benchmarks, validation, and packs |
| `apps/ios`, `apps/android` | The native app shells |
| `python/src/macrodoc_dev` | Python tooling for QA, local services, benchmarks, and training |
| `packaging/` | F-Droid, AltStore, and Obtainium release metadata |
| `scripts/`, `nix/` | The `m-*` commands and the Nix flake modules |

[Workspace and FFI](docs/reference/workspace-and-ffi.md) describes the crate layers and the boundaries between them.

## Quickstart

Install [Nix](https://nixos.org/) with flakes enabled. The first command needs the network once; the rest run offline.

```bash
git clone https://github.com/sealambda/macrodoc.git
cd macrodoc
nix develop --command env CARGO_NET_OFFLINE=false cargo fetch --locked
nix develop --offline --command m-env-doctor
nix develop --offline --command m-check
nix develop --offline --command m-pdfa
```

[First Local Build and Synthetic Scan](docs/tutorials/first-local-build-and-scan.md) explains each step. To build the apps, follow the [iOS](docs/how-to/build-and-deploy-ios.md) or [Android](docs/how-to/build-and-verify-android.md) guide.

## Documentation

[`docs/README.md`](docs/README.md) is the index: tutorials, how-to guides, reference, explanation, and the [decision records](docs/decisions/README.md).

## Contributing

Contributions are welcome, including AI-assisted ones that say so. Read [`CONTRIBUTING.md`](CONTRIBUTING.md) first; everyone who takes part follows the [Code of Conduct](CODE_OF_CONDUCT.md).

## Security

Report a vulnerability privately as [`SECURITY.md`](SECURITY.md) describes. Never open a public issue for one.

## License

First-party code is under the [Mozilla Public License 2.0](LICENSE). [`REUSE.toml`](REUSE.toml) records the license of every other file. Examples are fonts, color profiles, and third-party text.
