# Flatbed Photometry, Planar-Only Shipped Geometry, and Rust-Owned Capture Contracts

- **Status:** accepted
- **Date:** 2026-12-17
- **Scope:** `crates/macrodoc-imaging`, `crates/macrodoc-engine`, `crates/macrodoc-ffi`, `apps/ios`, `apps/android`
- **Amends:** [ADR-0002](0002-optical-framing-ois-gate-and-single-pose-nv12.md), [ADR-0003](0003-projective-residual-backward-geometry.md), [ADR-0009](0009-direct-band-streaming-and-os-pressure-governor.md)

## Context and Problem Statement

Real-device capture exposed four defects in the decisions that ADR-0002, ADR-0003, and ADR-0009 record. Receipt scans came out washed-out, and the finger-over-ink gate refused captures that had no finger in them. Swift and Kotlin each kept their own dwell timer and an unfiltered two-sample gyroscope derivative. Orientation and auto-shutter behavior therefore drifted between the platforms. The shipped `UVDoc-Crease-65x45` checkpoint has not converged: `live_models_e2e.rs` accepts a non-injective `g0_uv` grid until `validation_report.json` reports `accuracy_ok`.

## Decision Drivers

- Produce flatbed-quality `Profile A` output from a single handheld `NV12` capture, with zero pixel synthesis.
- Keep one implementation of orientation, field of view, and auto-shutter gating for both shells.
- Ship only geometry that a converged model or the user's four corners can justify.
- Never refuse a manual capture because of a heuristic.

## Considered Options

- **Option 1:** Change four parts of the capture path together.
  - **Photometry:** normalize illumination with a two-stage, chroma-aware, paper-masked normalized convolution that excludes desk margins. Apply one monotone tone curve (`PROFILE_A_FLATBED_SRGB_LUT`) to Compare, thumbnails, and the exported PDF. Run perceptual `Sauvola` with `radius = clamp(dpi / 20, 12, 32)`.
  - **Geometry:** rectify every shipped page through the exact 8-DoF planar `homography` `H`. Solve `H` from the detected quad or, on iOS, from four corners that the user drags in Batch Review. Defer the non-planar residual `delta` until a model passes real-photo gates.
  - **Capture contracts:** keep orientation transforms, the sensor-aware field of view, and the auto-shutter state machine in `macrodoc-engine::capture_contracts`. The shells pass sensor orientation, calibrated field of view, focus state, and quad coordinates, and they consume the Rust decision.
  - **Finger handling:** remove the hard refusal on finger-over-ink. Keep the non-blocking glare warning and the `glare_occluded` tag.
- **Option 2:** Keep the decisions of ADR-0002 and ADR-0003. Those decisions are percentile-based shading, the per-shell shutter gate, the finger-over-ink refusal, and the optional residual path (`solve_mesh_with_optional_uvdoc`).

## Decision Outcome

Chosen option: **Option 1**. Option 2 keeps the four defects that the context lists.

- **Auto-shutter gate:** `AutoShutterMachine` fires after a `350 ms` dwell in which every condition holds. The quad must be valid and cover at least `8%` of the frame. The lens focus must have settled, and `glare_clipped_ratio` must stay at or under `0.10`. The corners must move at most `0.015` between frames, and the RMS `omega_xy` over a `120 ms` window must stay at or under `0.12 rad/s`. The machine treats IMU data older than `500 ms` as stale and holds. The machine fires only when the shell reports that a capture can start. It disarms when it emits the trigger, so a shell cannot fire twice, and it arms again after the camera or the page moves. This gate replaces the post-`OIS` limits of ADR-0002 (`||omega_xy|| < 0.08 rad/s`, `||omega_dot_xy|| < 1.5 rad/s^2`).
- **Field of view:** `recommended_roi_scale` returns `1.5` when the short edge of the largest still is at least `4000 px`, and `1.0` otherwise. A `12 MP` sensor therefore captures the full frame. Rust owns this rule and resolves the center ROI from the full-sensor `NV12` surface. This rule replaces the fixed `1.5×` framing of ADR-0002 and the shell-side ROI crop of ADR-0009.
- **Android still reader:** `ImageReader` uses `maxImages = 1`, down from `2`, and the largest size of the default sensor pixel mode.
- **Quad source:** iOS detects the quad with `VNDetectDocumentSegmentationRequest` and tracks orientation with `AVCaptureDevice.RotationCoordinator`. The `MobileNetV4-DocSeg-320` fallback runs on the other platforms only. A quad lists its corners as top-left, top-right, bottom-left, and bottom-right, as seen in its own image.
- **Residual model:** `UVDoc-Crease-65x45`, `arap_solver`, and `macrodoc-validate-mesh` stay in the repository. The engine no longer calls the residual path.

### Consequences

- Good, because both shells show the same guidance and fire at the same moment for the same input.
- Good, because a manual capture always succeeds, and an iOS user corrects a wrong outline with the four-corner editor.
- Good, because a `12 MP` sensor keeps its full resolution.
- Bad, because a curled or creased page keeps its curvature in the output until the residual returns.
- Bad, because Android has no corner editor yet, and its shell infers the rotation from the buffer shape.
- Bad, because a finger over ink no longer stops a capture. The reviewer sees the finger in the scan.
- Bad, because the titles of ADR-0002 and ADR-0003 now describe more than the shipped behavior.

### Verification Seam

- `macrodoc-engine` `capture_contracts` unit tests: `auto_shutter_survives_hand_tremor_and_single_frame_blip_and_disarms_at_emit`, `auto_shutter_rejects_empty_and_stale_imu`, `auto_shutter_gates_autofocus_and_glare`, and the ROI scale assertions for `8064×6048` and `4032×3024` sensors.
- `macrodoc-imaging` `flatbed_photometry_removes_cast_shadow_and_keeps_solid_logo_in_jbig2_mask`.
- `macrodoc-ffi` `glare_override_tags_needs_review_and_profile_toggle_preserves_geometry` and `frame_format_hint_is_validated_and_auto_shutter_latches_after_capture`.
- `m-pdfa` (`macrodoc-pipeline-bench`) for the `C1–C8` photometric checks.
