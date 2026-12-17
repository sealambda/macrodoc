#!/usr/bin/env bash
# SPDX-License-Identifier: MPL-2.0
# Hermetic, OpenSSL-free cross-compilation of mobile ML C-ABI runtime (`libonnxruntime`)
# for Google Pixel Android 17 (API 37, arm64-v8a, 16 KB ELF alignment) and flagship iOS 27 (arm64).
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
ROOT_DIR="$(cd "${SCRIPT_DIR}/../.." && pwd)"

TARGET=""
while [[ $# -gt 0 ]]; do
  case "$1" in
    --target)
      TARGET="${2:?missing target (android|ios)}"
      shift 2
      ;;
    --with-ort)
      shift
      ;;
    *)
      echo "Usage: $0 --target <android|ios> [--with-ort]" >&2
      exit 2
      ;;
  esac
done

if [[ -z "${TARGET}" || ("${TARGET}" != "android" && "${TARGET}" != "ios") ]]; then
  echo "ERROR: --target must be 'android' or 'ios'" >&2
  exit 2
fi

export SOURCE_DATE_EPOCH="${SOURCE_DATE_EPOCH:-1765411200}"
export TZ=UTC
export LC_ALL=C

ORT_SRC="${MACRODOC_ORT_SRC:-}"
if [[ -z "${ORT_SRC}" || ! -d "${ORT_SRC}" ]]; then
  echo "ERROR: MACRODOC_ORT_SRC is unset or missing (run inside nix develop)" >&2
  exit 3
fi

OUT_BASE="${ROOT_DIR}/.direnv/cache/mobile-runtimes/${TARGET}"
STAMP_FILE="${OUT_BASE}/.stamp"
ORT_STAMP="$(basename "${ORT_SRC}")"
mkdir -p "${OUT_BASE}"

run_host() {
  if [[ "$(uname -s)" == "Darwin" ]]; then
    run_apple "$@"
  else
    "$@"
  fi
}

build_host_protoc() {
  local MIRROR_DIR="$1"
  local PROTOC_DIR="${ROOT_DIR}/.direnv/cache/mobile-runtimes/host-protoc"
  local PROTOC_BIN="${PROTOC_DIR}/bin/protoc"
  local PROTOC_STAMP="${PROTOC_DIR}/.stamp"
  if [[ -f "${PROTOC_STAMP}" && "$(cat "${PROTOC_STAMP}")" == "protobuf-v21.12" && -x "${PROTOC_BIN}" ]]; then
    echo "${PROTOC_BIN}"
    return 0
  fi
  local SRC_ZIP="${MIRROR_DIR}/protobuf-v21.12.zip"
  if [[ ! -f "${SRC_ZIP}" ]]; then
    echo "ERROR: missing verified protobuf-v21.12.zip in ${MIRROR_DIR}" >&2
    exit 4
  fi
  local TMP_UNZIP="${ROOT_DIR}/.direnv/cache/mobile-runtimes/build-host-protoc-src"
  local TMP_BLD="${ROOT_DIR}/.direnv/cache/mobile-runtimes/build-host-protoc"
  rm -rf "${TMP_UNZIP}" "${TMP_BLD}" "${PROTOC_DIR}"
  mkdir -p "${TMP_UNZIP}" "${TMP_BLD}" "${PROTOC_DIR}/bin"
  unzip -q "${SRC_ZIP}" -d "${TMP_UNZIP}"
  local PROTO_SRC
  PROTO_SRC="$(find "${TMP_UNZIP}" -mindepth 1 -maxdepth 1 -type d | head -n 1)"
  run_host cmake -G Ninja -S "${PROTO_SRC}" -B "${TMP_BLD}" \
    -DCMAKE_BUILD_TYPE=Release \
    -Dprotobuf_BUILD_TESTS=OFF \
    -Dprotobuf_BUILD_SHARED_LIBS=OFF >&2
  run_host cmake --build "${TMP_BLD}" --target protoc >&2
  cp -fL "${TMP_BLD}/protoc" "${PROTOC_BIN}"
  chmod 755 "${PROTOC_BIN}"
  echo "protobuf-v21.12" > "${PROTOC_STAMP}"
  echo "${PROTOC_BIN}"
}

