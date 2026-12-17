# Zero-Hallucination Capture and Digitization Pipeline

`Macrodoc` treats document digitization as a measurement problem, not an image-synthesis problem. Every stage (lens selection, shutter timing, geometric rectification, `MRC` compression, and `OCR` field extraction) prevents silent character, decimal-point, or barcode mutation.

## 1. Why `1.5×` Center ROI Optics Beat `0.5×` and `1.0×`

Flagship `4:3` quad-Bayer main sensors (`8064×6048` on iPhone Pro, `8160×6144` on Pixel Pro, `24 mm`-equivalent lens) target an `88%` linear fill factor (`12%` margin for tremor and curl). That fill target fixes working distance `D`:

```text
W_scene(D) = D * (34.61 mm / f_eq),    H_scene(D) = D * (25.96 mm / f_eq)
```

| Camera Mode | `f_eq` & ROI Grid | Working Dist. `D` (Letter / A4) | Effective DPI (Letter / A4) | Optical Trade-Off |
| :--- | :--- | :---: | :---: | :--- |
| `0.5×` Ultra-Wide (`13 mm`) | `8064×6048` | `12.3 / 12.7 cm` | `< 290` corners | Severe overhead phone shadow and `> 2.1×` corner keystone stretch |
| `1.0×` Full Main (`24 mm`) | `8064×6048` / `8160×6144` | `22.7 / 23.4 cm` | `610–636` | Near `~20 cm` minimum focus distance; cast shadows and corner field curvature |
| **`1.5×` Center ROI (`36 mm`)** | **`5376×4032` / `5440×4096`** | **`34.0 / 35.1 cm`** | **`405–424`** | **Default on high-resolution sensors:** clears overhead shadow cones, discards outer `55.6%` aberration zone, delivers `2.38×` deeper DoF than `1.0×` |
| `2.0×` Center Crop (`48 mm`) | `4032×3024` / `4080×3072` | `45.4 / 46.8 cm` | `303–318` | Secondary ID/A5 and anti-shadow standoff (`450–1,020+ DPI` on ID-1 cards) |

`1.5×` ROI keeps raw capture buffers compact (`~31 MiB` `NV12` versus `~70 MiB` full sensor and `372 MiB` decoded `ProRAW`) while delivering true `> 400 DPI` resolution across A4 and US Letter.

The `1.5×` ROI is not a fixed rule. Rust selects the ROI scale from the sensor size, and a `12 MP` sensor captures the full frame. [`AGENTS.md`](../../AGENTS.md) invariant 8 states the rule, and [ADR-0016](../decisions/0016-flatbed-photometry-planar-geometry-and-rust-capture-contracts.md) records the decision.

## 2. Rust-Owned Auto-Shutter Gating and Sensor Limits

Swift and Kotlin once kept separate dwell timers and an unfiltered gyroscope derivative. The two shells therefore fired at different moments for the same input. `macrodoc-engine::capture_contracts` now owns one auto-shutter state machine for both shells:

- The machine fires only after a dwell in which the quad is stable, the lens focus has settled, and windowed RMS rotation stays low.
- The machine holds on stale IMU data and disarms when it emits the trigger, so a shell cannot fire twice.
- A manual capture always succeeds, because no heuristic can refuse it.

[`AGENTS.md`](../../AGENTS.md) invariant 10 states the thresholds, and [ADR-0016](../decisions/0016-flatbed-photometry-planar-geometry-and-rust-capture-contracts.md) records why this gate replaced the post-`OIS` limits.

`Macrodoc` explicitly rejects two common sensor myths:

- **Mobile `dToF` `LiDAR` cannot resolve paper creases:** iPhone `LiDAR` samples depth far more sparsely than a paper crease requires, and Pixel lacks `LiDAR` entirely. `Macrodoc` never uses `LiDAR` depth as a `dewarp` mesh input.
- **Double-integrating IMU acceleration drifts quadratically:** A small gravity-tilt error grows into a large position error within one second. `Macrodoc` uses the gyroscope for shutter gating and never tracks position from the IMU.

