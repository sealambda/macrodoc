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
| **`1.5×` Center ROI (`36 mm`)** | **`5376×4032` / `5440×4096`** | **`34.0 / 35.1 cm`** | **`405–424`** | **Default:** clears overhead shadow cones, discards outer `55.6%` aberration zone, delivers `2.38×` deeper DoF than `1.0×` |
| `2.0×` Center Crop (`48 mm`) | `4032×3024` / `4080×3072` | `45.4 / 46.8 cm` | `303–318` | Secondary ID/A5 and anti-shadow standoff (`450–1,020+ DPI` on ID-1 cards) |

`1.5×` ROI keeps raw capture buffers compact (`~31 MiB` `NV12` versus `~70 MiB` full sensor and `372 MiB` decoded `ProRAW`) while delivering true `> 400 DPI` resolution across A4 and US Letter.

## 2. Post-`OIS` Handheld Shutter Gating and Sensor Limits

Normal human handheld tremor spans `0.02–0.07 rad/s` (`2–12 Hz`). Modeling the camera as rigidly attached to the chassis would deadlock handheld capture (`< 0.0078 rad/s`). Because 3D sensor-shift and voice-coil `OIS` attenuate `2–12 Hz` tremor by roughly `8×–11×` (`G_OIS ≈ 0.095`), post-`OIS` focal-plane blur stays below `0.35 px` under the gate enforced on both `CMMotionManager` and `TYPE_GYROSCOPE_UNCALIBRATED`:

```text
||omega_xy(t)|| < 0.08 rad/s    AND    ||omega_dot_xy(t)|| < 1.5 rad/s^2
```

The gate averages `omega_dot` over `100 ms`, about one tremor cycle, so ordinary tremor does not hold the gate shut.

`Macrodoc` explicitly rejects two common sensor myths:

- **Mobile `dToF` `LiDAR` cannot resolve paper creases:** iPhone `LiDAR` projects `576` discrete infrared points (`~14.6 mm` spacing at `35 cm`, `±3–5 mm` Z-noise) and Pixel lacks `LiDAR` entirely. Resolving a `0.3–1.0 mm` tri-fold crease requires `<= 0.25 mm` sampling (`58×` denser linearly). `Macrodoc` uses `LiDAR` / `LDAF` strictly for working-distance calibration (`D` in millimeters) and auto-focus assist, never as a `dewarp` mesh input.
- **Double-integrating IMU acceleration drifts quadratically:** A `0.3°` gravity-tilt error drifts `16.4 mm` (`265 px` at `410 DPI`) over `0.8 s`. `Macrodoc` uses the 6-axis IMU strictly for shutter gating, gravity orientation, and `16.67 ms` pure-rotation viewfinder wireframe propagation (`H_gyro = K R(omega * dt) K^-1`).

## 3. Single-Pose `NV12` Cleanup and Backward `G = H + delta` Geometry

The pipeline computes every rectified output pixel solely by backward `Lanczos-3` sampling over measured sensor data (`G = H + delta`):

1. **Exact projective decomposition:** `macrodoc-imaging::arap_solver` solves an exact closed-form 8-DoF `homography` `H` (fast-pathing flat pages directly through planar `H`) plus crease-weighted Laplacian smoothing for `65×45` residual `delta`. Physical aspect snaps to ISO 216 or ANSI only within `±1.5%` when all four corners stay interior.
2. **Bounded-domain `Meisters-Olech` univalence:** Every mesh must preserve `det J_G / det J_H >= 0.15`, consistent orientation, and a simple boundary both before and after sampling so grids never fold inside-out.
3. **Smooth linear-light envelope division:** Lighting normalizes through smooth linear-light photometric envelope division over a single ISP `NV12` capture (never `GAN`, diffusion, or pixel-synthesizing `U-Net` decoders). Glare (`glare_clipped_ratio > 0.10`) and margin-only thumbs emit non-blocking HUD warnings with `glare_occluded = true` (`NEEDS_REVIEW` + `macrodoc:ocr-review-needed`). The camera refuses capture only when a finger overlaps document ink, and the pipeline never paints in occluded regions.

## 4. Lossless `Segment Type 39` `JBIG2` and `PDF/A-2b` `MRC`

Lossy `JBIG2` symbol dictionaries (`Segment Type 0`) caused the infamous Xerox digit-substitution bug (`6 <-> 8`). `Macrodoc` compiles **only** `ITU-T T.88` Clause 7.3 `Segment Type 39` (`Immediate Lossless Generic Region`, 3-row rolling shift register) in pure-Rust `jbig2_seg39`, framed with `ISO 32000-1 §7.4.7` `Type 48`/`49` and lossless 1-bit `/FlateDecode` (`/Decode [1.0 0.0]`) fallback:

- `m-check` and `m-pdfa` verify bit-exact `decoded ^ input == 0` parity against an independent decoder (`hayro-jbig2`), strict `verapdf --flavour 2b`, `Poppler` `pdftoppm`, and iOS `PDFKit` (`sRGB-v4.icc`, zero `ColorSync` warnings).
- The punctuation and thin-stroke rescue pass protects decimal points, commas, and accents from dropping out of the 1-bit foreground mask.
- Layer 2/3 planes scale down by masked box averaging to `100/150 DPI` before harmonic fill, keeping colored Layer 3 text at `150 DPI 4:4:4`. Layer 2 short-circuits only when connected background residual stays `<= 0.04` (`area >= 24 px`).

## 5. LM-Free Calibrated `CTC` `OCR` and Deterministic Witnesses

Language-model spell-correction (`usesLanguageCorrection = true`) or auto-regressive `SLMs` silently replace rare names, invoice numbers, and totals with plausible guesses. `Macrodoc` runs `PP-OCRv5_mobile_rec` visual `CTC` decoding with temperature scaling (`T > 1`) and zero LM auto-correction:

- Candidate digit, currency, or identifier lines trigger lazy two-perturbation consensus with normalized token boundary alignment.
- `macrodoc-ml::grounded_validators` emits `VERIFIED` only when calibrated visual confidence passes **and** a deterministic witness confirms the value. Accepted witnesses include whole-batch arithmetic (`sum(lines) == total`, `base + VAT == total`, `total == payment`, `tendered - change == total`), check digits (`ISO 13616` IBAN, `Luhn`, `GS1`, `ICAO 9303`), strict dates, or `rxing` barcode consensus (`>= 3` agreeing scan lines on checksum-free 1D formats).
- Unwitnessed keyword-anchored matches emit `CANDIDATE_PREFILL`; ambiguous or glare-occluded tokens emit `null` / `NEEDS_REVIEW`, always storing exact `[token_start, token_end]` OCR pointers.
