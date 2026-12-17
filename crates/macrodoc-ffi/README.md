# `macrodoc-ffi`

Two-plane mobile foreign-function boundary exposing a thin `UniFFI` (`0.33.0`) control plane, a zero-copy `extern "C"` data plane (`include/macrodoc_frame_ffi.h`), and direct Rust Android `JNI` exports.

## Workspace Tier and Safety

- **DAG tier:** Tier 3 leaf library (`staticlib`, `cdylib`, `rlib`; depends on `macrodoc-imaging`, `macrodoc-ml`, `macrodoc-vault`, and `macrodoc-engine`).
- **Unsafe policy:** Workspace `unsafe_code = "deny"`, with `// SAFETY:`-documented `unsafe` blocks strictly at C pointer, hardware-surface (`IOSurfaceRef` / `AHardwareBuffer*`), POSIX `fd`, and `JNI` boundaries.

## Module Map

| Module / Asset | Responsibility | Key Invariant |
| :--- | :--- | :--- |
| `lib` (`control_*`) | `UniFFI` wire records and `< 10 Hz`, paginated `<= 64 KiB` vault, gallery, model-pack, and outbox commands | Zero pixels, tensors, displacement grids, or PDF bytes cross `RustBuffer` |
| `frame_plane` | `extern "C"` functions for IMU ring, viewfinder HUD, still capture, thumbnail and compare maps, image ingest, FD streaming | Every exported C entry point wraps execution in `catch_unwind` (`panic = "unwind"`) |
| `android_jni` | Direct `Java_com_sealambda_macrodoc_NativeFrameBridge_*` `JNI` exports compiled into `libmacrodoc_ffi.so` | Zero C11 JNI glue layer; linked with `16 KiB` (`0x4000`) `ELF` `LOAD` alignment |
| `include/macrodoc_frame_ffi.h` | Canonical C11 / C++20 data-plane header consumed by Xcode and validated in `m-check` | Compiles cleanly under `-std=c11 -Wc++-compat -Werror` and `-std=c++20 -Werror` |
| `bin/uniffi_bindgen` | Offline Swift and Kotlin `UniFFI` binding generator (`--features bindgen-cli`) | Driven through `scripts/m-common.sh` (`macrodoc_bindgen_uniffi`) |

## Key Contracts and Non-Goals

- Keep all business orchestration in `macrodoc-engine`; `macrodoc-ffi` only marshals handles, validates null pointers/FDs, and catches panics across ABI boundaries. See [ADR-0001](../../docs/decisions/0001-native-shells-and-two-plane-rust-ffi.md).
- Keep `MacrodocShareExt` independent of `libmacrodoc_ffi.a` on iOS (it seals `MDOCHPK1` directly with `CryptoKit.HPKE`), and target `arm64-v8a` `API 37` directly through Rust `JNI` on Android. See [ADR-0011](../../docs/decisions/0011-android17-direct-rust-jni-16kb-elf-and-dual-ios-packaging.md).

## Verification

```bash
cargo nextest run --offline --locked --release -p macrodoc-ffi
RUSTDOCFLAGS="-D warnings" cargo doc --offline --locked --no-deps -p macrodoc-ffi
just bindgen-uniffi
```
