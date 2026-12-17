# Clean-Room Provenance, Licenses, and Performance Budgets

This reference documents `Macrodoc` asset provenance, neural tensor contracts, and enforced accuracy, size, latency, and memory gates.

## 1. License Allowlist and Prohibitions

- **First-party source code:** `MPL-2.0` (with per-file SPDX headers on source files) + `DCO 1.1` (`Signed-off-by:`), verified by `reuse lint` and `lefthook` `commit-msg`.
- **Dependency licenses and banned items:** [`AGENTS.md`](../../AGENTS.md) invariant 5 states the rule. [`deny.toml`](../../deny.toml) holds the enforced allow-list and ban list.
- **Assets under public-domain dedications and font/asset licenses:**
  - `CC0-1.0` (`sRGB-v4.icc`, `Poly Haven` / `ambientCG` textures and `HDRIs`, static hand meshes, generated `MacroDoc-Synth3D-CC0` renders).
  - `blessing` (`SQLite`).
  - `SIL OFL-1.1` (`Noto Sans CJK` / `Typst` fonts used during offline clean-room rendering).
  - `Apache-2.0` (`Tesseract` glyph-free `crates/macrodoc-imaging/assets/pdf.ttf`, `PP-OCRv5`, `PP-DocLayout-S`, trained `core-cv` weights).
- **Forbidden beyond the invariant 5 list (`pyproject.toml`, `m-check`, `m-android`):**
  - Non-clean-room datasets or hubs (`Doc3D`, `WarpDoc`, `DIR300`, `fh2019ustc`, `Project Gutenberg`, `MakeHuman`/`MPFB` `AGPL-3.0` scripts, `torchvision.models`, `torch.hub`, `timm`, `transformers`, `huggingface_hub`).
  - Tracked binary model or GPU compute blobs in Git (`.onnx`, `.gguf`, `.spv`, `.wasm`, `.tflite`, `.metallib`, `.apk`, `.ipa`, `.jks`, `.keystore`, `.p12`, `.mobileprovision`).

## 2. Clean-Room Asset Catalogs

- **Core clean-room render catalog (`python/src/macrodoc_dev/cleanroom/data/cc0_assets.sha256`):** `39` SHA-256-pinned `CC0-1.0` assets (`6` `Poly Haven` `HDRIs`, `10` PBR counters with `50%` white-on-white candidates, `3` static hand `.obj` meshes).
- **Expanded `2K` catalog (`cc0_assets_expanded_2k.json` / `.sha256`):** `113` SHA-256-pinned `CC0-1.0` assets (`20` `HDRIs`, `30` PBR surfaces with `14` white-on-white hard negatives, `3` static hand meshes).
- **K1 App Icon catalog (`python/src/macrodoc_dev/icon/data/icon_assets.sha256`):** `5` SHA-256-pinned `CC0-1.0` assets (`Plastic013A`, `Plastic012A`, `Rubber004`, `SurfaceImperfections002`, `studio_small_09_4k.exr`).

## 3. Neural Tensor Contracts

| Model | Input Tensor | Output Tensors | Orientation & Parity Contract |
| :--- | :--- | :--- | :--- |
| **`MobileNetV4-DocSeg-320`** | `"frame_ycrcb_hp"`, `[1, 240, 320, 4]` `uint8` `NHWC` | `160×120` `P_doc`, `D_edge`, `P_finger` | Raw landscape sensor frame; fixed-point BT.601 `(Y, Cb, Cr)` + `240p` vertical diff `\|y - yn\| * 4` (`0 LSB` SHA-256 parity across Rust and Python) |
| **`UVDoc-Crease-65x45`** | `[1, 3, 736, 512]` `float32` `NCHW` | `65×45` projective residual `delta_uv` (`G0_uv = H + delta_uv` in `[-1, 1]`), `W_3d` (meters), `C_crease` (`[0]` horizontal, `[1]` vertical) | Landscape ROI rotated `90°` CW before inference; `uvdoc_output_to_arap_mesh` inverse-maps `(u_norm, v_norm)` back to landscape sensor space preserving `det J > 0` |
| **`PP-OCRv5_mobile_det` / `rec`** | Dynamic cropped text lines | Greedy visual `CTC` `logits` (`18,385` classes, temperature-scaled `T > 1`) | Zero LM auto-correction; residual tail folding prevents `softmax` collapse; lazy two-perturbation consensus on financial/date/ID lines |
| **`PP-DocLayout-S`** | Static document proxy | Figure/layout boxes | `filter_figure_exclusions_against_ocr` prevents dropping text boxes overlapping figure regions |