ort_common_cmake_args() {
  local MIRROR_DIR="$1"
  local HOST_PROTOC="$2"
  local ABS_MIRROR
  ABS_MIRROR="$(cd "${MIRROR_DIR}" && pwd)"
  printf '%s\n' \
    "-DFETCHCONTENT_UPDATES_DISCONNECTED=ON" \
    "-DFETCHCONTENT_TRY_FIND_PACKAGE_MODE=NEVER" \
    "-Donnxruntime_CMAKE_DEPS_MIRROR_DIR=${ABS_MIRROR}" \
    "-DONNX_CUSTOM_PROTOC_EXECUTABLE=${HOST_PROTOC}" \
    "-DFETCHCONTENT_SOURCE_DIR_ONNX=${MACRODOC_ORT_SRC_ONNX:?missing MACRODOC_ORT_SRC_ONNX}" \
    "-DFETCHCONTENT_SOURCE_DIR_DLPACK=${MACRODOC_ORT_SRC_DLPACK:?missing MACRODOC_ORT_SRC_DLPACK}" \
    "-DFETCHCONTENT_SOURCE_DIR_DATE=${MACRODOC_ORT_SRC_DATE:?missing MACRODOC_ORT_SRC_DATE}" \
    "-DFETCHCONTENT_SOURCE_DIR_MICROSOFT_GSL=${MACRODOC_ORT_SRC_MICROSOFT_GSL:?missing MACRODOC_ORT_SRC_MICROSOFT_GSL}" \
    "-DFETCHCONTENT_SOURCE_DIR_MP11=${MACRODOC_ORT_SRC_MP11:?missing MACRODOC_ORT_SRC_MP11}" \
    "-Donnxruntime_BUILD_SHARED_LIB=ON" \
    "-Donnxruntime_BUILD_UNIT_TESTS=OFF" \
    "-Donnxruntime_ENABLE_PYTHON=OFF" \
    "-Donnxruntime_USE_TELEMETRY=OFF" \
    "-Donnxruntime_USE_FULL_PROTOBUF=OFF" \
    "-Donnxruntime_DISABLE_ML_OPS=ON" \
    "-Donnxruntime_DISABLE_TRAINING_OPS=ON" \
    "-Donnxruntime_USE_XNNPACK=ON"
}

