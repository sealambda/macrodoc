# `1.5×` Optical Framing, Post-`OIS` Gate, and Single-Pose `NV12` Capture

- **Status:** accepted
- **Date:** 2026-12-15
- **Scope:** `crates/macrodoc-imaging`, `crates/macrodoc-ffi`, `apps/ios`, `apps/android`
- **Amended by:** [ADR-0016](0016-flatbed-photometry-planar-geometry-and-rust-capture-contracts.md), which replaces the fixed `1.5×` framing, the post-`OIS` gate, the linear-light division, and the finger-over-ink refusal.

## Context and Problem Statement

Full-sensor `1.0×` capture forces phones close enough to cast overhead shadows and hit corner field curvature. Unregistered two-pose glare switching, uncalibrated `RAW16` bursts, margin finger fill, and unregistered receipt stitching add thousands of lines and risk displacing document ink.

## Decision Drivers

- Achieve `>= 400 DPI` across ISO A4 and US Letter without overhead phone shadows or tripod-only shutter deadlock.
- Never synthesize, fill in, or misregister document ink across frames.
- Keep capture RAM bounded (`~31 MiB` `1.5×` `NV12` ROI versus `~70 MiB` full sensor or `372 MiB` decoded `ProRAW`).

## Considered Options

- **Option 1:** Default `1.5×` center `ROI` single-pose ISP `NV12` capture gated by post-`OIS` IMU limits (`||omega_xy|| < 0.08 rad/s`, `||omega_dot_xy|| < 1.5 rad/s^2`) and linear-light photometric envelope division. Emit non-blocking HUD warnings for glare (`glare_clipped_ratio > 0.10`) and margin-only thumbs (`glare_occluded = true` -> `NEEDS_REVIEW` + `macrodoc:ocr-review-needed`). Hard-refuse capture only when a finger overlaps document ink.
- **Option 2:** Dual-mode capture adding multi-frame `RAW16` bursts, two-pose glare switching, margin finger fill, and live receipt strip stitching.
- **Option 3:** Capture Apple `ProRAW` DNG or raw `1.0×` full-frame images and crop later in software.

## Decision Outcome

Chosen option: **Option 1**. Optical `1.5×` ROI delivers `405–424 DPI` with `2.38×` deeper depth of field than `1.0×`. Single-pose ISP `NV12` eliminates unregistered multi-frame ink displacement and removes `~4,200` lines of speculative capture complexity.

### Consequences

- Good, because lighting normalization uses smooth linear-light division with zero pixel synthesis. Glare and margin thumbs stay transparent to reviewers rather than silently patched.
- Good, because `ImageReader maxImages = 2` matches `1.5×` ROI output dimensions without ISP up-scaling back to `50 MP`.
- Bad, because severe specular glare requires the user to tilt slightly and retake rather than blending two handheld exposures automatically.

### Verification Seam

- `crates/macrodoc-ffi/src/frame_plane/` unit tests enforce single-format `MDOC_PIXFMT_NV12_FULLRANGE`, `glare_occluded` flagging, and paper white-point–normalized finger-ink overlap gating.
- `m-pdfa` (`macrodoc-pipeline-bench`) verifies `C1–C8` photometric cleanup and `100.00%` digit precision.
