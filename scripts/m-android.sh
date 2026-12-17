#!/usr/bin/env bash
# SPDX-License-Identifier: MPL-2.0
set -euo pipefail

if [ -z "${MACRODOC_COMMON_LOADED:-}" ]; then
  _m_script_dir="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
  # shellcheck source=scripts/m-common.sh
  source "$_m_script_dir/m-common.sh"
fi
macrodoc_init_env

cd "$REPO_ROOT"

ONLINE=0
SKIP_DIFFOSCOPE=0
BUNDLE_CORE_CV=0
SIGN_RELEASE=0
BUILD_AAB=0
GRADLE_EXTRA_ARGS=()
while [ "$#" -gt 0 ]; do
  case "$1" in
    --online)
      ONLINE=1; shift
      ;;
    --skip-diffoscope)
      SKIP_DIFFOSCOPE=1; shift
      ;;
    --bundle-core-cv)
      BUNDLE_CORE_CV=1; shift
      ;;
    --sign)
      SIGN_RELEASE=1; shift
      ;;
    --aab)
      BUILD_AAB=1
      SIGN_RELEASE=1; shift
      ;;
    -h | --help)
      echo "Usage: m-android [--online] [--skip-diffoscope] [--bundle-core-cv] [--sign] [--aab]"
      echo "Default build is unsigned and bit-for-bit reproducible."
      echo "Pass --sign (signed APK) or --aab (signed Google Play App Bundle) to opt into .direnv/secrets/signing.env or MACRODOC_ANDROID_KEYSTORE* env vars."
      exit 0
      ;;
    *)
      GRADLE_EXTRA_ARGS+=("$1"); shift
      ;;
  esac
done

if [ "$SIGN_RELEASE" -eq 1 ]; then
  macrodoc_load_signing_env
  if [ -z "${MACRODOC_ANDROID_KEYSTORE:-}" ]; then
    echo "FAIL: --sign / --aab requires MACRODOC_ANDROID_KEYSTORE (set in env or .direnv/secrets/signing.env)" >&2
    exit 1
  fi
else
  # Keep default reproducible builds strictly unsigned even if local signing env vars are exported.
  unset MACRODOC_ANDROID_KEYSTORE MACRODOC_ANDROID_KEYSTORE_PASSWORD \
    MACRODOC_ANDROID_KEY_ALIAS MACRODOC_ANDROID_KEY_PASSWORD
fi

ANDROID_CORE_CV_ASSETS="$REPO_ROOT/apps/android/app/src/main/assets/core-cv"
ANDROID_CORE_CV_STAGE="$REPO_ROOT/.direnv/cache/android-core-cv"
rm -rf "$ANDROID_CORE_CV_ASSETS" "$ANDROID_CORE_CV_STAGE"
rmdir "$REPO_ROOT/apps/android/app/src/main/assets" 2> /dev/null || true
if [ "$BUNDLE_CORE_CV" -eq 1 ]; then
  stage_core_cv_bundle "$ANDROID_CORE_CV_STAGE"
  export MACRODOC_BUNDLE_CORE_CV_DIR="$ANDROID_CORE_CV_STAGE"
  GRADLE_EXTRA_ARGS+=("-PmacrodocBundleCoreCv=true")
  trap 'rm -rf "$ANDROID_CORE_CV_STAGE"' EXIT
fi

echo "=== [1/6] Audit verification-metadata.xml ==="
META_XML="$REPO_ROOT/apps/android/gradle/verification-metadata.xml"
xmllint --noout "$META_XML"
if [ "$ONLINE" -eq 0 ] && grep -q "PENDING_" "$META_XML"; then
  echo "FAIL: verification-metadata.xml still contains PENDING_ placeholders" >&2
  exit 1
fi

echo "=== [2/6] Regenerate UniFFI Kotlin bindings ==="
macrodoc_bindgen_uniffi "$REPO_ROOT"

echo "=== [3/6] Build static libsqlcipher.a, libmacrodoc_ffi.so (with direct Rust JNI), and mobile ML runtimes ==="
export TZ=UTC
export LC_ALL=C
macrodoc_build_android_ffi_so "$REPO_ROOT" 1
bash "$REPO_ROOT/packaging/fdroid/build-mobile-ml-runtimes.sh" --target android --with-ort

