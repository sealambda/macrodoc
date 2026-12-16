# `Android 17` Direct Rust `JNI`, `16 KiB` ELF, and Dual iOS Packaging

- **Status:** accepted
- **Date:** 2026-12-15
- **Scope:** `crates/macrodoc-ffi`, `apps/android`, `apps/ios`, `packaging/`

## Context and Problem Statement

Android 15–17 devices enforce `16 KiB` memory page alignment for native libraries, and maintaining a separate C11 `native-bridge` (`CMakeLists.txt` + `macrodoc_jni.c`) duplicated JNI marshaling and error handling on top of `macrodoc-ffi`. Meanwhile, free Personal Team iOS accounts cap side-loaded installs at 10 App IDs per 7 days and strip App Extensions and App Groups.

## Decision Drivers

- Eliminate the redundant C11 Android JNI glue layer and keep release `APKs` bit-for-bit reproducible and `0x4000`-aligned.
- Support both notarized/paid iOS deployments and free-Apple-ID side-loading without runtime crashes or Keychain lockouts.
- Keep all app-store-free release feeds cleanly separated from source code under `packaging/`.

## Considered Options

- **Option 1:** Export all `Java_com_sealambda_macrodoc_NativeFrameBridge_*` `JNI` symbols directly from Rust (`libmacrodoc_ffi.so`, `arm64-v8a`, `compileSdk = minSdk = targetSdk = 37`, `NDK r30 LTS`, `-Wl,-z,max-page-size=16384`, `--build-id=none`, `useLegacyPackaging = false`, zero C11 `native-bridge`), build dual iOS targets (`Macrodoc-Full` + strictly `1-App-ID` `Macrodoc-Sideload`), and place all release recipes/feeds under `packaging/{fdroid,altstore,obtainium}/`.
- **Option 2:** Retain a separate C11 `CMake` `libmacrodoc_jni.so` wrapper and support legacy `< API 37` / `< iOS 27` shims.

## Decision Outcome

Chosen option: **Option 1**. Direct Rust `JNI` eliminates CMake/C11 FFI drift and cuts build complexity. Dual iOS targets keep `Macrodoc-Sideload.ipa` strictly `1-App-ID` (zero `.appex`, zero App Groups, omitted `kSecAttrAccessGroup`, `kSecAttrService = "com.sealambda.macrodoc.v1.<vault_uuid>"`, `KEK_recovery` onboarding).

### Consequences

- Good, because `m-android` deterministically verifies `0x4000` `LOAD` alignment (`llvm-readelf -l`), `zipalign -c -P 16`, offline Gradle `testDebugUnitTest` + `lintRelease` + `assembleRelease`, and dual-build byte-identical `diffoscope` `APKs`.
- Good, because `Macrodoc-Sideload` installs cleanly on free Personal Teams without hitting App ID or entitlement signing errors.
- Bad, because the project does not support non-`arm64-v8a` Android devices or pre-Android 17 / pre-iOS 27 OS releases.

### Verification Seam

- `m-android` (`llvm-readelf`, `zipalign -P 16`, `diffoscope`), `m-ios` (`Info.plist` + symbol + ShareExt audits), and `packaging/fdroid/build-android-reproducible.sh --offline`.
