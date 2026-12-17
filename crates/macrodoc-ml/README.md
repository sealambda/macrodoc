# `macrodoc-ml`

Offline `ONNX Runtime` execution, LM-free `PP-OCRv5` calibrated `CTC` decoding, multi-scanline `rxing` barcode consensus, local model-pack SHA-256 verification, and deterministic grounded extraction.

## Workspace Tier and Safety

- **DAG tier:** Tier 1 (depends only on `macrodoc-imaging`).
- **Unsafe policy:** `#![forbid(unsafe_code)]`.

## Module Map

| Module | Responsibility | Key Invariant |
| :--- | :--- | :--- |
| `ort_runtime` | Dynamic `ort` (`default-features = false`) loader, `DocSeg`, `UVDoc`, and `PP-DocLayout-S` runners | Sets `memory.enable_memory_arena_shrinkage = "cpu:0"` on every run; geometric fallback when `DocSeg` is absent |
| `ocr_pipeline` | `PP-OCRv5_mobile_det` and `PP-OCRv5_mobile_rec` greedy visual `CTC` decoding | Temperature scaling, zero language-model auto-correction, lazy two-perturbation consensus |
| `barcode_gate` | `rxing` (`default-features = false`) multi-scanline decoder across 1D/2D barcode formats | Requires agreeing scan lines on checksum-free barcodes ([`AGENTS.md`](../../AGENTS.md) invariant 4) |
| `grounded_validators` | Whole-batch arithmetic, check-digit (`IBAN`, `Luhn`, `GS1`, `ICAO 9303`), and date extraction | Represents every extracted value as an exact `[token_start, token_end]` OCR pointer |
| `model_registry` | Local installed-pack registry, clean `pack_id` checks, and SHA-256 verification | Never downloads from networks or trusts unverified `.onnx` files |

## Key Contracts and Non-Goals

- Emit only `VERIFIED`, keyword-anchored `CANDIDATE_PREFILL`, or `null` / `NEEDS_REVIEW`; never invent or spell-correct digits, totals, `IBAN` codes, or dates. See [`AGENTS.md`](../../AGENTS.md) invariant 4 and [ADR-0006](../../docs/decisions/0006-calibrated-visual-ctc-and-deterministic-witnesses.md).
- Keep all weights out of Git and verify local files by SHA-256 before opening `ort` sessions. Pack signing, LAN catalog fetching, and atomic `tar.zst` installation live in `macrodoc-engine::model_packs`. See [ADR-0007](../../docs/decisions/0007-mpl2-dco-osi-purity-and-cleanroom-ml.md).
- Exclude generative LLMs, `CoreML` proprietary SDK shims, and `Google ML Kit` completely.

## Verification

```bash
cargo nextest run --offline --locked --release -p macrodoc-ml
RUSTDOCFLAGS="-D warnings" cargo doc --offline --locked --no-deps -p macrodoc-ml
```
