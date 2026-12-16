#!/usr/bin/env bash
# SPDX-License-Identifier: MPL-2.0
set -euo pipefail

if [ -z "${MACRODOC_COMMON_LOADED:-}" ]; then
  _m_script_dir="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
  # shellcheck source=scripts/m-common.sh
  source "$_m_script_dir/m-common.sh"
fi
macrodoc_init_env

if [ "$(uname -s)" != "Darwin" ]; then
  echo "FAIL: m-ios requires macOS with Xcode 27+" >&2
  exit 1
fi
cd "$REPO_ROOT"

BUNDLE_CORE_CV=0
BUNDLE_OCR=1
while [ "$#" -gt 0 ]; do
  case "$1" in
    --bundle-core-cv)
      BUNDLE_CORE_CV=1; shift
      ;;
    --no-bundle-ocr)
      BUNDLE_OCR=0; shift
      ;;
    *)
      echo "Usage: m-ios [--bundle-core-cv] [--no-bundle-ocr]" >&2
      exit 2
      ;;
  esac
done

macrodoc_bindgen_uniffi "$REPO_ROOT"

echo "=== [1/3] Build libmacrodoc_ffi.a (aarch64-apple-ios) & validate C11 FFI header ==="
macrodoc_verify_ios_ffi "$REPO_ROOT"

DD_FULL="$REPO_ROOT/.direnv/cache/xcode/DerivedData-Full"
DD_SIDELOAD="$REPO_ROOT/.direnv/cache/xcode/DerivedData-Sideload"
SPM_CACHE="$REPO_ROOT/.direnv/cache/xcode/SourcePackages"
mkdir -p "$DD_FULL" "$DD_SIDELOAD" "$SPM_CACHE"

echo "=== [2/3] Build Macrodoc-Full, MacrodocTests & Macrodoc-Sideload via /usr/bin/xcodebuild ==="
bash "$REPO_ROOT/packaging/fdroid/build-mobile-ml-runtimes.sh" --target ios --with-ort

macrodoc_run_apple /usr/bin/xcodebuild \
  -project apps/ios/Macrodoc.xcodeproj \
  -scheme Macrodoc-Full \
  -configuration Release \
  -sdk iphoneos \
  -derivedDataPath "$DD_FULL" \
  -clonedSourcePackagesDirPath "$SPM_CACHE" \
  CODE_SIGNING_ALLOWED=NO \
  "LD_RUNPATH_SEARCH_PATHS=\$(inherited) @executable_path/Frameworks" \
  build

macrodoc_run_apple /usr/bin/xcodebuild \
  -project apps/ios/Macrodoc.xcodeproj \
  -scheme Macrodoc-Full \
  -configuration Debug \
  -sdk iphoneos \
  -derivedDataPath "$DD_FULL" \
  -clonedSourcePackagesDirPath "$SPM_CACHE" \
  CODE_SIGNING_ALLOWED=NO \
  "LD_RUNPATH_SEARCH_PATHS=\$(inherited) @executable_path/Frameworks" \
  build-for-testing

macrodoc_run_apple /usr/bin/xcodebuild \
  -project apps/ios/Macrodoc.xcodeproj \
  -scheme Macrodoc-Sideload \
  -configuration Release \
  -sdk iphoneos \
  -derivedDataPath "$DD_SIDELOAD" \
  -clonedSourcePackagesDirPath "$SPM_CACHE" \
  CODE_SIGNING_ALLOWED=NO \
  "LD_RUNPATH_SEARCH_PATHS=\$(inherited) @executable_path/Frameworks" \
  build

echo "=== [3/3] Symbol & Packaging Audit ==="
APP_FULL_DIR="$DD_FULL/Build/Products/Release-iphoneos/Macrodoc.app"
APP_SIDELOAD_DIR="$DD_SIDELOAD/Build/Products/Release-iphoneos/Macrodoc-Sideload.app"

rm -rf "$APP_FULL_DIR/core-cv" "$APP_SIDELOAD_DIR/core-cv" \
  "$APP_FULL_DIR/ppocrv5-base" "$APP_SIDELOAD_DIR/ppocrv5-base"
ios_bundle_flags=()
if [ "$BUNDLE_CORE_CV" -eq 1 ]; then
  stage_core_cv_bundle "$APP_FULL_DIR/core-cv" "$APP_SIDELOAD_DIR/core-cv"
  ios_bundle_flags+=(--bundle-core-cv)
