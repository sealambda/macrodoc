# How to Build and Verify Android

`Macrodoc` targets `Google Pixel` devices running `Android 17` (`API 37`, `arm64-v8a` only, `NDK r30 LTS` `30.0.16248370`, `Kotlin 2.5.0`, `Jetpack Compose` `Material 3 Expressive`) with direct Rust `JNI` exports and bit-for-bit reproducible release `APKs`.

## 1. Run the Full Offline Reproducible Build (`m-android`)

On a fresh clone, populate `.direnv/cache/gradle` once with `--online` (verifying every downloaded artifact against `apps/android/gradle/verification-metadata.xml`):

```bash
m-android --online
```

After the Gradle cache is warm, run 100% offline inside `nix develop --offline`:

```bash
m-android
```

`m-android` performs every verification step offline:

1. Checks `apps/android/gradle/verification-metadata.xml` for zero `PENDING_` placeholders and zero Google proprietary artifacts (`com.google.android.gms`, `com.google.mlkit`, `androidx.appsearch`, `play-services`).
2. Regenerates Kotlin `UniFFI` bindings (`macrodoc_bindgen_uniffi`).
3. Compiles static `libsqlcipher.a` (zero `OpenSSL`, using `aws-lc-rs`) and `libmacrodoc_ffi.so` directly from Rust with `-Wl,-z,max-page-size=16384`, `-Wl,-z,common-page-size=16384`, `--build-id=none`, and deterministic path remapping (`scripts/m-common.sh`).
4. Verifies `0x4000` (`16 KiB`) `LOAD` segment alignment on every shipped `.so` using `llvm-readelf -l`.
5. Executes `./gradlew testDebugUnitTest lintRelease assembleRelease --offline --no-daemon`.
6. Verifies `zipalign -c -P 16 -v 4` and zero bundled `.onnx` blobs (unless you pass `--bundle-core-cv`).
7. Runs a second clean build and asserts byte-for-byte identical APK SHA-256 digests with `cmp -s` and `diffoscope`.

For faster inner-loop checks during development (skipping the second `diffoscope` build pass):

```bash
m-android --skip-diffoscope
```

To build a signed release `APK` (`--sign`) or Google Play App Bundle (`--aab`) using gitignored `.direnv/secrets/signing.env` (`chmod 600`; see [Configure Release Signing](release-signing.md)), run:

```bash
m-android --aab --skip-diffoscope
```

To embed SHA-256-verified `core-cv` weights into an APK:

```bash
m-android --bundle-core-cv
```

## 2. Run Hardware Profiling Gates (`m-hw-android`)

Validate host Android pressure wiring offline without a connected handset:

```bash
m-hw-android --dry-run
```

On a USB-connected Pixel running `Android 17+`, `m-hw-android` captures `adb shell dumpsys meminfo --package com.sealambda.macrodoc` and `dumpsys activity services`, rejects any `foregroundServiceType="dataSync"` service, and runs `com.sealambda.macrodoc.benchmark` instrumentation if installed:

```bash
m-hw-android --serial "<DEVICE_SERIAL>"
```

## 3. F-Droid Reproducible Recipe

The F-Droid build recipe and its current pre-`1.0` deferral status live under [`packaging/fdroid/`](../../packaging/fdroid/README.md):

```bash
packaging/fdroid/build-android-reproducible.sh --offline
```

See [Distribution and Platform Sovereignty](../explanation/distribution-and-sovereignty.md) for the `Obtainium` and `F-Droid` distribution model.