## 3. Single-Pose `NV12` Cleanup and Backward Planar `H` Geometry

The pipeline computes every rectified output pixel solely by backward `Lanczos-3` sampling over measured sensor data:

1. **Exact planar `homography`:** Every shipped page rectifies through an exact 8-DoF `homography` `H`. The engine solves `H` from the detected quad or from four corners that the user drags. The non-planar residual `delta` stays deferred until a model passes real-photo gates, so a creased page keeps its curvature.
2. **Bounded-domain `Meisters-Olech` univalence:** Every backward map must keep a bounded Jacobian ratio, consistent orientation, and a simple boundary, so a grid never folds inside-out.
3. **Flatbed photometry:** A paper-masked normalized convolution over a single ISP `NV12` capture normalizes lighting, and one shared tone curve feeds Compare, thumbnails, and export. The pipeline never uses `GAN`, diffusion, or pixel-synthesizing `U-Net` decoders. Glare emits a non-blocking HUD warning and tags the page for review. The camera never refuses a capture on a finger heuristic, and the pipeline never paints in occluded regions.

[`AGENTS.md`](../../AGENTS.md) invariants 1 and 2 state the thresholds for the aspect snap, the univalence bound, and the glare warning. [ADR-0016](../decisions/0016-flatbed-photometry-planar-geometry-and-rust-capture-contracts.md) records the move to planar-only geometry.

## 4. Lossless `Segment Type 39` `JBIG2` and `PDF/A-3u` `MRC`

Lossy `JBIG2` symbol dictionaries (`Segment Type 0`) caused the infamous Xerox digit-substitution bug (`6 <-> 8`). `Macrodoc` compiles **only** the lossless generic region (`Segment Type 39`) in pure-Rust `jbig2_seg39`, with a lossless 1-bit `/FlateDecode` fallback:

- `m-check` and `m-pdfa` verify bit-exact `decoded ^ input == 0` parity against an independent decoder (`hayro-jbig2`), strict `verapdf --flavour 3u`, `Poppler` `pdftoppm`, and iOS `PDFKit`.
- The punctuation and thin-stroke rescue pass protects decimal points, commas, and accents from dropping out of the 1-bit foreground mask.
- The background and colored-text layers scale down by masked box averaging before harmonic fill, so mask pixels never bleed into them.

[`AGENTS.md`](../../AGENTS.md) invariant 3 states the stream framing, the layer resolutions, and the short-circuit thresholds. [ADR-0004](../decisions/0004-lossless-jbig2-seg39-and-pdfa2b-mrc.md) and [ADR-0013](../decisions/0013-pdfa3u-and-canonical-document-metadata.md) record the decisions.

## 5. LM-Free Calibrated `CTC` `OCR` and Deterministic Witnesses

Language-model spell-correction (`usesLanguageCorrection = true`) or auto-regressive `SLMs` silently replace rare names, invoice numbers, and totals with plausible guesses. `Macrodoc` runs `PP-OCRv5_mobile_rec` visual `CTC` decoding with temperature scaling and zero LM auto-correction:

- Candidate digit, currency, or identifier lines trigger lazy two-perturbation consensus with normalized token boundary alignment.
- `macrodoc-ml::grounded_validators` emits `VERIFIED` only when calibrated visual confidence passes **and** a deterministic witness confirms the value. A witness is whole-batch arithmetic, a check digit, a strict date, or barcode consensus.
- Unwitnessed keyword-anchored matches emit `CANDIDATE_PREFILL`; ambiguous or glare-occluded tokens emit a value-free `NEEDS_REVIEW`, always storing exact `[token_start, token_end]` OCR pointers.

[`AGENTS.md`](../../AGENTS.md) invariant 4 lists the accepted witnesses and their thresholds.
