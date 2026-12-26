#!/usr/bin/env bash
# SPDX-License-Identifier: MPL-2.0
# Reproducible air-gapped Android 17 (API 37, arm64-v8a, 16 KB ELF page) build script.
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
ROOT_DIR="$(cd "${SCRIPT_DIR}/../.." && pwd)"

OFFLINE=0

while [[ $# -gt 0 ]]; do
  case "$1" in
    --offline)
      OFFLINE=1
      shift
      ;;
    *)
      echo "Usage: $0 [--offline]" >&2
      exit 2
      ;;
  esac
done

export SOURCE_DATE_EPOCH="${SOURCE_DATE_EPOCH:-$(git -C "${ROOT_DIR}" log -1 --format=%ct 2> /dev/null || echo 1765411200)}"
export TZ=UTC
export LC_ALL=C

# Resolve NDK toolchain paths (F-Droid NDK r30 LTS or Nix devShell NDK)
NDK_DIR="${ANDROID_NDK_HOME:-${ANDROID_NDK_ROOT:-}}"
if [[ -z "${NDK_DIR}" && -n "${ANDROID_HOME:-}" ]]; then
  NDK_VERSION="$(sed -nE 's/^ *ndkVersion = "([0-9.]+)"$/\1/p' "${ROOT_DIR}/apps/android/app/build.gradle.kts")"
  NDK_DIR="${ANDROID_HOME}/ndk/${NDK_VERSION}"
fi
if [[ -z "${NDK_DIR}" || ! -d "${NDK_DIR}" ]]; then
  echo "ERROR: ANDROID_NDK_HOME / NDK r30 not found" >&2
  exit 3
fi

PREBUILT_TAG="$(basename "$(find "${NDK_DIR}/toolchains/llvm/prebuilt" -mindepth 1 -maxdepth 1 -type d | head -n 1)")"
TOOLCHAIN_BIN="${NDK_DIR}/toolchains/llvm/prebuilt/${PREBUILT_TAG}/bin"

export CC_aarch64_linux_android="${CC_aarch64_linux_android:-${TOOLCHAIN_BIN}/aarch64-linux-android37-clang}"
export AR_aarch64_linux_android="${AR_aarch64_linux_android:-${TOOLCHAIN_BIN}/llvm-ar}"
export CARGO_TARGET_AARCH64_LINUX_ANDROID_LINKER="${CARGO_TARGET_AARCH64_LINUX_ANDROID_LINKER:-${CC_aarch64_linux_android}}"

# 1-3. Build static SQLCipher, 16 KB ELF libmacrodoc_ffi.so (direct Rust JNI), and audit exports
# shellcheck source=scripts/m-common.sh
source "${ROOT_DIR}/scripts/m-common.sh"
READELF_BIN="$(command -v llvm-readelf || echo "${TOOLCHAIN_BIN}/llvm-readelf")"
FFI_SO="${ROOT_DIR}/target/aarch64-linux-android/release/libmacrodoc_ffi.so"
macrodoc_build_android_ffi_so "${ROOT_DIR}" "${OFFLINE}" "${READELF_BIN}"

# Build open-source OpenSSL-free libonnxruntime for arm64-v8a (0x4000 aligned)
bash "${SCRIPT_DIR}/build-mobile-ml-runtimes.sh" --target android --with-ort

# Stage libmacrodoc_ffi.so (with direct Rust JNI) + mobile ML runtimes for Gradle packaging
STAGE_LIBS="${ROOT_DIR}/target/android-jni-libs/arm64-v8a"
rm -rf "${STAGE_LIBS}"
mkdir -p "${STAGE_LIBS}"
cp -f "${FFI_SO}" "${STAGE_LIBS}/"
cp -f "${ROOT_DIR}/.direnv/cache/mobile-runtimes/android/"*.so "${STAGE_LIBS}/"

# 5. Invoke Gradle offline release build (sdkDownload disabled)
cd "${ROOT_DIR}/apps/android"
GRADLE_CMD=""
if [[ -x "./gradlew" ]]; then
  GRADLE_CMD="./gradlew"
elif command -v gradle > /dev/null 2>&1; then
  GRADLE_CMD="gradle"
else
  echo "ERROR: neither ./gradlew nor gradle is present in PATH" >&2
  exit 6
fi

GRADLE_FLAGS=(assembleRelease --no-daemon -Dorg.gradle.project.android.builder.sdkDownload=false)
if [[ "${OFFLINE}" -eq 1 ]]; then
  GRADLE_FLAGS+=(--offline)
fi

"${GRADLE_CMD}" "${GRADLE_FLAGS[@]}"
