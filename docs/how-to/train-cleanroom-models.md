# How to Train Clean-Room Models

`Macrodoc` trains `MobileNetV4-DocSeg-320` and `UVDoc-Crease-65x45` from random initialization exclusively on clean-room `MacroDoc-Synth3D-CC0` scenes (`Typst` `Apache-2.0` documents + `SIL OFL-1.1` fonts + `CC0-1.0` `Poly Haven` `HDRIs`, PBR textures, and static hand meshes). The policy forbids external document datasets and pre-trained hub weights.

## 1. Set Up the Isolated Local ML Environment

`m-train setup` installs a SHA-256-pinned macOS `arm64` `Blender 4.5.17 LTS` (`Cycles Metal`) under `.direnv/tools/blender/` and syncs the `[ml]` optional dependencies from `pyproject.toml` / `uv.lock` into `.direnv/ml-venv/` (`UV_PROJECT_ENVIRONMENT`). Host Blender paths and `$HOME` remain untouched.

```bash
m-train setup
```

To skip that download, point `MACRODOC_BLENDER_BIN` at a `Blender` that you already have. Keep it exported, because later `m-train` commands read it too. Renders from a version other than the pinned one can differ:

```bash
export MACRODOC_BLENDER_BIN=/Applications/Blender.app/Contents/MacOS/Blender
m-train setup
```

Verify or fetch the SHA-256-pinned `CC0-1.0` lighting, counter, and hand assets (`core` `1k` or `--res 2k --sync-catalog` `113`-asset expanded catalog):

```bash
m-train assets --check-only
```

## 2. Run the Pre-Render Sensor/Tensor Parity Gate

Always run the 32-scene offline parity gate on Apple Silicon before launching large cloud compute runs:

```bash
m-train parity --count 32
```

This parity gate verifies:

- Compiled Rust 0-LSB `YCbCr + LocalHighPass` (`307,200 B` SHA-256) parity between `macrodoc-ml`, `macrodoc-ffi`, and Python.
- `90°` CW landscape-to-portrait `UVDoc` rotation parity and Rust `macrodoc-validate-mesh` (`det J_G / det J_H >= 0.15`, simple boundary).
- `CJK` ink coverage, `>= 38%` white-on-white hard negatives, disjoint `90/10` train/validation splits (`(((idx % 8) * 3 + (idx // 8)) % 10) == 9`), and `distill + QAT` static `QDQ INT8` + `FP16` export latency (`DocSeg <= 8.0 ms`, `UVDoc <= 25.0 ms`).

## 3. Run Local Sub-Stages

```bash
m-train corpus --count 32                                # Generate Typst PNG corpus
m-train render --validate-geometry                       # Verify 65x45 lattice geometry
m-train docseg --smoke --distill-teacher --qat           # Local MPS smoke train
m-train uvdoc --smoke --distill-teacher --qat            # Local MPS smoke train
m-train verify --smoke                                   # Verify ONNX + Rust ARAP + ORT latency
```

To recompute deterministic `(w_3d, g0_uv, c_crease, det_j_min, quad_corners_320)` labels on an existing rendered dataset without re-running Blender Cycles:

```bash
python3 -m macrodoc_dev cleanroom patch-labels --help
```

## 4. Run Isolated Cloud GPU Training (`m-train cloud`)

The cloud launcher (`scripts/train/run_colab_train.sh`, `scripts/train/colab_sync.sh`, `scripts/train/colab_gpu_pool.sh`, and `macrodoc_dev.colab_host.colab_supervisor`) keeps `google-colab-cli`, OAuth2 tokens, and session state isolated under `.direnv/tools/uv-tools` and `.direnv/cache/colab-*`, packages strictly the closed `macrodoc_dev.cleanroom` bundle (`test_bundle_closed.py`), and enforces an `EXIT`/`INT`/`TERM` stop trap.

```bash
m-train cloud-auth --dry-run
m-train cloud --dry-run
```

Authenticate once (`m-train cloud-auth`), then launch a full `100,000`-scene `Blender 5.2.5` (`OPTIX`/`CUDA`) render + `BF16` training run (multi-round high-tier GPU probing `G4/H100/A100` with `--high-mem` before optional `L4` fallback):

```bash
m-train cloud --docs 25000 --scenes 100000 --distill-teacher --qat --cloud-gates
```

To harvest lightweight checkpoints, holdout shards, and `.onnx` outputs from an active session without tearing it down:

```bash
bash scripts/train/run_colab_train.sh --harvest-session "<session-name>"
```

After cloud download completes, `m-train verify --cloud-gates` runs locally against compiled Rust `macrodoc-validate-mesh` and `ORT Level3`.