fi
if [ "$BUNDLE_OCR" -eq 1 ]; then
  stage_ppocrv5_base_bundle "$APP_FULL_DIR/ppocrv5-base" "$APP_SIDELOAD_DIR/ppocrv5-base"
  ios_bundle_flags+=(--bundle-ocr)
fi

macrodoc_nix_py qa ios-bundles "${ios_bundle_flags[@]+"${ios_bundle_flags[@]}"}" "$APP_FULL_DIR/Info.plist" "$APP_SIDELOAD_DIR/Info.plist"

EXT_FULL_DIR="$APP_FULL_DIR/PlugIns/MacrodocShareExt.appex"
if [ -e "$EXT_FULL_DIR/Frameworks" ]; then
  echo "FAIL: MacrodocShareExt.appex must stay <= 28 MiB and never embed ML dylibs" >&2
  exit 1
fi
if [ -e "$EXT_FULL_DIR/Assets.car" ]; then
  echo "FAIL: MacrodocShareExt.appex must not embed Assets.car" >&2
  exit 1
fi
ext_kb="$(du -sk "$EXT_FULL_DIR" | awk '{print $1}')"
if [ "$ext_kb" -gt 28672 ]; then
  echo "FAIL: MacrodocShareExt.appex exceeds 28 MiB ceiling (${ext_kb} KiB)" >&2
  exit 1
fi

APP_FULL="$APP_FULL_DIR/Macrodoc"
EXT_FULL="$EXT_FULL_DIR/MacrodocShareExt"
APP_SIDELOAD="$APP_SIDELOAD_DIR/Macrodoc-Sideload"

if macrodoc_run_apple /usr/bin/nm -g "$EXT_FULL" 2> /dev/null | grep -q "macrodoc_frame_plane_"; then
  echo "FAIL: MacrodocShareExt must seal HPKE via CryptoKit and never link libmacrodoc_ffi.a" >&2
  exit 1
fi

assert_ios_frameworks_only_onnxruntime "$APP_FULL_DIR" "$APP_SIDELOAD_DIR"
for bin in "$APP_FULL" "$EXT_FULL" "$APP_SIDELOAD" \
  "$APP_FULL_DIR/Frameworks/onnxruntime.framework/onnxruntime" \
  "$APP_SIDELOAD_DIR/Frameworks/onnxruntime.framework/onnxruntime"; do
  if [ ! -f "$bin" ]; then
    echo "FAIL: missing binary $bin" >&2
    exit 1
  fi
  if macrodoc_run_apple /usr/bin/otool -L "$bin" | grep -E "CoreSpotlight|Photos\.framework|PHPhotoLibrary|libssl|libcrypto|libsqlite3"; then
    echo "FAIL: forbidden dynamic library in $bin" >&2
    exit 1
  fi
  if macrodoc_run_apple /usr/bin/nm -u "$bin" | grep -E "CSSearchableIndex|CoreSpotlight|PHPhotoLibrary|PHAssetChangeRequest|IndexedEntity|URLSessionConfiguration.*background|SSL_CTX|OPENSSL_"; then
    echo "FAIL: forbidden symbol in $bin" >&2
    exit 1
  fi
done
if [ -e "$APP_SIDELOAD_DIR/PlugIns" ] || [ -n "$(find "$APP_SIDELOAD_DIR" -name '*.appex' 2> /dev/null)" ]; then
  echo "FAIL: Macrodoc-Sideload must not contain PlugIns/ or .appex bundles" >&2
  exit 1
fi
SIDELOAD_ENT="$REPO_ROOT/apps/ios/MacrodocApp/Macrodoc-Sideload.entitlements"
test -f "$SIDELOAD_ENT"
if grep -q "com.apple.security.application-groups" "$SIDELOAD_ENT"; then
  echo "FAIL: Macrodoc-Sideload.entitlements must not declare application-groups" >&2
  exit 1
fi
xcent_hits="$(find "$DD_SIDELOAD" -name '*.xcent' -exec grep -l "com.apple.security.application-groups" {} + 2> /dev/null || true)"
if [ -n "$xcent_hits" ]; then
  echo "FAIL: built Macrodoc-Sideload entitlements contain application-groups: $xcent_hits" >&2
  exit 1
fi
if macrodoc_run_apple /usr/bin/codesign -d --entitlements :- "$APP_SIDELOAD_DIR" 2> /dev/null | grep -q "com.apple.security.application-groups"; then
  echo "FAIL: Macrodoc-Sideload codesign entitlements contain application-groups" >&2
  exit 1
fi
echo "m-ios PASSED (Full + Sideload built inside Nix with 0 forbidden symbols)"