for so in \
  "$REPO_ROOT/target/aarch64-linux-android/release/libmacrodoc_ffi.so" \
  "$REPO_ROOT/.direnv/cache/mobile-runtimes/android/"*.so; do
  assert_android_so_aligned_and_clean "$so"
done

assert_android_ffi_jni_exports "$REPO_ROOT/target/aarch64-linux-android/release/libmacrodoc_ffi.so"

STAGE_LIBS="$REPO_ROOT/target/android-jni-libs/arm64-v8a"
rm -rf "$STAGE_LIBS"
mkdir -p "$STAGE_LIBS"
cp -f "$REPO_ROOT/target/aarch64-linux-android/release/libmacrodoc_ffi.so" "$STAGE_LIBS/"
cp -f "$REPO_ROOT/.direnv/cache/mobile-runtimes/android/"*.so "$STAGE_LIBS/"

if [ ! -x "$REPO_ROOT/apps/android/gradlew" ]; then
  echo "FAIL: apps/android/gradlew missing" >&2
  exit 1
fi

GRADLE_OPTS_LIST=(
  "-Dorg.gradle.project.android.builder.sdkDownload=false"
)
if [ "$ONLINE" -eq 1 ] && [ -n "${SSL_CERT_FILE:-}" ] && [ -f "${SSL_CERT_FILE:-}" ]; then
  PROXY_JKS="$GRADLE_USER_HOME/proxy-truststore.jks"
  if [ ! -f "$PROXY_JKS" ] || [ "$SSL_CERT_FILE" -nt "$PROXY_JKS" ]; then
    rm -f "$PROXY_JKS"
    cp -f "$JAVA_HOME/lib/security/cacerts" "$PROXY_JKS"
    chmod 644 "$PROXY_JKS"
    keytool -importcert -noprompt -trustcacerts -alias macrodoc-proxy \
      -file "$SSL_CERT_FILE" -keystore "$PROXY_JKS" -storepass changeit > /dev/null
  fi
  GRADLE_OPTS_LIST+=("-Djavax.net.ssl.trustStore=$PROXY_JKS" "-Djavax.net.ssl.trustStorePassword=changeit")
fi
if [ "$ONLINE" -eq 1 ] && [ -n "${HTTPS_PROXY:-}" ]; then
  proxy_hostport="${HTTPS_PROXY#http://}"
  proxy_hostport="${proxy_hostport#https://}"
  proxy_hostport="${proxy_hostport%%/*}"
  proxy_host="${proxy_hostport%%:*}"
  proxy_port="${proxy_hostport##*:}"
  GRADLE_OPTS_LIST+=(
    "-Dhttps.proxyHost=$proxy_host" "-Dhttps.proxyPort=$proxy_port"
    "-Dhttp.proxyHost=$proxy_host" "-Dhttp.proxyPort=$proxy_port"
  )
fi

GRADLE_MODE_FLAGS=(--no-daemon)
if [ "$ONLINE" -eq 0 ]; then
  GRADLE_MODE_FLAGS+=(--offline)
fi

GRADLE_TASKS=(testDebugUnitTest lintRelease assembleRelease)
if [ "$BUILD_AAB" -eq 1 ]; then
  GRADLE_TASKS+=(bundleRelease)
fi

echo "=== [4/6] Gradle Build #1 (${GRADLE_TASKS[*]}) ==="
cd "$REPO_ROOT/apps/android"
./gradlew "${GRADLE_TASKS[@]}" "${GRADLE_MODE_FLAGS[@]}" "${GRADLE_OPTS_LIST[@]}" "${GRADLE_EXTRA_ARGS[@]}"

APK_MAIN="$(find app/build/outputs/apk/release -name '*.apk' ! -name '*unaligned*' | head -n 1)"
if [ -z "$APK_MAIN" ]; then
  echo "FAIL: no release APK produced by :app:assembleRelease" >&2
  exit 1
fi

ZIPALIGN_BIN="$ANDROID_HOME/build-tools/37.0.0/zipalign"
APKSIGNER_BIN="$ANDROID_HOME/build-tools/37.0.0/apksigner"
echo "=== [5/6] Verify 16 KB zipalign, embedded .so ELF alignment, and optional signatures ==="
"$ZIPALIGN_BIN" -c -P 16 -v 4 "$APK_MAIN"
if [ "$SIGN_RELEASE" -eq 1 ] && [ -x "$APKSIGNER_BIN" ]; then
  "$APKSIGNER_BIN" verify --min-sdk-version 37 --print-certs "$APK_MAIN"
