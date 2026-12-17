# Architecture Decision Records (`MADR 4.0`)

`Macrodoc` records binding architectural choices as [MADR 4.0](https://adr.github.io/madr/) documents. [`AGENTS.md`](../../AGENTS.md) states each current rule and its thresholds, and it wins where a record disagrees. A record states one decision as of its date. After acceptance, change only its `Status`, `Amends`, and `Amended by` lines, and write a changed decision as a new record. A wording fix that keeps the meaning is the one exception.

## Active Decisions

| ID | Decision | Status | Primary Crates / Areas |
| :---: | :--- | :---: | :--- |
| [0001](0001-native-shells-and-two-plane-rust-ffi.md) | Native `iOS 27+` / `Android 17+` Shells and Two-Plane Rust FFI | accepted, amended | `macrodoc-ffi`, `apps/ios`, `apps/android` |
| [0002](0002-optical-framing-ois-gate-and-single-pose-nv12.md) | `1.5×` Optical Framing, Post-`OIS` Gate, and Single-Pose `NV12` Capture | accepted, amended | `macrodoc-imaging`, `apps/ios`, `apps/android` |
| [0003](0003-projective-residual-backward-geometry.md) | Deterministic Projective+Residual Backward Geometry (`G = H + delta`) | accepted, amended | `macrodoc-imaging`, `macrodoc-tools` |
| [0004](0004-lossless-jbig2-seg39-and-pdfa2b-mrc.md) | Lossless `Segment Type 39` `JBIG2` and `PDF/A-2b` `MRC` Output | accepted, amended | `macrodoc-imaging`, `m-pdfa` |
| [0005](0005-single-cpu-tile-kernel-and-deferred-gpu.md) | Single Shipped CPU Tile Kernel and Deferred GPU Acceleration | accepted | `macrodoc-imaging`, `macrodoc-engine` |
| [0006](0006-calibrated-visual-ctc-and-deterministic-witnesses.md) | Calibrated Visual `CTC` `OCR` and Deterministic Grounded Extraction | accepted | `macrodoc-ml`, `macrodoc-engine` |
| [0007](0007-mpl2-dco-osi-purity-and-cleanroom-ml.md) | `MPL-2.0` + `DCO 1.1`, `OSI`/`CC0` License Purity, and Clean-Room ML | accepted | Workspace, `deny.toml`, `python/` |
| [0008](0008-split-key-vault-mdocstr2-and-hpke-ingress.md) | Two-Tier Split-Key Vault, `MDOCSTR2`, and `MDOCHPK1` Ingress | accepted, amended | `macrodoc-vault`, `apps/ios`, `apps/android` |
| [0009](0009-direct-band-streaming-and-os-pressure-governor.md) | Direct `NV12` Band Streaming, Single Page Pipeline, and OS Governor | accepted, amended | `macrodoc-engine`, `macrodoc-ffi` |
| [0010](0010-in-process-transport-paperless-and-stateless-git-http.md) | In-Process `rustls`, `Paperless-ngx`, and Stateless `Git Smart HTTP + LFS` | accepted | `macrodoc-engine`, `m-services` |
| [0011](0011-android17-direct-rust-jni-16kb-elf-and-dual-ios-packaging.md) | `Android 17` Direct Rust `JNI`, `16 KiB` ELF, and Dual iOS Packaging | accepted | `macrodoc-ffi`, `apps/`, `packaging/` |
| [0012](0012-hermetic-nix-direnv-isolation-and-unified-python-tooling.md) | Hermetic Nix Flake, `.direnv/` Isolation, Zero-Trust QA, and `macrodoc-dev` | accepted | `flake.nix`, `nix/`, `scripts/`, `python/` |
| [0013](0013-pdfa3u-and-canonical-document-metadata.md) | `PDF/A-3u` Archival Container and Canonical `macrodoc.record.v1` Metadata | accepted | `macrodoc-imaging`, `macrodoc-engine`, `macrodoc-vault` |
| [0014](0014-local-first-vault-viewing-and-clean-share.md) | Local-First Vault Gallery, RAM-First Viewing, and Default-ON `PDF/A-2u` Clean Share | accepted | `macrodoc-vault`, `macrodoc-engine`, `macrodoc-ffi`, `apps/` |
| [0015](0015-tier0-search-eval-gated-semantics-and-hold-to-compare.md) | Deterministic Tier-0 Multilingual Search, Eval-Gated Semantics, and Pre-Save Hold-to-Compare | accepted | `macrodoc-vault`, `macrodoc-engine`, `apps/` |
| [0016](0016-flatbed-photometry-planar-geometry-and-rust-capture-contracts.md) | Flatbed Photometry, Planar-Only Shipped Geometry, and Rust-Owned Capture Contracts | accepted | `macrodoc-imaging`, `macrodoc-engine`, `macrodoc-ffi`, `apps/` |

## Authoring a New Decision

Copy [`template.md`](template.md) to the next four-digit sequence number (`NNNN-short-kebab-title.md`), and add it to the table above. A decision that changes an earlier record names it on the `Amends` line. Link back too: add an `Amended by` line to the earlier record, and mark that record `amended` in the table. Update [`AGENTS.md`](../../AGENTS.md) if the decision adds or changes a gate-enforced invariant.
