# `macrodoc-tools`

Internal host-only Rust CLI binaries for end-to-end synthetic pipeline verification, clean-room mesh validation, neutral competitor scoring, and signed model-pack authoring.

## Workspace Tier and Safety

- **DAG tier:** Tier 3 leaf binaries (depends on `macrodoc-imaging`, `macrodoc-ml`, `macrodoc-vault`, and `macrodoc-engine`; never linked into iOS or Android apps).
- **Unsafe policy:** `#![forbid(unsafe_code)]` on every binary target.

## Binary Map

| Binary | Entrypoint | Responsibility |
| :--- | :--- | :--- |
| `macrodoc-pipeline-bench` | `src/bin/macrodoc_pipeline_bench.rs` | Runs the shipped `page_pipeline` across synthetic `C1–C8` pages (`400 DPI`), reporting `JBIG2` XOR parity, barcode hits, digit precision, and peak RSS |
| `macrodoc-validate-mesh` | `src/bin/macrodoc_validate_mesh.rs` | Evaluates exported `UVDoc-Crease-65x45` `65×45` meshes against Rust `arap_solver` univalence (`det J_G / det J_H >= 0.15`) and simple boundaries |
| `macrodoc-bench-eval` | `src/bin/macrodoc_bench_eval/main.rs` | Scores any competitor or `Macrodoc` PDF at `300 DPI` using identical `rxing`, `PP-OCRv5`, and `GroundedExtraction` evaluators |
| `macrodoc-pack-tool` | `src/bin/macrodoc_pack_tool.rs` | Generates deterministic `tar.zst` model packs, `minisign` (`Ed25519`) signatures, and signed LAN mirror catalogs |

## Key Contracts and Non-Goals

- Compiled host binaries live here only when they exercise Rust imaging, `ort`, `arap_solver`, or `ed25519` code directly; Python orchestration and Blender/training CLIs live in `python/src/macrodoc_dev/`. See [ADR-0012](../../docs/decisions/0012-hermetic-nix-direnv-isolation-and-unified-python-tooling.md).
- Every binary runs 100% offline against local fixtures or `.direnv/` caches.

## Verification

```bash
cargo nextest run --offline --locked --release -p macrodoc-tools
RUSTDOCFLAGS="-D warnings" cargo doc --offline --locked --no-deps -p macrodoc-tools
m-pdfa
```
