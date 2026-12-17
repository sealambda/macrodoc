# Tier-0 Multilingual Search, Eval-Gated Semantics, and Hold-to-Compare

- **Status:** accepted
- **Date:** 2026-12-16
- **Scope:** `crates/macrodoc-vault`, `crates/macrodoc-engine`, `crates/macrodoc-ffi`, `apps/ios`, `apps/android`

## Context and Problem Statement

Users expect natural queries such as `"dinner last friday > 50€"` or `"cena el viernes pasado"` to work locally over encrypted receipts. They also expect an instant Before-vs-After check on newly scanned pages without bloating vault storage with multi-megabyte raw camera photos. Shipping speculative embedding models or 30-day persisted original captures without empirical evidence risks breaching the `<= 418 MiB` iOS memory ceiling and inflating `.mdocbackup` sizes.

## Decision Drivers

- Keep shipping local search deterministic, sub-millisecond, zero-dependency, and multilingual (`EN`/`ES`/`DE`/`FR`).
- Gate any opt-in semantic embedding pack strictly on an offline multilingual receipt evaluation achieving `>= +15` percentage points `Recall@10` lift over Tier-0 + `FTS5` within the `<= 418 MiB` RSS cap.
- Provide pixel-aligned Before-vs-After comparison before saving without persisting multi-megabyte raw camera frames in the vault.

## Considered Options

- **Option 1:**
  - Ship a pure-Rust, zero-dependency, table-driven multilingual query parser (`macrodoc-vault::query_parser`). Translate `EN`/`ES`/`DE`/`FR` relative/absolute dates, currency/amount comparisons, and explicit facets (`tag:`, `needs:review`, `has:barcode`, `origin:`) into `SQLCipher` predicates ahead of `FTS5` + trigram `RRF`.
  - Provide pre-save pixel-aligned **Hold-to-Compare** only (`render_aligned_compare_pair_rgba8`), sampling on demand across all four `PageSource` variants (resident and spooled `NV12`/`RGB8`) through the page's exact `BackwardDisplacementGrid`. Use a unit illumination grid for Before and the solved illumination + profile for After, and defer persisted 30-day original captures.
  - Run an offline 150-query multilingual receipt evaluation against `granite_embedding_97m.onnx` (`Apache-2.0`) before adding any `document_embeddings` table or embedding runtime.
- **Option 2:** Persist EXIF-stripped original camera captures for 30 days in `CAS` alongside every `50 KiB` `MRC` PDF.
- **Option 3:** Bundle an always-resident neural embedding or VLM query rewriter directly into vault schema `v3`.

## Decision Outcome

Chosen option: **Option 1**, because deterministic Tier-0 parsing solves temporal, numeric, and facet queries at `0.16 ms` median latency with zero extra RAM. On-demand Hold-to-Compare reuses the existing `6x6` `Lanczos-3` tile kernel with zero vault bloat.

### Offline Wave 5 Semantic Evaluation Evidence (2026-12-16)

An offline 150-query, 120-document `EN`/`ES`/`DE`/`FR` receipt evaluation tested plain `FTS5` + trigram, Tier-0 + `FTS5` + trigram, and adding `granite_embedding_97m.onnx` (`Apache-2.0`, CLS pooling, `384 B/doc` INT8 embeddings fused using 3-way `RRF`). The corpus excluded English category tags and included competing non-matching receipts on identical dates and price bands.

| System | Overall `Recall@10` | Overall `MRR@10` | Stratum B (Temporal/Numeric) | Stratum D (Semantic) | Stratum E (Combined) | Query `p50` |
| :--- | ---: | ---: | ---: | ---: | ---: | ---: |
| Plain `FTS5` + trigram | 32.79% | — | 0.00% | 0.83% | 0.00% | — |
| Tier-0 + `FTS5` + trigram (shipped) | 53.45% | 54.67% | 100.00% | 0.83% | 3.33% | 0.16 ms |
| Tier-0 + `FTS5` + Granite-97M INT8 | 92.72% | 88.39% | 100.00% | 83.62% | 95.22% | 2.44 ms |

- **Recall lift gate (`>= +15.0 pp`):** **PASS** (`+39.27 pp`, zero lexical regression on Strata A/B; Stratum E R-Precision `78.00%`).
- **RSS constraint (`<= 418 MiB`):** Isolated ORT + `granite_embedding_97m.onnx` (`seq_len = 192`, `arena_shrinkage = cpu:0`) peaked at `305.39 MiB` (`+258.75 MiB` delta). Parsing the `25.3 MB` `tokenizer.json` into a JSON DOM added ~280 MiB. Any follow-up Wave 5 opt-in semantic pack must lazy-load only while Vault Search pauses camera capture. It must also evict before 48 MP capture and ship a compact binary tokenizer table. Schema `v3` stays free of `document_embeddings` until that follow-up ships.

### Consequences

- Good, because shipping Tier-0 + `FTS5` + trigram delivers `100%` recall on exact and temporal/numeric/facet queries (`0.16 ms` p50) with zero extra binary size or RAM.
- Good, because Hold-to-Compare works identically for resident and spooled multi-page captures without keeping `5–10 MiB` raw photos in `.mdocbackup`.
- Good, because the empirical Wave 5 evaluation quantifies the `+39.27 pp` cross-lingual lift before anyone writes production ML indexing code. It also quantifies the exact `305 MiB` lazy-load and compact-tokenizer constraints.
- Bad, because conceptual cross-lingual queries without keyword overlap (`"black jeans"` matching `"denim trousers"`) wait for the opt-in Wave 5 semantic pack.

### Verification Seam

- `macrodoc-vault` `tests/query_parser.rs` (EN/ES/DE/FR dates, rollovers, currency ranges, facets, UI filter precedence, end-to-end `SQLCipher` search).
- `macrodoc-ffi` `hold_to_compare_and_imported_rgba8_ingest_work_pixel_aligned` test.
