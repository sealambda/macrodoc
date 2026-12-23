# Macrodoc

<p align="center">
  <img src="docs/assets/macrodoc-icon.png" alt="Macrodoc app icon: a key cap whose display shows a document under a scan line" width="128">
</p>

<p align="center">
  <strong>An open-source document scanner for iPhone and Android (Google Pixel), with on-device OCR and an encrypted archive.</strong><br>
  No account, no cloud service, no telemetry.
</p>

<p align="center">
  <a href="LICENSE"><img src="https://img.shields.io/badge/license-MPL--2.0-blue" alt="License: MPL-2.0"></a>
  <a href="https://github.com/sealambda/macrodoc/actions/workflows/ci.yml"><img src="https://github.com/sealambda/macrodoc/actions/workflows/ci.yml/badge.svg?branch=main" alt="CI status"></a>
</p>

<p align="center">
  <a href="docs/README.md">Documentation</a> ·
  <a href="#quickstart">Quickstart</a> ·
  <a href="#install-it-on-your-phone">Install</a> ·
  <a href="CONTRIBUTING.md">Contributing</a> ·
  <a href="SECURITY.md">Security</a>
</p>

Macrodoc turns photos of paper into searchable PDF/A files and keeps them encrypted on your phone. If you run a [Paperless-ngx](https://github.com/paperless-ngx/paperless-ngx) server, it can send them there.

## Why another scanner?

In 2013, Xerox copiers were caught [changing numbers in scanned documents](https://www.dkriesel.com/en/blog/2013/0802_xerox-workcentres_are_switching_written_numbers_when_scanning). To save space, they stored one copy of a character and reused it wherever another one looked similar. A 6 could come out as an 8, and the page still looked perfect.

Macrodoc is for papers where that matters, such as invoices, contracts, and tax records:

- **No swapped characters.** Macrodoc uses JBIG2, the image format behind the Xerox bug, but only its lossless mode. That mode never reuses one character for another. [How the pipeline works](docs/explanation/zero-hallucination-pipeline.md)
- **OCR never "corrects" your text.** It runs on the phone, without a language model. If the subtotal and tax it reads don't add up to the total, the app marks the document for review.
- **The archive stays locked.** Documents are encrypted on the phone, and the app wipes its key when the screen locks. [Security and threat model](docs/explanation/security-and-threat-model.md)
- **You choose where documents go.** The app sends them only to the server you set up.

## Status

> [!NOTE]
> Macrodoc is pre-release. There is nothing to download yet, so you build the app yourself. The first release will be `1.0.0`.

| | iPhone (iOS 27 or later) | Pixel (Android 17 or later) |
| :--- | :--- | :--- |
| Finds the page and straightens it | Yes, and you can move the corners | Not yet: it saves the whole photo |
| On-device OCR | Built in | After you [install the OCR models](docs/how-to/provision-model-packs.md) |
| Sends to Paperless-ngx | Yes | Yes |
| Sends to a Git repository | No settings screen yet | Yes |
| Tested on a real phone | [iPhone 16 Pro Max](docs/reference/hardware-benchmarks.md) | Not yet |

Two limits to know about: a curled or creased page keeps its curve in the scan, and OCR can misread text, so check important numbers against the page.

## Quickstart

You can try the scan pipeline without a phone. Install [Nix](https://nixos.org/) with flakes enabled; the pinned tools take about 12 GB of disk space. Then:

```bash
git clone https://github.com/sealambda/macrodoc.git
cd macrodoc
nix develop --command env CARGO_NET_OFFLINE=false cargo fetch --locked
MACRODOC_ALLOW_INIT_CORE_CV_PACK=1 nix develop --command m-models verify
```

The last command downloads the OCR models, adds bends and shadows to a generated invoice, and runs it through the same pipeline as the apps. Open `.direnv/models/fixtures/live_receipt_output.pdf` and search for the IBAN: that text comes from OCR.

The test tells the pipeline exactly how the page is bent, so it shows the PDF and OCR quality, not page detection. The variable allows a placeholder for the Pixel page-detection model, which isn't published yet.

[First Local Build and Synthetic Scan](docs/tutorials/first-local-build-and-scan.md) covers the full set of checks.

## Install it on your phone

- **iPhone:** you need a Mac with Xcode and an Apple ID. Follow [Install on Your Own iPhone](docs/how-to/build-and-deploy-ios.md#install-on-your-own-iphone).
- **Pixel:** follow [How to Build and Verify Android](docs/how-to/build-and-verify-android.md).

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

## Documentation

[`docs/README.md`](docs/README.md) is the index: tutorials, how-to guides, reference, explanation, and the [decision records](docs/decisions/README.md).

## Contributing

Contributions are welcome, including AI-assisted ones that say so. Read [`CONTRIBUTING.md`](CONTRIBUTING.md) first; everyone who takes part follows the [Code of Conduct](CODE_OF_CONDUCT.md).

## Security

Report a vulnerability privately as [`SECURITY.md`](SECURITY.md) describes. Never open a public issue for one.

## License

First-party code is under the [Mozilla Public License 2.0](LICENSE). [`REUSE.toml`](REUSE.toml) records the license of every other file. Examples are fonts, color profiles, and third-party text.
