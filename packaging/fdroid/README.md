# F-Droid Release Packaging Status (Deferred)

Upstream F-Droid submission (`packaging/fdroid/com.sealambda.macrodoc.fdroid.yml`) is intentionally **deferred** until the remaining pre-release external gates close. All local Android reproducible-build infrastructure (`m-android`, `packaging/fdroid/build-android-reproducible.sh`, `packaging/fdroid/ort-deps.sha256`, and `apps/android/gradle/verification-metadata.xml`) already runs offline and builds 16 KB ELF-aligned, deterministic `APK` files.

## Deferral Blockers

1. **Upstream F-Droid build server support for Android 17 (`API 37`) and `NDK r30 LTS` (`30.0.16248370`):**
   - `com.sealambda.macrodoc.fdroid.yml` targets `compileSdk = 37`, `minSdk = 37`, `targetSdk = 37`, and `ndk: r30` (`arm64-v8a` only). Upstream `fdroidserver` VM images must include `platforms;android-37` and `ndk;30.0.16248370` before an automated build recipe can pass on F-Droid builders.
2. **Offline ORT CMake dependency mirror verification inside `fdroidserver`:**
   - The `packaging/fdroid/ort-deps.sha256` manifest pins all 15 upstream archive digests, and `packaging/fdroid/build-mobile-ml-runtimes.sh` builds OpenSSL-free `libonnxruntime.so` with `-Wl,-z,max-page-size=16384`. End-to-end execution of `fetch-verified-onnxruntime-deps.sh` + `build-android-reproducible.sh --offline` inside an isolated Debian `fdroidserver` VM image remains deferred until the release cut.
3. **Converged Clean-Room Core-CV Model Checksums and Release Signing Placeholders:**
   - `packaging/fdroid/core-cv-models.sha256` currently holds `PENDING_TRAIN_CLUSTER_RELEASE_SHA256` for `mobilenetv4_docseg_320.onnx` (`<= 1,500,000 B`) and `uvdoc_crease_65x45.onnx` (`<= 8,000,000 B`), while `apps/android/app/src/main/assets/adi-registration.properties` and `com.sealambda.macrodoc.fdroid.yml` hold `PENDING_OFFLINE_HSM_RELEASE_CERT_SHA256`. `UVDoc` local verification baseline EPE currently exceeds the `1.8 px` cloud gate.
   - Before cutting `v1.0.0` binary APKs/IPAs, the release must pin those model and signing digests. It must also bundle a third-party `NOTICE` file covering `Apache-2.0` (`pdf.ttf`, `ONNX Runtime`), `SQLCipher`, and Rust/Gradle dependencies.

## What Works Today

- `nix develop --offline --command m-android` verifies `verification-metadata.xml`, regenerates `UniFFI` Kotlin bindings, builds static `libsqlcipher.a` + `libmacrodoc_ffi.so` (direct Rust JNI exports, `0x4000` `LOAD` alignment, zero OpenSSL), builds `app-release.apk` offline, verifies `zipalign -c -P 16`, and confirms determinism with `diffoscope`.
- `packaging/fdroid/build-android-reproducible.sh --offline` mirrors the F-Droid build steps locally using the direct Rust JNI `libmacrodoc_ffi.so` pipeline.
