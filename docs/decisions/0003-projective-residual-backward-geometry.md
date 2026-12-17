# Deterministic Projective+Residual Backward Geometry (`G = H + delta`)

- **Status:** accepted
- **Date:** 2026-12-15
- **Scope:** `crates/macrodoc-imaging`, `crates/macrodoc-tools`, `python/src/macrodoc_dev/cleanroom/`
- **Amended by:** [ADR-0016](0016-flatbed-photometry-planar-geometry-and-rust-capture-contracts.md), which ships planar `H` only and defers the residual `delta`.

## Context and Problem Statement

Bilinear corner interpolation introduces up to `204 px` of projective foreshortening error on tilted sheets and stretches aspect ratios. Generative `U-Net` or diffusion rectification decoders can fabricate or drop thin strokes and decimal points.

## Decision Drivers

- Guarantee every output pixel traces backward strictly to measured camera pixels with zero pixel synthesis.
- Eliminate projective foreshortening and guarantee non-folding meshes (`Meisters-Olech` bounded-domain univalence).
- Recover accurate physical page dimensions without silently distorting non-standard sheets.

## Considered Options

- **Option 1:** Exact closed-form 8-DoF projective `homography` `H` plus crease-weighted Laplacian residual `delta` (`G = H + delta`), with a planar `H` fast-path for flat sheets. Recover physical aspect ratios, snapping to ISO 216 or ANSI only within `±1.5%` when all four corners stay interior. Enforce `det J_G / det J_H >= 0.15` and simple boundary verification.
- **Option 2:** Direct bilinear grid warping without projective `H` decomposition.
- **Option 3:** Neural pixel-to-pixel restoration decoder (`U-Net`, `GAN`, or diffusion).

## Decision Outcome

Chosen option: **Option 1**. Separating exact projective perspective `H` from local crease residual `delta` removes foreshortening error analytically. Flat pages bypass residual smoothing, and the univalence check prevents mesh folding.

### Consequences

- Good, because `prop_10000_adversarial_meshes_preserve_univalence_and_det_j` and `macrodoc-validate-mesh` guarantee one-to-one mapping on every mesh before sampling and after dense grid evaluation.
- Good, because clean-room `UVDoc-Crease-65x45` predicts bounded residual `delta_uv` over `H`, matching Rust `arap_solver` to `2.88e-8` in parity checks.
- Bad, because the pipeline cannot reconstruct text that extreme self-occluded folds physically hide from the lens.

### Verification Seam

- `cargo nextest run --offline --locked --release -p macrodoc-imaging` (`arap_solver`, `grid_raster`, 10,000-mesh property test).
- `m-train parity --count 32` (`macrodoc-validate-mesh` + Python `arap_solver` parity).
