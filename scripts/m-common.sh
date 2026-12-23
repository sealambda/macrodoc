#!/usr/bin/env bash
# SPDX-License-Identifier: MPL-2.0

export MACRODOC_COMMON_LOADED=1

macrodoc_init_env() {
  REPO_ROOT="${MACRODOC_REPO_ROOT:-$(git rev-parse --show-toplevel 2> /dev/null || pwd)}"
  export MACRODOC_REPO_ROOT="$REPO_ROOT"
  export SOURCE_DATE_EPOCH="${SOURCE_DATE_EPOCH:-1765411200}"
  export CARGO_HOME="${CARGO_HOME:-$REPO_ROOT/.direnv/cache/cargo}"
  export CARGO_NET_OFFLINE="true"
  export GRADLE_USER_HOME="${GRADLE_USER_HOME:-$REPO_ROOT/.direnv/cache/gradle}"
  export ANDROID_USER_HOME="${ANDROID_USER_HOME:-$REPO_ROOT/.direnv/cache/android}"
  unset ANDROID_PREFS_ROOT
  export UV_CACHE_DIR="${UV_CACHE_DIR:-$REPO_ROOT/.direnv/cache/uv}"
  export UV_PROJECT_ENVIRONMENT="${UV_PROJECT_ENVIRONMENT:-$REPO_ROOT/.direnv/ml-venv}"
  export RUFF_CACHE_DIR="${RUFF_CACHE_DIR:-$REPO_ROOT/.direnv/cache/ruff}"
  export UV_TOOL_DIR="${UV_TOOL_DIR:-$REPO_ROOT/.direnv/tools/uv-tools}"
  export UV_TOOL_BIN_DIR="${UV_TOOL_BIN_DIR:-$REPO_ROOT/.direnv/tools/uv-tools/bin}"
  export TYPST_FONT_PATHS="${TYPST_FONT_PATHS:-}"
  export PIP_CACHE_DIR="${PIP_CACHE_DIR:-$REPO_ROOT/.direnv/cache/pip}"
  export MPLCONFIGDIR="${MPLCONFIGDIR:-$REPO_ROOT/.direnv/cache/matplotlib}"
  export XDG_CACHE_HOME="${XDG_CACHE_HOME:-$REPO_ROOT/.direnv/cache/xdg}"
  export XDG_DATA_HOME="${XDG_DATA_HOME:-$REPO_ROOT/.direnv/cache/xdg-data}"
  export XDG_CONFIG_HOME="${XDG_CONFIG_HOME:-$REPO_ROOT/.direnv/cache/xdg-config}"
  export XCODE_DERIVED_DATA_PATH="${XCODE_DERIVED_DATA_PATH:-$REPO_ROOT/.direnv/cache/xcode/DerivedData}"
  export XCODE_SOURCE_PACKAGES_PATH="${XCODE_SOURCE_PACKAGES_PATH:-$REPO_ROOT/.direnv/cache/xcode/SourcePackages}"
  export BLENDER_USER_CONFIG="${BLENDER_USER_CONFIG:-$REPO_ROOT/.direnv/cache/blender/config}"
  export BLENDER_USER_SCRIPTS="${BLENDER_USER_SCRIPTS:-$REPO_ROOT/.direnv/cache/blender/scripts}"
  export BLENDER_USER_DATAFILES="${BLENDER_USER_DATAFILES:-$REPO_ROOT/.direnv/cache/blender/datafiles}"
  export BLENDER_USER_EXTENSIONS="${BLENDER_USER_EXTENSIONS:-$REPO_ROOT/.direnv/cache/blender/extensions}"
  export BLENDER_USER_RESOURCES="${BLENDER_USER_RESOURCES:-$REPO_ROOT/.direnv/cache/blender/resources}"
  export CLOUDSDK_CONFIG="${CLOUDSDK_CONFIG:-$REPO_ROOT/.direnv/cache/gcloud}"
  export CLOUDSDK_CORE_DISABLE_USAGE_REPORTING="${CLOUDSDK_CORE_DISABLE_USAGE_REPORTING:-true}"
  export CLOUDSDK_COMPONENT_MANAGER_DISABLE_UPDATE_CHECK="${CLOUDSDK_COMPONENT_MANAGER_DISABLE_UPDATE_CHECK:-true}"

  if [ -n "${SSL_CERT_FILE:-}" ] && [ -z "${CARGO_HTTP_CAINFO:-}" ]; then
    export CARGO_HTTP_CAINFO="$SSL_CERT_FILE"
  fi

  mkdir -p "$CARGO_HOME" "$REPO_ROOT/.direnv/cache/advisory-db" \
    "$GRADLE_USER_HOME" "$ANDROID_USER_HOME" "$XDG_CACHE_HOME" "$RUFF_CACHE_DIR" \
    "$UV_TOOL_DIR" "$UV_TOOL_BIN_DIR" \
    "$BLENDER_USER_CONFIG" "$BLENDER_USER_SCRIPTS" "$BLENDER_USER_DATAFILES" \
    "$BLENDER_USER_EXTENSIONS" "$BLENDER_USER_RESOURCES" \
    "$CLOUDSDK_CONFIG" \
    "$REPO_ROOT/.direnv/services"
  chmod 700 "$CLOUDSDK_CONFIG"
  if [ -n "${MACRODOC_ADVISORY_DB_SRC:-}" ] && [ -d "${MACRODOC_ADVISORY_DB_SRC}" ]; then
    ln -sfn "$MACRODOC_ADVISORY_DB_SRC" "$REPO_ROOT/.direnv/cache/advisory-db/advisory-db-3157b0e258782691"
  fi
  if [ "$(uname -s)" = "Darwin" ]; then
    case ":$PATH:" in
      *:/usr/bin:*) ;;
      *) export PATH="$PATH:/usr/bin:/bin" ;;
    esac
  fi
}

