# `macrodoc-engine`

Core application orchestration: the single shipped page pipeline, OS-pressure memory governor, signed model-pack installer, and `AFU` outbox. Also includes hardened `rustls` transport, sandboxed PDF import auditing, vault workflows, and `Paperless-ngx` / `Git Smart HTTP + LFS` sync clients.

## Workspace Tier and Safety

- **DAG tier:** Tier 2 (depends on `macrodoc-imaging`, `macrodoc-ml`, and `macrodoc-vault`).
- **Unsafe policy:** `#![forbid(unsafe_code)]`.

## Module Map

| Module | Responsibility | Key Invariant |
| :--- | :--- | :--- |
| `page_pipeline` | Single shipped capture-to-`PDF/A-3u` band-streaming pipeline shared by C ABI and benchmarks | Direct resident `NV12` sampling into reusable band buffers; zero full-frame `RGBA` buffers |
| `document_record` | `macrodoc.record.v1` JSON payload, embedded in each scan as `macrodoc.json` | Holds only verified values; a field that needs review appears without its value |
| `memory_governor` | OS memory and thermal backpressure state machine | Driven by real `task_vm_info` / `VmRSS` signals and `notifySystemPressure` |
| `model_packs` | `Ed25519`/`minisign` verification, LAN `macrodoc-packs://` catalog fetch, atomic `tar.zst` install | Leaves zero partial files or staging directories on any failure |
| `outbox` | Persistent 10-state `AFU` `outbox.sqlite` queue (`<= 5 MiB` cellular, `> 5 MiB` `unmetered` Wi-Fi) | Forward-secure payload shredding on remote ACK while `K_vault` stays zeroed |
| `transport_tls` | In-process `reqwest` + `rustls` (`aws-lc-rs`) builder with custom CA/SPKI pin and DNS SSRF filter | HTTPS-only outbound checks, redirect rejection, same-origin pagination guards |
| `pdf_import` | Sandboxed `hayro-syntax` structural audit (`64 MiB`, `100:1` ratio, `500` pages, action stripping) | Rejects malformed `xref` tables and active scripts without panicking |
| `vault_ops` | High-level `save_batch`, `HPKE` ingress draining, `sweep_orphans`, and recovery flows | `batch_uuid`-idempotent persistence with off-UI orphan cleanup |
| `sync_paperless` | `Paperless-ngx` API v10/v9 upload, taxonomy mirror, and two-stage `upload_uncertain` reconciler | Blocks unapproved tag creation except `macrodoc:ocr-review-needed` and `macrodoc:ocr-pending` |
| `sync_git` | Stateless `Git Smart HTTP(S)` + `Packfile v2` (`128 KiB` RAM) + fail-closed `Git LFS` Batch v1 | Zero `libgit2` or `SSH`; `16 MiB` unexpected-pack circuit breaker |

## Key Contracts and Non-Goals

- Route every exported C ABI PDF, benchmark runner, and end-to-end test through `page_pipeline` so `m-check` and `m-pdfa` verify that the shipped pipeline matches test results. See [ADR-0009](../../docs/decisions/0009-direct-band-streaming-and-os-pressure-governor.md).
- Perform all sync I/O in-process over `rustls` (`aws-lc-rs`) with zero OS background transfer daemons or `SSH` transport. See [ADR-0010](../../docs/decisions/0010-in-process-transport-paperless-and-stateless-git-http.md).
- Keep C ABI pointers, `UniFFI` wire types, and Android `JNI` bindings isolated in `macrodoc-ffi`.

## Verification

```bash
cargo nextest run --offline --locked --release -p macrodoc-engine
RUSTDOCFLAGS="-D warnings" cargo doc --offline --locked --no-deps -p macrodoc-engine
m-services e2e
```
