# Lossless `Segment Type 39` `JBIG2` and `PDF/A-2b` `MRC` Output

- **Status:** accepted
- **Date:** 2026-12-15
- **Amended by:** [ADR-0013](0013-pdfa3u-and-canonical-document-metadata.md)
- **Scope:** `crates/macrodoc-imaging`, `scripts/m-pdfa.sh`

## Context and Problem Statement

Archival documents need compact, searchable `PDF/A-2b` (`ISO 19005-2`) files without exposing users to lossy `JBIG2` symbol-dictionary digit swaps (`Segment Type 0`), `IJG`-licensed JPEG encoders, dropped punctuation, or Apple `ColorSync` ICC profile warnings.

## Decision Drivers

- Guarantee bit-exact (`XOR == 0`) 1-bit foreground text masks with zero possibility of glyph substitution.
- Maintain strict `OSI` / `CC0` license purity (no `mozjpeg`, `libjpeg-turbo`, or `jpeg-encoder`).
- Render cleanly with zero warnings across `verapdf --flavour 2b`, `Poppler` `pdftoppm`, `hayro-jbig2`, and iOS `PDFKit`.

## Considered Options

- **Option 1:** Pure-Rust `#![forbid(unsafe_code)]` `ITU-T T.88` Clause 7.3 `Segment Type 39` (`Immediate Lossless Generic Region`, 3-row rolling shift register, `ISO 32000-1 §7.4.7` `Type 48`/`49` framing) with lossless 1-bit `/FlateDecode` (`/Decode [1.0 0.0]`) fallback. Pair with `gamut-jpeg`, `sRGB-v4.icc` (`CC0-1.0`, ICC v4.2), `Tesseract` `pdf.ttf` (`Apache-2.0`) `3 Tr` `Tz`-calibrated text, punctuation rescue, and `100/150 DPI` masked down-sampling (`150 DPI 4:4:4` for colored text).
- **Option 2:** Lossy `JBIG2` symbol dictionary encoding (`Segment Type 0`) or `Type 38` generic refinement.
- **Option 3:** Single-layer full-resolution JPEG without `MRC` separation (large file sizes and soft edges on text).

## Decision Outcome

Chosen option: **Option 1**, because compiling zero symbol-dictionary or lossy segment encoders makes `JBIG2` character substitution structurally impossible while achieving `~30–270 KiB/page` archival `PDF/A-2b` output.

### Consequences

- Good, because replacing `sRGB-v2-micro.icc` with `sRGB-v4.icc` (`480 B`) eliminated all iOS 27 `ColorSync` overlapping-tag warnings while keeping `13/13` `veraPDF 2b` compliance.
- Good, because `MqEncoder::finish()` suppresses trailing pending `0xFF` before `0xFF 0xAC` so `Poppler` `JBIG2Stream` decodes cleanly. Both `m-check` and `m-pdfa` verify bit-exact parity against independent `hayro-jbig2` (skipping redundant in-memory self-decode in Release runtime).
- Good, because Layer 2 short-circuits only when connected background residual stays `<= 0.04` (`area >= 24 px`). Faint stamps and highlighter strokes survive intact, and `PP-OCRv5` text boxes override `PP-DocLayout-S` figure exclusions.
- Bad, because lossless `Segment Type 39` produces slightly larger foreground masks than lossy `Type 0` symbol dictionaries.

### Verification Seam

- `m-pdfa` (`verapdf --flavour 2b`, `pdftoppm`, `macrodoc-pipeline-bench` `JBIG2 XOR == 0`).
- `macrodoc-imaging` `hayro-jbig2` round-trip tests and iOS `SqlcipherLinkageTests.testPdfKitRendersExportedSeg39Jbig2NonInverted`.
