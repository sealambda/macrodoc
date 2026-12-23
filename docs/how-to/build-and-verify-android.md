# How to Build and Verify Android

`Macrodoc` targets `Google Pixel` devices running `Android 17` with direct Rust `JNI` exports and bit-for-bit reproducible release `APKs`. [`AGENTS.md`](../../AGENTS.md) invariants 9 and 10 state the SDK, NDK, ABI, and Kotlin versions.

## 1. Run the Full Offline Reproducible Build (`m-android`)

On a fresh clone, download the `ONNX Runtime` sources once. The script checks every archive against `packaging/fdroid/ort-deps.sha256`:

```bash
nix develop --command packaging/fdroid/fetch-verified-onnxruntime-deps.sh \
  --download --mirror .direnv/cache/ort-mirror --check-only
```

Then populate `.direnv/cache/gradle` once with `--online` (verifying every downloaded artifact against `apps/android/gradle/verification-metadata.xml`):

```bash
m-android --online
```

After the Gradle cache is warm, run 100% offline inside `nix develop --offline`:

```bash
m-android
```

`m-android` performs every verification step offline:

1. Checks `apps/android/gradle/verification-metadata.xml` for zero `PENDING_` placeholders and zero Google proprietary artifacts ([`AGENTS.md`](../../AGENTS.md) invariant 5).
2. Regenerates Kotlin `UniFFI` bindings (`macrodoc_bindgen_uniffi`).
3. Compiles static `libsqlcipher.a` (zero `OpenSSL`, using `aws-lc-rs`) and `libmacrodoc_ffi.so` directly from Rust with the `16 KiB` page-size linker flags and deterministic path remapping (`scripts/m-common.sh`). [`AGENTS.md`](../../AGENTS.md) invariant 9 lists the flags.
4. Verifies `0x4000` (`16 KiB`) `LOAD` segment alignment on every shipped `.so` using `llvm-readelf -l`.
5. Executes `./gradlew testDebugUnitTest lintRelease assembleRelease --offline --no-daemon`.
6. Verifies `zipalign -c -P 16 -v 4` and zero bundled `.onnx` blobs (unless you pass `--bundle-core-cv`).
7. Runs a second clean build and asserts byte-for-byte identical APK SHA-256 digests with `cmp -s` and `diffoscope`.

For faster inner-loop checks during development (skipping the second `diffoscope` build pass):

```bash
m-android --skip-diffoscope
```

The default release `APK` is unsigned, so a phone rejects it. To try the app on a connected Pixel, build and install the debug `APK`:

```bash
m-android --online --skip-diffoscope assembleDebug
adb install apps/android/app/build/outputs/apk/debug/app-debug.apk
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