- **Shipped use:** The engine does not call the `UVDoc-Crease-65x45` residual today; see [ADR-0016](../decisions/0016-flatbed-photometry-planar-geometry-and-rust-capture-contracts.md). [`AGENTS.md`](../../AGENTS.md) invariants 1 and 4 state the geometry and OCR rules.
- **Apple `CoreML` `QDQ` `INT8` Empirical Note:** `m-train parity` verified on Apple M5 Pro that `QDQ INT8` graphs fail inside `CoreMLExecutionProvider` (`error code: -1`). `Macrodoc` therefore runs `XNNPACK` / CPU execution providers and exports side-by-side `INT8` + `FP16` (`--export-precision both`) candidates for precision/latency evaluation.

## 4. Model Accuracy, Size, Latency, and Device Memory Gates

| Gate | Target Threshold | Current Observed Status |
| :--- | :--- | :--- |
| `MobileNetV4-DocSeg-320` size & M5 Pro `ORT Level3` latency | `<= 1.5 MB`, `<= 8.0 ms` | `385,034 B` (`~0.39 MB`), `2.5–3.3 ms` (PASS) |
| `MobileNetV4-DocSeg-320` 100k validation accuracy | `white_on_white_iou >= 0.985`, `P_finger >= 0.94`, `corner_error <= 2.0 px` | `0.9961`, `0.9886`, `1.186 px` (PASS) |
| `UVDoc-Crease-65x45` size & M5 Pro `ORT Level3` latency | `<= 8.0 MB` `INT8` (or `<= 15.0 MB` `FP16`), `<= 25.0 ms` | `7,362,071 B`, `8.3–10.2 ms` (PASS) |
| `UVDoc-Crease-65x45` 100k convergence (`--cloud-gates`) | `EPE <= 1.3 px` (local `<= 1.8 px`), `F1 >= 0.92`, `100%` univalent meshes ([`AGENTS.md`](../../AGENTS.md) invariant 1) | `2.332 px` EPE / `0.9200` F1 on first 100k run (**open pre-`1.0` gate**; falls back to 4-corner geometric `homography` when absent) |
| Active capture + `MRC` + `OCR` dirty RSS (`4096×5120`) | `<= 418 MiB` ([`AGENTS.md`](../../AGENTS.md) invariant 8) | `226.2 MiB` avg / `207.7 MiB` steady on iPhone 16 Pro Max (PASS) |
| `MacrodocShareExt.appex` RSS | `<= 28 MiB` ([`AGENTS.md`](../../AGENTS.md) invariant 8) | `132.8 KiB` pure-Swift `CryptoKit.HPKE` binary (PASS on build; `Macrodoc-Full` live `xctrace` requires paid ADP) |
| `AFU` background sync / `Git Packfile v2` streaming | `~52 MiB` / `128 KiB` constant RAM ([`AGENTS.md`](../../AGENTS.md) invariant 8) | Verified in Rust unit and container E2E suites |
| `PDF/A-3u` & lossless `JBIG2` `Seg 39` | [`AGENTS.md`](../../AGENTS.md) invariant 3 | `m-pdfa` passes `verapdf --flavour 3u` on every generated PDF, and `hayro-jbig2` decodes bit-exact (PASS) |