macrodoc_file_mode() {
  local target="$1"
  if stat -c '%a' "$target" 2> /dev/null; then
    return 0
  fi
  /usr/bin/stat -f '%Lp' "$target"
}

# Loads local signing settings from gitignored `.direnv/secrets/signing.env` without `eval`/`source`.
# Enforces 0600/0400 permissions, rejects symlinks, allows only signing keys, and preserves caller env.
macrodoc_load_signing_env() {
  local signing_env="${MACRODOC_SIGNING_ENV:-$REPO_ROOT/.direnv/secrets/signing.env}"
  if [ ! -e "$signing_env" ]; then
    return 0
  fi
  if [ -L "$signing_env" ] || [ ! -f "$signing_env" ]; then
    echo "FAIL: signing env must be a regular non-symlink file: $signing_env" >&2
    exit 1
  fi
  local mode
  mode="$(macrodoc_file_mode "$signing_env")"
  case "$mode" in
    600 | 400) ;;
    *)
      echo "FAIL: $signing_env has unsafe permissions ($mode); run: chmod 600 \"$signing_env\"" >&2
      exit 1
      ;;
  esac
  local line key val sq="'\\''"
  while IFS= read -r line || [ -n "$line" ]; do
    case "$line" in
      "" | \#*) continue ;;
    esac
    key="${line%%=*}"
    val="${line#*=}"
    case "$key" in
      DEVELOPMENT_TEAM | IOS_DEVELOPMENT_TEAM | IOS_BUNDLE_ID | IOS_BUNDLE_PREFIX | \
        IOS_DEVICE | ASC_API_KEY_PATH | ASC_API_KEY_ID | ASC_API_ISSUER_ID | \
        ANDROID_APPLICATION_ID | MACRODOC_ANDROID_KEYSTORE | \
        MACRODOC_ANDROID_KEYSTORE_PASSWORD | MACRODOC_ANDROID_KEY_ALIAS | \
        MACRODOC_ANDROID_KEY_PASSWORD) ;;
      *) continue ;;
    esac
    if [ -n "${!key:-}" ]; then
      continue
    fi
    if [[ "$val" == \'*\' ]]; then
      val="${val:1:${#val}-2}"
      val="${val//"$sq"/\'}"
    elif [[ "$val" == \"*\" ]]; then
      val="${val:1:${#val}-2}"
    fi
    printf -v "$key" '%s' "$val"
    export "${key?}"
  done < "$signing_env"
}

macrodoc_python_src() {
  if [ -d "${REPO_ROOT:-}/python/src/macrodoc_dev" ]; then
    printf '%s\n' "$REPO_ROOT/python/src"
  elif [ -n "${MACRODOC_PYTHON_SRC:-}" ] && [ -d "$MACRODOC_PYTHON_SRC/macrodoc_dev" ]; then
    printf '%s\n' "$MACRODOC_PYTHON_SRC"
  else
    printf '%s\n' "$(pwd)/python/src"
  fi
}

macrodoc_nix_py() {
  local src
  src="$(macrodoc_python_src)"
  PYTHONPATH="$src${PYTHONPATH:+:$PYTHONPATH}" python3 -B -m macrodoc_dev "$@"
}

macrodoc_py() {
  local src py
  src="$(macrodoc_python_src)"
  py="${REPO_ROOT:-$(pwd)}/.direnv/ml-venv/bin/python"
  if [ ! -x "$py" ]; then
    py="python3"
  fi
  PYTHONPATH="$src${PYTHONPATH:+:$PYTHONPATH}" "$py" -B -m macrodoc_dev "$@"
}

# Without NIX_* flags the Nix `cc` wrapper cannot find libiconv, so cargo build scripts must link with Xcode clang.
macrodoc_run_apple() {
  env \
    -u CC -u CXX -u LD -u AR -u NM -u RANLIB -u STRIP -u SDKROOT -u DEVELOPER_DIR \
    -u MACOSX_DEPLOYMENT_TARGET -u ZERO_AR_DATE \
    -u NIX_CC -u NIX_CC_FOR_BUILD -u NIX_BINTOOLS -u NIX_BINTOOLS_FOR_BUILD \
    -u NIX_CFLAGS_COMPILE -u NIX_CFLAGS_COMPILE_FOR_BUILD \
    -u NIX_LDFLAGS -u NIX_LDFLAGS_FOR_BUILD -u NIX_HARDENING_ENABLE \
    -u NIX_CC_WRAPPER_TARGET_BUILD_arm64_apple_darwin \
    -u NIX_BINTOOLS_WRAPPER_TARGET_HOST_arm64_apple_darwin \
    -u NIX_BINTOOLS_WRAPPER_TARGET_BUILD_arm64_apple_darwin \
    -u DYLD_LIBRARY_PATH -u DYLD_FALLBACK_LIBRARY_PATH \
    CARGO_TARGET_AARCH64_APPLE_DARWIN_LINKER=/usr/bin/clang \
    "$@"
}

assert_host_runtime_no_openssl() {
  local rt="${ORT_DYLIB_PATH:-}"
  if [ -z "$rt" ] || [ ! -f "$rt" ]; then
    echo "FAIL: missing ML runtime library $rt" >&2
    exit 1
  fi
  if [ "$(uname -s)" = "Darwin" ]; then
    if /usr/bin/otool -L "$rt" | grep -qiE "libssl|libcrypto" || /usr/bin/nm -u "$rt" | grep -qE "SSL_CTX|OPENSSL_"; then
      echo "FAIL: OpenSSL contamination in $rt" >&2
      exit 1
    fi
  else
    if llvm-readelf -d "$rt" | grep -qiE "libssl|libcrypto"; then
      echo "FAIL: OpenSSL contamination in $rt" >&2
      exit 1
    fi
  fi
}

stage_ppocrv5_base_bundle() {
  local ocr_src="$REPO_ROOT/.direnv/models/installed/ppocrv5-base"
  local required=(
    ppocrv5_mobile_det.onnx
    ppocrv5_mobile_rec.onnx
    ppocrv5_keys.txt
    pp_doclayout_s.onnx
  )
  local fname dest
  for fname in "${required[@]}"; do
    if [ ! -f "$ocr_src/$fname" ]; then
      echo "FAIL: missing ppocrv5-base OCR asset '$ocr_src/$fname' (run 'm-models hydrate' and 'm-models pack', or pass --no-bundle-ocr)" >&2
      exit 1
    fi
  done
  for dest in "$@"; do
    mkdir -p "$dest"
    for fname in "${required[@]}"; do
      cp -f "$ocr_src/$fname" "$dest/$fname"
    done
    (
      cd "$dest" || exit 1
      if command -v sha256sum > /dev/null 2>&1; then
        sha256sum "${required[@]}" > ppocrv5-base-models.sha256
      else
        shasum -a 256 "${required[@]}" > ppocrv5-base-models.sha256
      fi
    )
  done
}

stage_core_cv_bundle() {
  local core_cv_src="" dest
  if [ -f "$REPO_ROOT/.direnv/models/trained/core-cv/mobilenetv4_docseg_320.onnx" ] \
    && [ -f "$REPO_ROOT/.direnv/models/trained/core-cv/uvdoc_crease_65x45.onnx" ]; then
    core_cv_src="$REPO_ROOT/.direnv/models/trained/core-cv"
  fi
  if [ -z "$core_cv_src" ]; then
    echo "FAIL: --bundle-core-cv requires trained Core-CV ONNX weights under .direnv/models/trained/core-cv (refusing random-init placeholders)" >&2
    exit 1
  fi
  for dest in "$@"; do
    mkdir -p "$dest"
    cp -f "$core_cv_src/mobilenetv4_docseg_320.onnx" "$core_cv_src/uvdoc_crease_65x45.onnx" "$dest/"
    if [ -f "$core_cv_src/core-cv-models.sha256" ]; then
      cp -f "$core_cv_src/core-cv-models.sha256" "$dest/core-cv-models.sha256"
      (
        cd "$dest" || exit 1
        grep -q 'mobilenetv4_docseg_320\.onnx' core-cv-models.sha256 || {
          echo "FAIL: core-cv-models.sha256 missing mobilenetv4_docseg_320.onnx entry" >&2
          exit 1
        }
        grep -q 'uvdoc_crease_65x45\.onnx' core-cv-models.sha256 || {
          echo "FAIL: core-cv-models.sha256 missing uvdoc_crease_65x45.onnx entry" >&2
          exit 1
        }
        if command -v sha256sum > /dev/null 2>&1; then
          sha256sum -c core-cv-models.sha256
        else
          shasum -a 256 -c core-cv-models.sha256
        fi
      )
    else
      (
        cd "$dest" || exit 1
        if command -v sha256sum > /dev/null 2>&1; then
          sha256sum mobilenetv4_docseg_320.onnx uvdoc_crease_65x45.onnx > core-cv-models.sha256
        else
          shasum -a 256 mobilenetv4_docseg_320.onnx uvdoc_crease_65x45.onnx > core-cv-models.sha256
        fi
      )
    fi
  done
}

# Older builds copied bare runtime dylibs into Frameworks/ after Xcode finished, and Xcode never
# removes them. A bundle that still holds one would ship a library that no audit reads.
assert_ios_frameworks_only_onnxruntime() {
  local app_dir extra
  for app_dir in "$@"; do
    [ -d "$app_dir/Frameworks" ] || continue
    extra="$(find "$app_dir/Frameworks" -mindepth 1 -maxdepth 1 ! -name onnxruntime.framework)"
    if [ -n "$extra" ]; then
      echo "FAIL: an app bundle may only hold onnxruntime.framework in Frameworks/. Delete the stale build directory ${app_dir%%/Build/Products/*} and rebuild. Found:" >&2
      echo "$extra" >&2
      exit 1
    fi
  done
}

# Xcode embeds the framework that `m-ios` assembles, and its copy phase names no cause when the
# framework is absent.
assert_ios_onnxruntime_framework_built() {
  if [ ! -f "$REPO_ROOT/.direnv/cache/mobile-runtimes/ios/onnxruntime.framework/onnxruntime" ]; then
    echo "FAIL: onnxruntime.framework is not built; run m-ios first" >&2
    exit 1
  fi
}

assert_android_so_aligned_and_clean() {
  local so="$1"
  local label="${2:-$so}"
  local readelf_bin="${3:-llvm-readelf}"
  local load_cnt align_cnt
  test -f "$so"
  load_cnt="$("$readelf_bin" -l "$so" | grep -c '^[[:space:]]*LOAD')"
  align_cnt="$("$readelf_bin" -l "$so" | grep -cE '^[[:space:]]*LOAD.*0x0*(4000|10000)[[:space:]]*$')"
  if [ "$load_cnt" -eq 0 ] || [ "$load_cnt" -ne "$align_cnt" ]; then
    echo "FAIL: $label has LOAD segments not aligned to 0x4000 ($align_cnt/$load_cnt)" >&2
    "$readelf_bin" -l "$so" >&2
    exit 1
  fi
  if "$readelf_bin" -d "$so" | grep -qE "libcrypto|libssl"; then
    echo "FAIL: forbidden OpenSSL dependency in $label" >&2
    exit 1
  fi
  echo "$label: $align_cnt/$load_cnt LOAD segments aligned 0x4000"
}

assert_android_ffi_jni_exports() {
  local so="$1"
  local readelf_bin="${2:-llvm-readelf}"
  local dyn_syms jni_sym
  dyn_syms="$("$readelf_bin" --dyn-syms "$so")"
  for jni_sym in \
    Java_com_sealambda_macrodoc_NativeFrameBridge_createEngine \
    Java_com_sealambda_macrodoc_NativeFrameBridge_pushImuSample \
    Java_com_sealambda_macrodoc_NativeFrameBridge_analyzeViewfinderHardwareBuffer \
    Java_com_sealambda_macrodoc_NativeFrameBridge_submitStillHardwareBuffer \
    Java_com_sealambda_macrodoc_NativeFrameBridge_clearBatch \
    Java_com_sealambda_macrodoc_NativeFrameBridge_redewarpPage \
    Java_com_sealambda_macrodoc_NativeFrameBridge_exportActiveBatchPdfToFd \
    Java_com_sealambda_macrodoc_NativeFrameBridge_reorderPages \
    Java_com_sealambda_macrodoc_NativeFrameBridge_getPageFlags \
    Java_com_sealambda_macrodoc_NativeFrameBridge_setPageBarcodeHint \
    Java_com_sealambda_macrodoc_NativeFrameBridge_copyPageThumbnailRgba8 \
    Java_com_sealambda_macrodoc_NativeFrameBridge_copyPageCompareRgba8 \
    Java_com_sealambda_macrodoc_NativeFrameBridge_ingestImportedRgba8 \
    Java_com_sealambda_macrodoc_NativeFrameBridge_openVaultPdfMemfd \
    Java_com_sealambda_macrodoc_NativeFrameBridge_streamVaultPdfToFd \
    Java_com_sealambda_macrodoc_NativeFrameBridge_readVaultPagePreviewWebp \
    Java_com_sealambda_macrodoc_NativeFrameBridge_storeVaultPagePreviewRgba8 \
    Java_com_sealambda_macrodoc_NativeFrameBridge_sealImportFdHpke \
    Java_com_sealambda_macrodoc_NativeFrameBridge_notifySystemPressure; do
    if ! printf '%s\n' "$dyn_syms" | grep -q " $jni_sym$"; then
      echo "FAIL: $so missing JNI export $jni_sym" >&2
      exit 1
    fi
  done
}

macrodoc_build_android_sqlcipher() {
  local root="${1:-${REPO_ROOT:-$(pwd)}}"
  local out_dir="$root/target/android-sqlcipher"
  local sqlcipher_src
  mkdir -p "$out_dir/include"
  sqlcipher_src="$(find "${CARGO_HOME:-$HOME/.cargo}/registry/src" -path '*/libsqlite3-sys-0.38.*/sqlcipher' -type d | sort -V | tail -n 1)"
  if [ -z "$sqlcipher_src" ]; then
    echo "FAIL: missing libsqlite3-sys-0.38.*/sqlcipher in CARGO_HOME" >&2
    exit 4
  fi
  cp "$sqlcipher_src/sqlite3.h" "$sqlcipher_src/sqlite3ext.h" "$out_dir/include/"
  "${CC_aarch64_linux_android:?CC_aarch64_linux_android must be set}" -O2 -fPIC -w \
    -ffile-prefix-map="$root=/build/macrodoc" \
    -DSQLITE_HAS_CODEC -DSQLITE_TEMP_STORE=3 \
    -DSQLITE_EXTRA_INIT=sqlcipher_extra_init -DSQLITE_EXTRA_SHUTDOWN=sqlcipher_extra_shutdown \
    -DSQLCIPHER_CRYPTO_CUSTOM=macrodoc_sqlcipher_aws_lc_setup \
    -DSQLITE_ENABLE_FTS5 -DSQLITE_ENABLE_JSON1 -DSQLITE_ENABLE_RTREE \
    -DSQLITE_ENABLE_COLUMN_METADATA -DSQLITE_THREADSAFE=1 -DSQLITE_USE_URI \
    -DHAVE_USLEEP=1 -DHAVE_STDINT_H=1 -DHAVE_LOCALTIME_R \
    -c "$sqlcipher_src/sqlite3.c" -o "$out_dir/sqlite3.o"
  "${AR_aarch64_linux_android:?AR_aarch64_linux_android must be set}" rcsD "$out_dir/libsqlcipher.a" "$out_dir/sqlite3.o"
}

macrodoc_build_android_ffi_so() {
  local root="${1:-${REPO_ROOT:-$(pwd)}}"
  local offline="${2:-1}"
  local readelf_bin="${3:-llvm-readelf}"
  local out_dir="$root/target/android-sqlcipher"
  local so="$root/target/aarch64-linux-android/release/libmacrodoc_ffi.so"
  local cargo_args=(build --locked -p macrodoc-ffi --target aarch64-linux-android --release)
  if [ "$offline" -eq 1 ]; then
    cargo_args+=(--offline)
  fi
  macrodoc_build_android_sqlcipher "$root"
  CARGO_TARGET_AARCH64_LINUX_ANDROID_RUSTFLAGS="--remap-path-prefix=$root=/build/macrodoc --remap-path-prefix=${CARGO_HOME:-$HOME/.cargo}=/cargo -C link-arg=-Wl,--build-id=none -C link-arg=-Wl,-z,max-page-size=16384 -C link-arg=-Wl,-z,common-page-size=16384" \
    SQLCIPHER_STATIC=1 \
    SQLCIPHER_LIB_DIR="$out_dir" \
    SQLCIPHER_INCLUDE_DIR="$out_dir/include" \
    cargo "${cargo_args[@]}"
  assert_android_so_aligned_and_clean "$so" "$so" "$readelf_bin"
  assert_android_ffi_jni_exports "$so" "$readelf_bin"
}

macrodoc_bindgen_uniffi() {
  local root="${1:-${REPO_ROOT:-$(pwd)}}"
  local ext="so"
  if [ "$(uname -s)" = "Darwin" ]; then
    ext="dylib"
  fi
  (
    cd "$root" || exit 1
    cargo build --offline --locked -p macrodoc-ffi
    cargo run --offline --locked -p macrodoc-ffi --features bindgen-cli --bin uniffi-bindgen -- generate \
      --library "target/debug/libmacrodoc_ffi.$ext" --language swift --out-dir target/bindings/swift
    cargo run --offline --locked -p macrodoc-ffi --features bindgen-cli --bin uniffi-bindgen -- generate \
      --library "target/debug/libmacrodoc_ffi.$ext" --language kotlin --out-dir target/bindings/kotlin
  )
}

macrodoc_verify_ios_ffi() {
  local root="${1:-${REPO_ROOT:-$(pwd)}}"
  local ios_clang ios_sdk
  (
    cd "$root" || exit 1
    macrodoc_run_apple env \
      IPHONEOS_DEPLOYMENT_TARGET=27.0 \
      CC_aarch64_apple_ios=/usr/bin/clang \
      CXX_aarch64_apple_ios=/usr/bin/clang++ \
      AR_aarch64_apple_ios=/usr/bin/ar \
      RANLIB_aarch64_apple_ios=/usr/bin/ranlib \
      CARGO_TARGET_AARCH64_APPLE_IOS_LINKER=/usr/bin/clang \
      CARGO_TARGET_AARCH64_APPLE_IOS_RUSTFLAGS="--remap-path-prefix=$root=/build/macrodoc --remap-path-prefix=${CARGO_HOME:-$HOME/.cargo}=/cargo" \
      cargo build --offline --locked -p macrodoc-ffi --target aarch64-apple-ios --release
    ios_clang="$(macrodoc_run_apple /usr/bin/xcrun -sdk iphoneos --find clang)"
    ios_sdk="$(macrodoc_run_apple /usr/bin/xcrun -sdk iphoneos --show-sdk-path)"
    macrodoc_run_apple "$ios_clang" \
      -isysroot "$ios_sdk" \
      -target arm64-apple-ios27.0 \
      -fsyntax-only -std=c11 -Wall -Wextra -Werror \
      crates/macrodoc-ffi/include/macrodoc_frame_ffi.h
  )
}