build_android() {
  local NDK_DIR="${ANDROID_NDK_HOME:-${ANDROID_NDK_ROOT:-}}"
  if [[ -z "${NDK_DIR}" || ! -d "${NDK_DIR}" ]]; then
    echo "ERROR: ANDROID_NDK_HOME missing for Android cross-build" >&2
    exit 4
  fi
  local READELF_BIN NDK_BASE STAMP_VAL
  READELF_BIN="$(command -v llvm-readelf)"
  NDK_BASE="$(basename "${NDK_DIR}")"
  STAMP_VAL="ort=${ORT_STAMP};ndk=${NDK_BASE};rpath=origin-v4"

  if [[ -f "${STAMP_FILE}" && "$(cat "${STAMP_FILE}")" == "${STAMP_VAL}" && -f "${OUT_BASE}/libonnxruntime.so" ]]; then
    for so in "${OUT_BASE}"/*.so; do
      local lcnt acnt
      lcnt="$("${READELF_BIN}" -l "${so}" | grep -c '^[[:space:]]*LOAD')"
      acnt="$("${READELF_BIN}" -l "${so}" | grep -cE '^[[:space:]]*LOAD.*0x0*(4000|10000)[[:space:]]*$')"
      if [[ "${lcnt}" -eq 0 || "${lcnt}" -ne "${acnt}" ]]; then
        rm -f "${STAMP_FILE}"
        break
      fi
    done
  fi

  if [[ ! -f "${STAMP_FILE}" || "$(cat "${STAMP_FILE}")" != "${STAMP_VAL}" || ! -f "${OUT_BASE}/libonnxruntime.so" ]]; then
    rm -rf "${OUT_BASE}"/*.so
    mkdir -p "${OUT_BASE}"

    local LINK_FLAGS="-Wl,-z,max-page-size=16384 -Wl,-z,common-page-size=16384 -Wl,--build-id=none -Wl,--hash-style=gnu -Wl,-z,origin -Wl,-rpath,\\\$ORIGIN"
    local MIRROR_DIR="${ROOT_DIR}/.direnv/cache/ort-cmake-deps"
    bash "${SCRIPT_DIR}/fetch-verified-onnxruntime-deps.sh" \
      --mirror "${ROOT_DIR}/.direnv/cache/ort-mirror" \
      --out "${MIRROR_DIR}"
    local HOST_PROTOC
    HOST_PROTOC="$(build_host_protoc "${MIRROR_DIR}")"
    local ORT_BLD="${ROOT_DIR}/.direnv/cache/mobile-runtimes/build-android-ort"
    rm -rf "${ORT_BLD}"
    mkdir -p "${ORT_BLD}"
    local ORT_EXTRA_ARGS=()
    while IFS= read -r line; do
      ORT_EXTRA_ARGS+=("${line}")
    done < <(ort_common_cmake_args "${MIRROR_DIR}" "${HOST_PROTOC}")
    local ORT_CFLAGS="-ffile-prefix-map=${ORT_SRC}=/src/onnxruntime -ffile-prefix-map=${ROOT_DIR}=/build/macrodoc -O2 -DNDEBUG"
    cmake -G Ninja -S "${ORT_SRC}/cmake" -B "${ORT_BLD}" \
      -DCMAKE_TOOLCHAIN_FILE="${NDK_DIR}/build/cmake/android.toolchain.cmake" \
      -DANDROID_ABI=arm64-v8a \
      -DANDROID_PLATFORM=android-37 \
      -DANDROID_STL=c++_static \
      -DCMAKE_BUILD_TYPE=Release \
      "${ORT_EXTRA_ARGS[@]}" \
      -DCMAKE_C_FLAGS="${ORT_CFLAGS}" \
      -DCMAKE_CXX_FLAGS="${ORT_CFLAGS}" \
      -DCMAKE_SHARED_LINKER_FLAGS="${LINK_FLAGS}"
    cmake --build "${ORT_BLD}" --target onnxruntime
    cp -fL "${ORT_BLD}/libonnxruntime.so" "${OUT_BASE}/libonnxruntime.so"

    echo "${STAMP_VAL}" > "${STAMP_FILE}"
  fi

  for so in "${OUT_BASE}"/*.so; do
    test -f "${so}"
    local lcnt acnt
    lcnt="$("${READELF_BIN}" -l "${so}" | grep -c '^[[:space:]]*LOAD')"
    acnt="$("${READELF_BIN}" -l "${so}" | grep -cE '^[[:space:]]*LOAD.*0x0*(4000|10000)[[:space:]]*$')"
    if [[ "${lcnt}" -eq 0 || "${lcnt}" -ne "${acnt}" ]]; then
      echo "FAIL: ${so} missing 0x4000 LOAD segment alignment (${acnt}/${lcnt})" >&2
      "${READELF_BIN}" -l "${so}" >&2
      exit 5
    fi
    if "${READELF_BIN}" -d "${so}" | grep -qE "libssl|libcrypto"; then
      echo "FAIL: forbidden OpenSSL NEEDED entry in ${so}" >&2
      exit 6
    fi
    echo "Android runtime OK: $(basename "${so}") (${acnt}/${lcnt} LOAD 0x4000, 0 OpenSSL)"
  done
}

run_apple() {
  env \
    -u CC -u CXX -u LD -u AR -u NM -u RANLIB -u STRIP -u SDKROOT -u DEVELOPER_DIR \
    -u MACOSX_DEPLOYMENT_TARGET -u ZERO_AR_DATE \
    -u NIX_CC -u NIX_CC_FOR_BUILD -u NIX_BINTOOLS -u NIX_BINTOOLS_FOR_BUILD \
    -u NIX_CFLAGS_COMPILE -u NIX_CFLAGS_COMPILE_FOR_BUILD \
    -u NIX_LDFLAGS -u NIX_LDFLAGS_FOR_BUILD -u NIX_HARDENING_ENABLE \
    -u NIX_CC_WRAPPER_TARGET_BUILD_arm64_apple_darwin \
    -u NIX_BINTOOLS_WRAPPER_TARGET_HOST_arm64_apple_darwin \
    -u NIX_BINTOOLS_WRAPPER_TARGET_BUILD_arm64_apple_darwin \
    "$@"
}

build_ios() {
  if [[ "$(uname -s)" != "Darwin" ]]; then
    echo "ERROR: iOS cross-build requires macOS" >&2
    exit 4
  fi
  local STAMP_VAL="ort=${ORT_STAMP};ios=27.0;rpath=loader"
  if [[ ! -f "${STAMP_FILE}" || "$(cat "${STAMP_FILE}")" != "${STAMP_VAL}" || ! -f "${OUT_BASE}/libonnxruntime.dylib" ]]; then
    rm -rf "${OUT_BASE}"/*.dylib
    mkdir -p "${OUT_BASE}"

    local IOS_SDK IOS_CC IOS_CXX
    IOS_SDK="$(run_apple /usr/bin/xcrun -sdk iphoneos --show-sdk-path)"
    IOS_CC="$(run_apple /usr/bin/xcrun -sdk iphoneos --find clang)"
    IOS_CXX="$(run_apple /usr/bin/xcrun -sdk iphoneos --find clang++)"

    local MIRROR_DIR="${ROOT_DIR}/.direnv/cache/ort-cmake-deps"
    bash "${SCRIPT_DIR}/fetch-verified-onnxruntime-deps.sh" \
      --mirror "${ROOT_DIR}/.direnv/cache/ort-mirror" \
      --out "${MIRROR_DIR}"
    local HOST_PROTOC
    HOST_PROTOC="$(build_host_protoc "${MIRROR_DIR}")"
    local ORT_BLD="${ROOT_DIR}/.direnv/cache/mobile-runtimes/build-ios-ort"
    rm -rf "${ORT_BLD}"
    mkdir -p "${ORT_BLD}"
    local ORT_EXTRA_ARGS=()
    while IFS= read -r line; do
      ORT_EXTRA_ARGS+=("${line}")
    done < <(ort_common_cmake_args "${MIRROR_DIR}" "${HOST_PROTOC}")
    local ORT_IOS_FLAGS="-isysroot ${IOS_SDK} -arch arm64 -miphoneos-version-min=27.0 -ffile-prefix-map=${ORT_SRC}=/src/onnxruntime -O2 -DNDEBUG"
    run_apple cmake -G Ninja -S "${ORT_SRC}/cmake" -B "${ORT_BLD}" \
      -DCMAKE_SYSTEM_NAME=iOS \
      -DCMAKE_OSX_ARCHITECTURES=arm64 \
      -DCMAKE_OSX_DEPLOYMENT_TARGET=27.0 \
      -DCMAKE_OSX_SYSROOT="${IOS_SDK}" \
      -DCMAKE_C_COMPILER="${IOS_CC}" \
      -DCMAKE_CXX_COMPILER="${IOS_CXX}" \
      -DCMAKE_BUILD_TYPE=Release \
      -DCMAKE_INSTALL_NAME_DIR="@rpath" \
      -DCMAKE_BUILD_WITH_INSTALL_NAME_DIR=ON \
      -Donnxruntime_USE_COREML=OFF \
      "${ORT_EXTRA_ARGS[@]}" \
      -DCMAKE_C_FLAGS="${ORT_IOS_FLAGS}" \
      -DCMAKE_CXX_FLAGS="${ORT_IOS_FLAGS}"
    run_apple cmake --build "${ORT_BLD}" --target onnxruntime
    cp -fL "${ORT_BLD}/libonnxruntime.dylib" "${OUT_BASE}/libonnxruntime.dylib"
    chmod 755 "${OUT_BASE}/libonnxruntime.dylib"
    run_apple /usr/bin/install_name_tool -id "@rpath/libonnxruntime.dylib" "${OUT_BASE}/libonnxruntime.dylib"
    run_apple /usr/bin/install_name_tool -add_rpath "@loader_path" "${OUT_BASE}/libonnxruntime.dylib" 2> /dev/null || true

    echo "${STAMP_VAL}" > "${STAMP_FILE}"
  fi

  for dylib in "${OUT_BASE}"/*.dylib; do
    test -f "${dylib}"
    if run_apple /usr/bin/otool -L "${dylib}" | grep -qiE "libssl|libcrypto|CoreSpotlight|PHPhotoLibrary|libsqlite3"; then
      echo "FAIL: forbidden dynamic library in ${dylib}" >&2
      exit 6
    fi
    if run_apple /usr/bin/nm -u "${dylib}" | grep -qE "SSL_CTX|OPENSSL_|CSSearchableIndex|PHPhotoLibrary"; then
      echo "FAIL: forbidden symbol in ${dylib}" >&2
      exit 6
    fi
    echo "iOS runtime OK: $(basename "${dylib}") (0 OpenSSL/CoreSpotlight/PhotoLibrary/sqlite3)"
  done

  # Xcode embeds and signs this bundle. Assemble it outside the stamp so cached dylibs need no ORT rebuild.
  local FRAMEWORK="${OUT_BASE}/onnxruntime.framework"
  local ORT_VERSION
  ORT_VERSION="$(tr -d '[:space:]' < "${ORT_SRC}/VERSION_NUMBER")"
  rm -rf "${FRAMEWORK}"
  mkdir -p "${FRAMEWORK}"
  cp -f "${OUT_BASE}/libonnxruntime.dylib" "${FRAMEWORK}/onnxruntime"
  run_apple /usr/bin/install_name_tool -id "@rpath/onnxruntime.framework/onnxruntime" "${FRAMEWORK}/onnxruntime"
  # The manifest that ONNX Runtime ships for its React Native module. It declares more than this build
  # uses: the dylib imports `stat` and `fstat` (file timestamps), but no UserDefaults or boot-time API.
  install -m 644 "${ORT_SRC}/js/react_native/ios/PrivacyInfo.xcprivacy" "${FRAMEWORK}/PrivacyInfo.xcprivacy"
  cat > "${FRAMEWORK}/Info.plist" << PLIST
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
	<key>CFBundleExecutable</key>
	<string>onnxruntime</string>
	<key>CFBundleIdentifier</key>
	<string>com.sealambda.macrodoc.onnxruntime</string>
	<key>CFBundleInfoDictionaryVersion</key>
	<string>6.0</string>
	<key>CFBundleName</key>
	<string>onnxruntime</string>
	<key>CFBundlePackageType</key>
	<string>FMWK</string>
	<key>CFBundleShortVersionString</key>
	<string>${ORT_VERSION}</string>
	<key>CFBundleSupportedPlatforms</key>
	<array>
		<string>iPhoneOS</string>
	</array>
	<key>CFBundleVersion</key>
	<string>${ORT_VERSION}</string>
	<key>MinimumOSVersion</key>
	<string>27.0</string>
</dict>
</plist>
PLIST
  echo "iOS framework OK: ${FRAMEWORK} (${ORT_VERSION})"
}

case "${TARGET}" in
  android) build_android ;;
  ios) build_ios ;;
esac
