# Workspace and FFI Reference

`Macrodoc` separates core Rust processing, encrypted storage, orchestration, and mobile ABI marshaling across a strict 4-tier acyclic workspace enforced by `m-check` (`run_crate_dag_check`).

## 1. Six-Crate Workspace DAG

```mermaid
flowchart TD
    IMG["Tier 0: macrodoc-imaging\n(#![forbid(unsafe_code)])"]
    ML["Tier 1: macrodoc-ml\n(#![forbid(unsafe_code)])"]
    VLT["Tier 1: macrodoc-vault\n(narrow unsafe: mlock/mmap/SQLCipher)"]
    ENG["Tier 2: macrodoc-engine\n(#![forbid(unsafe_code)])"]
    FFI["Tier 3: macrodoc-ffi\n(UniFFI + C ABI + Rust JNI)"]
    TLS["Tier 3: macrodoc-tools\n(host CLI binaries only)"]

    ML --> IMG
    VLT --> IMG
    ENG --> IMG & ML & VLT
    FFI --> IMG & ML & VLT & ENG
    TLS --> IMG & ML & VLT & ENG
```

- Every crate inherits `edition = "2024"`, `license = "MPL-2.0"`, `publish = false`, and strict workspace lints (`unsafe_code = "deny"`, `unwrap_used = "deny"`, `expect_used = "deny"`, `panic = "deny"`, `broken_intra_doc_links = "deny"`).
- `[profile.release]` retains `panic = "unwind"` so every C ABI, `JNI`, `SQLCipher`, and PDF import `catch_unwind` boundary converts panics to typed errors instead of aborting the host app.
- Mobile targets (`ios` and `android`) exclude heavy `hayro` page rendering (`[target.'cfg(not(any(target_os = "ios", target_os = "android")))'.dependencies]`), saving `~39.5 MiB` of mobile static library size while keeping `hayro-syntax` structural PDF auditing enabled everywhere.

## 2. Two-Plane FFI Separation (`macrodoc-ffi`)

### Control Plane (`UniFFI 0.33.0`)

- Strictly `< 10 Hz` and `<= 64 KiB` per paginated call. It covers vault open/lock/recovery, gallery queries, document detail and curation, and batch persistence (`save_batch`). It also covers `HPKE` ingress draining, `Paperless-ngx` / `Git` target configuration, outbox scheduling, and model-pack pairing/verification (`macrodoc_control_set_models_root`, `macrodoc_control_verify_model_pack`).
- Zero pixel planes, neural tensors, displacement lattices, or PDF byte arrays ever cross `RustBuffer` or Kotlin `ByteArray`.
- Bindings regenerate offline using `macrodoc_bindgen_uniffi` (`just bindgen-uniffi`).

### Data Plane (`crates/macrodoc-ffi/include/macrodoc_frame_ffi.h`)

The C11 / C++20 header exports `extern "C"` functions compiled cleanly under `-std=c11 -Wc++-compat -Werror` and `-std=c++20 -Werror`. Every function passes opaque handles (`IOSurfaceRef` / `AHardwareBuffer*`), POSIX `int fd`, or small fixed structs and runs inside a `catch_unwind` barrier:

| Group | Exported C Functions |
| :--- | :--- |
| Lifecycle (2) | `macrodoc_engine_create`, `macrodoc_engine_destroy` |
| Viewfinder & IMU (2) | `macrodoc_frame_plane_push_imu_sample`, `macrodoc_frame_plane_analyze_viewfinder` |
| Still Capture & Batch (5) | `macrodoc_frame_plane_submit_still_capture`, `macrodoc_frame_plane_clear_batch`, `macrodoc_frame_plane_reorder_pages`, `macrodoc_frame_plane_get_page_flags`, `macrodoc_frame_plane_set_page_barcode_hint` |
| Interactive Review & Thumbnails (3) | `macrodoc_frame_plane_redewarp_page`, `macrodoc_frame_plane_map_page_thumbnail_rgba8`, `macrodoc_frame_plane_release_page_thumbnail` |
| Hold-to-Compare & Image Import (3) | `macrodoc_frame_plane_map_page_compare_rgba8`, `macrodoc_frame_plane_release_page_compare`, `macrodoc_frame_plane_ingest_imported_rgba8` |
| POSIX FD Import / Export (2) | `macrodoc_frame_plane_seal_import_fd_hpke`, `macrodoc_frame_plane_export_active_batch_pdf_to_fd` |
| Vault Viewing & Sharing (4) | `macrodoc_vault_read_pdf_bytes`, `macrodoc_vault_read_page_preview_webp`, `macrodoc_vault_stream_pdf_to_fd`, `macrodoc_vault_store_page_preview_rgba8` |
| OS Pressure (1) | `macrodoc_frame_plane_notify_system_pressure` |

### Direct Rust Android `JNI` (`crates/macrodoc-ffi/src/android_jni.rs`)

- All `Java_com_sealambda_macrodoc_NativeFrameBridge_*` symbols export directly from `libmacrodoc_ffi.so` (`aarch64-linux-android`, `API 37`, zero C11 `native-bridge` layer).
- Linked with `-Wl,-z,max-page-size=16384`, `-Wl,-z,common-page-size=16384`, `--build-id=none`, and deterministic path remapping so every `LOAD` segment aligns to `0x4000`.

### Thin iOS Share Extension (`apps/ios/MacrodocShareExt/`)

- `MacrodocShareExt.appex` links zero Rust static libraries (`libmacrodoc_ffi.a` omitted, `132.8 KiB` Mach-O binary).
- It streams incoming files through `NSItemProvider.loadFileRepresentation` and seals `MDOCHPK1` directly with Apple `CryptoKit.HPKE` using the `32 B` `X25519` public key (`staged_ingress/pk_ingress.pub`), staying far below the `<= 28 MiB` RSS budget.
