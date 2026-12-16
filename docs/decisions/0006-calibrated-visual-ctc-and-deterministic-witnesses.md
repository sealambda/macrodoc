# Calibrated Visual `CTC` `OCR` and Deterministic Grounded Extraction

- **Status:** accepted
- **Date:** 2026-12-15
- **Scope:** `crates/macrodoc-ml`, `crates/macrodoc-engine`

## Context and Problem Statement

On-device language models (`SLMs`), OS OCR spell-correction (`usesLanguageCorrection = true`), and uncalibrated `CTC` decoding routinely alter rare names, invoice IDs, or digits silently. Auto-regressive models also add `> 100 MiB` of KV-cache pressure on side-loaded devices.

## Decision Drivers

- Achieve `100.00%` critical-digit precision (abstaining to `null` / `NEEDS_REVIEW` rather than fabricating a digit).
- Bind every extracted field to an auditable `[token_start, token_end]` span in the OCR transcript.
- Keep OCR latency and RAM bounded on `<= 418 MiB` side-loaded builds.

## Considered Options

- **Option 1:** `PP-OCRv5_mobile_det` and `PP-OCRv5_mobile_rec` visual `CTC` decoding with temperature scaling (`T > 1`), zero language-model auto-correction, and lazy two-perturbation consensus on candidate digit, currency, or ID lines. Combine `rxing` barcode consensus (`>= 3` scan lines for checksum-free 1D codes; single-pass for checksum-protected formats) with deterministic whole-batch grounded validators (`sum(lines) == total`, `base + VAT == total`, `total == payment`, `tendered - change == total`, `ISO 13616` IBAN, `Luhn`, `GS1`, `ICAO 9303`, strict dates).
- **Option 2:** Pair `PP-OCRv5` with an on-device quantized LLM (`Qwen3-0.6B` / `llama.cpp`) constrained by `GBNF` plus `GLiNER`/`Granite` embedding extraction.
- **Option 3:** Delegate OCR to Apple `Vision` / Google `ML Kit` with built-in language correction enabled.

## Decision Outcome

Chosen option: **Option 1**. Removing `llama.cpp`, `GLiNER`, and `Granite` cut `~3,200` lines and `> 100 MiB` of peak RAM. Deterministic whole-batch arithmetic and check-digit witnesses provide verifiable zero-hallucination guarantees.

### Consequences

- Good, because extracted values emit strictly `VERIFIED`, keyword-anchored `CANDIDATE_PREFILL`, or `null` / `NEEDS_REVIEW`, with exact `[token_start, token_end]` pointers.
- Good, because residual tail folding in `softmax_temperature` prevents collapse across `PP-OCRv5`'s `18,385` output classes, and `XNNPACK` / CPU execution avoids `CoreML` `QDQ INT8` runtime failures.
- Bad, because free-form semantic summarization of unstructured prose is out of scope; structured extraction focuses on financial, date, barcode, and identifier fields.

### Verification Seam

- `cargo nextest run --offline --locked --release -p macrodoc-ml` (`ocr_pipeline`, `barcode_gate`, `grounded_validators`).
- `m-pdfa` and `m-bench self-test` (`digit_precision = 100.00%`).
