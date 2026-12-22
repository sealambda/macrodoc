# `macrodoc-imaging`

Pure-Rust domain types, deterministic backward projective+residual geometry, CPU tile processing, lossless `JBIG2` `Segment Type 39` encoding, and streaming `PDF/A-3u` (`ISO 19005-3`) `MRC` output.

## Workspace Tier and Safety

- **DAG tier:** Tier 0 (zero workspace crate dependencies).
- **Unsafe policy:** `#![forbid(unsafe_code)]`.

## Module Map

| Module | Responsibility | Key Invariant |
| :--- | :--- | :--- |
| `types` | Shared IDs (`DocUlid`), capture/archive profiles, and normalized Git path helpers | NFC-normalized relative POSIX paths with zero traversal segments |
| `arap_solver` | Closed-form 8-DoF `homography` `H`, crease-weighted Laplacian smoothing, aspect recovery | Bounded-domain univalence (`det J_G / det J_H >= 0.15`, simple boundary) |
| `grid_raster` | Bicubic/bilinear `rasterization` of `65×45` displacement lattices into dense UV grids | Post-raster Jacobian clamp preserving local non-folding |
| `tile_pipeline` | `NV12` window extraction, `Lanczos-3` `resampling`, linear-light envelope, 3-layer `MRC` | Deterministic IEEE-754 CPU kernel; punctuation and thin-stroke rescue |
| `tile_pool` | Bounded reusable tile working-buffer scheduler (`TILE_POOL_BYTES`) | Constant working RAM without full-frame `48–50 MP` `RGBA` allocations |
| `jbig2_seg39` | `ITU-T T.88` Clause 7.3 `Immediate Lossless Generic Region` encoder and stream auditor | `Type 48`/`39`/`49` framing only; zero symbol dictionaries or lossy modes |
| `mrc_writer` | Streaming `PDF/A-3u` builder (`sRGB-v4.icc`, glyph-free `pdf.ttf`, `3 Tr` text) | Lossless 1-bit `/FlateDecode` fallback; `100/150 DPI` masked down-sampling |

## Key Contracts and Non-Goals

- Compute every rectified pixel strictly by backward sampling camera measurements over `G = H + delta`; never add pixel-synthesizing restoration models. See [ADR-0003](../../docs/decisions/0003-projective-residual-backward-geometry.md).
- Encode foreground 1-bit masks only with lossless `Segment Type 39` (`JBIG2`) or lossless 1-bit `/FlateDecode` (`/Decode [1.0 0.0]`), verified against `hayro-jbig2`, `veraPDF`, and `pdftoppm`. See [ADR-0004](../../docs/decisions/0004-lossless-jbig2-seg39-and-pdfa2b-mrc.md).
- Execute all document tiles through the single deterministic CPU kernel; GPU `shader` backends stay out of this crate. See [ADR-0005](../../docs/decisions/0005-single-cpu-tile-kernel-and-deferred-gpu.md).
- Keep OCR, `ONNX Runtime`, encrypted storage, networking, and FFI boundaries in sibling crates.

## Verification

```bash
cargo nextest run --offline --locked --release -p macrodoc-imaging
RUSTDOCFLAGS="-D warnings" cargo doc --offline --locked --no-deps -p macrodoc-imaging
m-pdfa
```
