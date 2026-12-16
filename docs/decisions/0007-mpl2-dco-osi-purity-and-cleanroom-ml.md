# `MPL-2.0` + `DCO 1.1`, `OSI`/`CC0` License Purity, and Clean-Room ML

- **Status:** accepted
- **Date:** 2026-12-15
- **Scope:** Whole repository, `deny.toml`, `REUSE.toml`, `pyproject.toml`, `apps/android/gradle/verification-metadata.xml`

## Context and Problem Statement

Document-scanning ecosystems routinely mix `AGPL-3.0` engines, `IJG`-licensed JPEG codecs, `OpenSSL`, non-commercial ML datasets (`Doc3D`, `WarpDoc`, `DIR300`), and proprietary Google Play Services SDKs. Any single contaminated dependency or dataset breaks reproducible FOSS distribution and exposes contributors to licensing friction.

## Decision Drivers

- Choose a copyleft-protective yet mobile-distributable license for first-party code without imposing a Contributor License Agreement (`CLA`).
- Guarantee every transitive Rust, Android, iOS, and ML training input carries verifiable, compatible open terms.
- Keep Git repositories free of opaque binary model or GPU compute program blobs.

## Considered Options

- **Option 1:** License first-party source under `MPL-2.0` (without Exhibit B, preserving Secondary-License compatibility) and `DCO 1.1` (`Signed-off-by:`). Restrict code dependencies to vetted `OSI`-approved licenses (`deny.toml`), allowing `CC0-1.0`, SQLite `blessing`, and `SIL OFL-1.1` fonts for non-code assets. Train `DocSeg` and `UVDoc` from the beginning on clean-room `MacroDoc-Synth3D-CC0`, and keep `.onnx`/`.gguf` weights out of Git.
- **Option 2:** License under `AGPL-3.0` or `GPL-3.0` and pull third-party academic document datasets (`Doc3D` / `WarpDoc`).
- **Option 3:** License under `MIT`/`Apache-2.0` and rely on proprietary Apple/Google ML SDKs (`ML Kit`, `AICore`).

## Decision Outcome

Chosen option: **Option 1**. `MPL-2.0` provides file-level weak copyleft on distributed changes to Covered Software files while allowing Larger Work combinations. Retaining Secondary-License compatibility covers GPL/LGPL/AGPL scripts such as Blender `bpy`, and `DCO 1.1` preserves contributor copyright with zero CLA friction. *(Informational summary, not legal advice.)*

### Consequences

- Good, because `cargo deny --offline --locked check all` (against a Nix-pinned offline RustSec advisory DB), `reuse lint`, `verification-metadata.xml` (`dependenciesInfo.includeInApk = false`), and `ruff` `TID251` banned-hub rules enforce purity mechanically on every run.
- Good, because `gamut-jpeg`, `hayro-syntax`, `sRGB-v4.icc` (`CC0-1.0`), `pdf.ttf` (`Apache-2.0`), `rxing`, and `ort` (`default-features = false`) keep `OpenSSL`, `IJG`, `libgit2`, `PDFium`, and Google GMS completely out of the dependency graph.
- Bad, because training clean-room `UVDoc-Crease-65x45` from synthetic 3D renders takes dedicated GPU compute rather than fine-tuning non-commercial academic weights.

### Verification Seam

- `m-check` (`cargo deny --offline --locked check all`, `reuse lint`, `run_banned_blob_check`, `ruff` `TID251`, `m-check` GMS metadata check, `cleanroom` contract JSON check).
- `lefthook` `commit-msg` enforces `Signed-off-by:` DCO trailers and blocks AI `Co-authored-by:` trailers.
