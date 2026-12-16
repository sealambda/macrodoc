# Single Shipped CPU Tile Kernel and Deferred GPU Acceleration

- **Status:** accepted
- **Date:** 2026-12-15
- **Scope:** `crates/macrodoc-imaging`, `crates/macrodoc-engine`, `crates/macrodoc-ffi`, `apps/ios`

## Context and Problem Statement

Maintaining duplicate `Lanczos-3`, linear-light photometric envelope, and `Sauvola` `MRC` kernels across Rust CPU, iOS `Metal` (`MSL`), and Android `Vulkan`/`WGSL` multiplied maintenance cost and bug-duplication risk. Physical profiling on `iPhone 16 Pro Max` (`A18 Pro`, `iOS 27.2.1`) determined whether GPU tile kernels earned their complexity.

## Decision Drivers

- Require `~2×` end-to-end speedup on real flagship hardware to justify maintaining a second GPU tile implementation.
- Eliminate duplicate pixel-math bugs across backends and reduce mobile memory footprint and FFI surface area.
- Keep `4096×5120` capture-to-PDF fast (`< 1 s`) and well under the `<= 418 MiB` RSS cap.

## Considered Options

- **Option 1:** Route all iOS, Android, and host document tiles through the single deterministic CPU tile kernel in `macrodoc-imaging::tile_pipeline`. Delete `MacrodocMetal` and Android `Vulkan`/`WGSL` compute programs, and defer GPU re-evaluation until CPU optimization finishes.
- **Option 2:** Keep `MacrodocMetal` on iOS alongside Rust CPU on Android and host.
- **Option 3:** Maintain three parallel tile implementations (Rust CPU, iOS `Metal`, and Android `Vulkan`/`WGSL` through `naga`).

## Decision Outcome

Chosen option: **Option 1**, based on direct `A18 Pro` measurements ([Hardware Benchmarks](../reference/hardware-benchmarks.md)). `MacrodocMetal` delivered only **`1.16×`** end-to-end speedup at `2048×2560` (`934.51 ms` versus `1,081.27 ms`) and **`1.18×`** at `4096×5120` (`4,372.35 ms` versus `5,178.61 ms`). Non-tile stages consumed `76.3%` (`~4.1 s`) of wall time, far below the `2×` bar.

### Consequences

- Good, because deleting `MacrodocMetal` removed `2,457` net lines and dropped `IOSurfaceRef` per-page retention. Pixel-math fixes (including the `Sauvola` dark-interior hollow-stroke guard) now live in one `#![forbid(unsafe_code)]` Rust module.
- Good, because fixing the real non-tile bottlenecks cut `4096×5120` CPU wall time by **`5.84×–6.26×`** (`5,354.80 ms -> 855–917 ms`, `879 ms` warm) at `207.7 MiB` steady RSS. These gains came from bounded barcode ROI handoff, direct `NV12` band streaming, SIMD `Lanczos` LUT, parallel `MRC`, and `100/150 DPI` harmonic fill.
- Bad, because raw 20-tile compute alone ran `5.18×` faster on the `A18 Pro` GPU (`250.66 ms` versus `1,298.45 ms`). If future profiling shows CPU tile math exceeding `~45%` of total wall time, contributors can re-evaluate a lean gather-only GPU kernel.

### Verification Seam

- `m-check`, `m-pdfa`, and physical `iPhone 16 Pro Max` `MemoryMetricsTests` (`4096×5120`, `Release`).
