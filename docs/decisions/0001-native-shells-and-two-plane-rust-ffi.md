# Native `iOS 27+` / `Android 17+` Shells and Two-Plane Rust FFI

- **Status:** accepted
- **Date:** 2026-12-15
- **Amended by:** [ADR-0014](0014-local-first-vault-viewing-and-clean-share.md) (`<= 64 KiB` control plane)
- **Scope:** `crates/macrodoc-ffi`, `crates/macrodoc-engine`, `apps/ios`, `apps/android`

## Context and Problem Statement

`Macrodoc` must share deterministic imaging, cryptography, `SQLCipher` storage, OCR, and sync logic across iOS and Android. The architecture must avoid cross-platform UI runtime memory penalties and `48–50 MP` frame copies across serialization boundaries.

## Decision Drivers

- Keep peak dirty RSS `<= 418 MiB` during `4096×5120` capture and `<= 28 MiB` inside `MacrodocShareExt.appex`.
- Access zero-copy `IOSurfaceRef`/`CVPixelBufferRef` and `AHardwareBuffer*` camera handles directly alongside OS `CoreMotion`, `CryptoKit.HPKE`, `VNDetectBarcodesRequest`, `PDFKit`/`PdfRenderer`, and `BiometricPrompt`.
- Prevent any Rust panic from aborting mobile host processes across C ABI or `JNI` boundaries.

## Considered Options

- **Option 1:** Native `SwiftUI` (`iOS 27.0+`) and `Jetpack Compose` (`Android 17 / API 37`) shells calling shared Rust through a two-plane FFI (`UniFFI` `< 4 KiB` control plane plus 15-function `extern "C"` / direct Rust `JNI` data plane). `MacrodocShareExt` uses pure-Swift `CryptoKit.HPKE`.
- **Option 2:** Cross-platform UI framework (`Flutter` or `React Native`) calling Rust over platform channels.
- **Option 3:** Passing pixels, tensors, and PDF bytes directly through `UniFFI` (`RustBuffer`) or `Kotlin ByteArray`.

## Decision Outcome

Chosen option: **Option 1**. Native shells avoid secondary runtime memory overhead and legacy OS shims. The two-plane FFI keeps `UniFFI` ergonomic for small metadata calls while passing bulk frames and PDFs strictly by zero-copy hardware handle or POSIX `int fd`.

### Consequences

- Good, because `MacrodocShareExt.appex` drops `libmacrodoc_ffi.a` completely (`132.8 KiB` Mach-O binary, `-95.6%` versus `2.93 MiB`), staying far below the `28 MiB` Jetsam ceiling.
- Good, because business logic lives once in `macrodoc-engine`, while `macrodoc-ffi` stays a thin ABI boundary with `panic = "unwind"` and mandatory `catch_unwind` wrappers.
- Bad, because contributors author UI screens separately in `SwiftUI` and `Jetpack Compose`. The project does not support older OS releases (`< iOS 27`, `< API 37`).

### Verification Seam

- `m-check` compiles `crates/macrodoc-ffi/include/macrodoc_frame_ffi.h` under `-std=c11 -Wc++-compat -Werror` and `-std=c++20 -Werror`, runs `ast-grep` (`rust-ffi-must-catch-unwind`), and enforces `.swiftlint.yml` (`share_ext_no_rust_ffi`).
- `m-ios` verifies `MacrodocShareExt` binary hygiene and zero `Assets.car` bloat; `m-android` verifies direct Rust `JNI` exports in `libmacrodoc_ffi.so`.
