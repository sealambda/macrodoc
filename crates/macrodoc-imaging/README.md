# `macrodoc-imaging`

Pure-Rust domain types, deterministic backward planar geometry, CPU tile processing, lossless `JBIG2` `Segment Type 39` encoding, and streaming `PDF/A-3u` `MRC` output. [`AGENTS.md`](../../AGENTS.md) invariants 1, 2, and 3 state the rules and thresholds.

## Workspace Tier and Safety

- **DAG tier:** Tier 0 (zero workspace crate dependencies).
- **Unsafe policy:** `#![forbid(unsafe_code)]`.

## Module Map

| Module | Responsibility | Key Invariant |
| :--- | :--- | :--- |
| `types` | Shared IDs (`DocUlid`), capture/archive profiles, and normalized Git path helpers | NFC-normalized relative POSIX paths with zero traversal segments |
| `arap_solver` | Closed-form 8-DoF `homography` `H`, crease-weighted Laplacian smoothing, aspect recovery | Bounded-domain univalence ([`AGENTS.md`](../../AGENTS.md) invariant 1) |
| `grid_raster` | Bicubic/bilinear `rasterization` of `65×45` displacement lattices into dense UV grids | Post-raster Jacobian clamp preserving local non-folding |
| `tile_pipeline` | `NV12` window extraction, `Lanczos-3` `resampling`, linear-light envelope, 3-layer `MRC` | Deterministic IEEE-754 CPU kernel; punctuation and thin-stroke rescue |
| `tile_pool` | Bounded reusable tile working-buffer scheduler (`TILE_POOL_BYTES`) | Constant working RAM without full-frame `48–50 MP` `RGBA` allocations |
| `jbig2_seg39` | `ITU-T T.88` Clause 7.3 `Immediate Lossless Generic Region` encoder and stream auditor | `Type 48`/`39`/`49` framing only; zero symbol dictionaries or lossy modes |
| `mrc_writer` | Streaming `PDF/A-3u` builder `StreamingPdfA3uBuilder` (`sRGB-v4.icc`, glyph-free `pdf.ttf`, `3 Tr` text, `macrodoc.json` attachment) | Lossless 1-bit `/FlateDecode` fallback; masked down-sampling ([`AGENTS.md`](../../AGENTS.md) invariant 3) |

## Key Contracts and Non-Goals

- Compute every rectified pixel strictly by backward sampling camera measurements over the planar `homography` `H`; never add pixel-synthesizing restoration models. Shipped pages defer the non-planar residual. See [ADR-0003](../../docs/decisions/0003-projective-residual-backward-geometry.md) and [ADR-0016](../../docs/decisions/0016-flatbed-photometry-planar-geometry-and-rust-capture-contracts.md).
- Encode foreground 1-bit masks only with lossless `Segment Type 39` (`JBIG2`) or lossless 1-bit `/FlateDecode`. See [ADR-0004](../../docs/decisions/0004-lossless-jbig2-seg39-and-pdfa2b-mrc.md) and [ADR-0013](../../docs/decisions/0013-pdfa3u-and-canonical-document-metadata.md).
- Execute all document tiles through the single deterministic CPU kernel; GPU `shader` backends stay out of this crate. See [ADR-0005](../../docs/decisions/0005-single-cpu-tile-kernel-and-deferred-gpu.md).
- Keep OCR, `ONNX Runtime`, encrypted storage, networking, and FFI boundaries in sibling crates.

## Verification

```bash
cargo nextest run --offline --locked --release -p macrodoc-imaging
RUSTDOCFLAGS="-D warnings" cargo doc --offline --locked --no-deps -p macrodoc-imaging
m-pdfa
```
