# Direct `NV12` Band Streaming, Single Page Pipeline, and OS Governor

- **Status:** accepted
- **Date:** 2026-12-15
- **Scope:** `crates/macrodoc-engine`, `crates/macrodoc-ffi`, `crates/macrodoc-tools`
- **Amended by:** [ADR-0016](0016-flatbed-photometry-planar-geometry-and-rust-capture-contracts.md), which moves the center ROI rule into Rust and sets `ImageReader maxImages = 1`.

## Context and Problem Statement

Earlier iterations maintained two separate page pipelines (`orchestrator.rs` for benchmarks versus inline tile/band logic in `frame_plane.rs` for mobile). That design encrypted and decrypted intermediate tiles to flash twice on the hot path and risked OOM kills without real OS memory signals.

## Decision Drivers

- Guarantee local offline benchmarks and E2E suites execute the exact page pipeline shipped to mobile devices.
- Never allocate full-frame `48–50 MP` `RGBA` buffers; keep `4096×5120` capture-to-PDF RSS `<= 418 MiB`.
- Eliminate redundant intermediate flash crypto I/O on resident captures while keeping disk spooling available for overflow.

## Considered Options

- **Option 1:** Route all exported C ABI PDFs, `macrodoc-pipeline-bench`, and E2E suites through a single `#![forbid(unsafe_code)]` `macrodoc_engine::page_pipeline`. Sample directly from resident `NV12` surfaces into reusable `256`-row band buffers without tile crypto round-trips. Drive `MemoryGovernor` from real OS signals (`notifySystemPressure`, Mach `task_vm_info` `phys_footprint`, `/proc/self/status` `VmRSS`, `ort` `memory.enable_memory_arena_shrinkage = "cpu:0"`).
- **Option 2:** Keep a separate benchmark `orchestrator.rs` alongside mobile `frame_plane.rs` and spool every tile through encrypted flash.

## Decision Outcome

Chosen option: **Option 1**. Unifying on `macrodoc_engine::page_pipeline` deleted `1,129` duplicated lines (`orchestrator.rs`) and proved byte-identical PDF output between C ABI and benchmark paths. It also cut `4096×5120` iPhone 16 Pro Max latency from `2,024 ms` down to `855–917 ms` (`207.7 MiB` steady RSS).

### Consequences

- Good, because `c_abi_and_bench_pipeline_emit_byte_identical_pdf` prevents silent divergence between offline tests and mobile builds.
- Good, because `ort` arena shrinkage (`memory.enable_memory_arena_shrinkage = "cpu:0"` on `RunOptions`) releases transient inference peaks across all ONNX sessions.
- Bad, because band-streaming pipelines require strict row-order coordination between tile sampling, 256-row barcode/OCR stages, and `StreamingPdfA2bBuilder`.

### Verification Seam

- `macrodoc-ffi` integration tests (`shipped_c_abi_golden_multi_tile_barcode_and_non_inverted_polarity`, `c_abi_and_bench_pipeline_emit_byte_identical_pdf`).
- `m-pdfa` (`macrodoc-pipeline-bench`) and physical `iPhone 16 Pro Max` `MemoryMetricsTests` (`4096×5120`, `207.7 MiB <= 418 MiB`).