fi
if [ "$BUILD_AAB" -eq 1 ]; then
  AAB_MAIN="$(find app/build/outputs/bundle/release -name '*.aab' | head -n 1)"
  if [ -z "$AAB_MAIN" ]; then
    echo "FAIL: no release AAB produced by :app:bundleRelease" >&2
    exit 1
  fi
  jarsigner -verify "$AAB_MAIN" > /dev/null
  aab_onnx_cnt="$(unzip -Z1 "$AAB_MAIN" | grep -c '\.onnx$' || true)"
  if [ "$BUNDLE_CORE_CV" -eq 0 ] && [ "$aab_onnx_cnt" -ne 0 ]; then
    echo "FAIL: default AAB must contain 0 .onnx blobs, found $aab_onnx_cnt" >&2
    exit 1
  fi
  echo "Verified signed Google Play AAB: $REPO_ROOT/apps/android/$AAB_MAIN"
fi
EXTRACT_DIR="$REPO_ROOT/target/android-repro/extracted"
rm -rf "$EXTRACT_DIR" "$REPO_ROOT/target/android-repro/build1" "$REPO_ROOT/target/android-repro/build2"
mkdir -p "$EXTRACT_DIR" "$REPO_ROOT/target/android-repro/build1" "$REPO_ROOT/target/android-repro/build2"
cp -f "$APK_MAIN" "$REPO_ROOT/target/android-repro/build1/app-release.apk"
unzip -q -o "$APK_MAIN" 'lib/arm64-v8a/*.so' -d "$EXTRACT_DIR"
for apk_so in "$EXTRACT_DIR"/lib/arm64-v8a/*.so; do
  assert_android_so_aligned_and_clean "$apk_so" "Packaged $(basename "$apk_so")"
done
apk_entries="$(unzip -Z1 "$APK_MAIN")"
apk_onnx_cnt="$(printf '%s\n' "$apk_entries" | grep -c '\.onnx$' || true)"
if [ "$BUNDLE_CORE_CV" -eq 0 ]; then
  if [ "$apk_onnx_cnt" -ne 0 ]; then
    echo "FAIL: default APK must contain 0 .onnx blobs, found $apk_onnx_cnt" >&2
    exit 1
  fi
  echo "Default APK verified: 0 .onnx blobs"
else
  for expected_asset in \
    assets/core-cv/mobilenetv4_docseg_320.onnx \
    assets/core-cv/uvdoc_crease_65x45.onnx \
    assets/core-cv/core-cv-models.sha256; do
    if ! printf '%s\n' "$apk_entries" | grep -qx "$expected_asset"; then
      echo "FAIL: --bundle-core-cv APK missing $expected_asset" >&2
      exit 1
    fi
  done
  echo "Bundled core-cv APK verified: 2 .onnx + core-cv-models.sha256"
fi

if [ "$SKIP_DIFFOSCOPE" -eq 0 ]; then
  echo "=== [6/6] Clean Gradle Build #2 & diffoscope Reproducibility Check ==="
  ./gradlew clean "${GRADLE_MODE_FLAGS[@]}"
  ./gradlew assembleRelease "${GRADLE_MODE_FLAGS[@]}" "${GRADLE_OPTS_LIST[@]}" "${GRADLE_EXTRA_ARGS[@]}"
  cp -f "$APK_MAIN" "$REPO_ROOT/target/android-repro/build2/app-release.apk"
  TERM="${TERM:-xterm-256color}" \
    TERMINFO_DIRS="${MACRODOC_NIX_TERMINFO_DIRS:-/usr/share/terminfo}" \
    diffoscope --text-color=never \
    "$REPO_ROOT/target/android-repro/build1/app-release.apk" \
    "$REPO_ROOT/target/android-repro/build2/app-release.apk"
  cmp -s \
    "$REPO_ROOT/target/android-repro/build1/app-release.apk" \
    "$REPO_ROOT/target/android-repro/build2/app-release.apk"
  sha256sum \
    "$REPO_ROOT/target/android-repro/build1/app-release.apk" \
    "$REPO_ROOT/target/android-repro/build2/app-release.apk"
fi

echo "m-android PASSED"
