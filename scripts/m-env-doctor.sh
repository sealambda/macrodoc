#!/usr/bin/env bash
# SPDX-License-Identifier: MPL-2.0
set -euo pipefail

if [ -z "${MACRODOC_COMMON_LOADED:-}" ]; then
  _m_script_dir="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
  # shellcheck source=scripts/m-common.sh
  source "$_m_script_dir/m-common.sh"
fi
STRICT_HOST=0
while [ "$#" -gt 0 ]; do
  case "$1" in
    --strict-host)
      STRICT_HOST=1
      shift
      ;;
    -h | --help)
      echo "Usage: m-env-doctor [--strict-host]"
      exit 0
      ;;
    *)
      echo "Usage: m-env-doctor [--strict-host]" >&2
      exit 2
      ;;
  esac
done
macrodoc_init_env

echo "=== Macrodoc Hermetic Environment Doctor ==="
echo "REPO_ROOT:          $REPO_ROOT"
echo "rustc:              $(command -v rustc) ($(rustc --version))"
echo "cargo:              $(command -v cargo) ($(cargo --version))"
echo "gradle:             $(command -v gradle)"
echo "java:               $(command -v java)"
echo "JAVA_HOME:          ${JAVA_HOME:-<unset>}"
echo "ANDROID_HOME:       ${ANDROID_HOME:-<unset>}"
echo "ANDROID_NDK_ROOT:   ${ANDROID_NDK_ROOT:-<unset>}"
echo "NDK clang:          ${CC_aarch64_linux_android:-<unset>}"
if [ -z "${CC_aarch64_linux_android:-}" ] || [ ! -x "$CC_aarch64_linux_android" ]; then
  echo "FAIL: NDK clang missing or not executable at ${CC_aarch64_linux_android:-<unset>}" >&2
  exit 1
fi
echo "llvm-readelf:       $(command -v llvm-readelf)"
echo "verapdf:            $(command -v verapdf)"
echo "pdftoppm:           $(command -v pdftoppm)"
echo "diffoscope:         $(command -v diffoscope)"
echo "vale:               $(command -v vale)"
echo "just:               $(command -v just)"
echo "git / git-lfs:      $(command -v git) | $(command -v git-lfs)"
echo "gcloud:             $(command -v gcloud) ($(gcloud version 2> /dev/null | head -n 1))"
echo "ORT_DYLIB_PATH:     ${ORT_DYLIB_PATH:-<unset>}"
echo "TYPST_FONT_PATHS:   $TYPST_FONT_PATHS"
assert_host_runtime_no_openssl

if [ "$(uname -s)" = "Darwin" ]; then
  echo "xcodegen:           $(command -v xcodegen)"
  if [ -x /usr/bin/xcodebuild ]; then
    echo "xcodebuild (host):  $(/usr/bin/xcodebuild -version | tr '\n' ' ')"
  else
    echo "FAIL: /usr/bin/xcodebuild not found" >&2
    exit 1
  fi
  if command -v container > /dev/null 2>&1; then
    echo "container CLI:      $(command -v container) ($(container --version 2>&1 | head -n 1))"
  fi
  if [ -x /opt/homebrew/bin/container ]; then
    echo "container (host):   /opt/homebrew/bin/container ($(/opt/homebrew/bin/container --version 2>&1 | head -n 1))"
  fi
fi

assert_under_direnv() {
  local var_name="$1"
  local var_val="$2"
  local direnv_dir="${3:-$REPO_ROOT/.direnv}"
  case "$var_val" in
    "$direnv_dir"/* | "$direnv_dir")
      echo "CACHE OK  $var_name=$var_val"
      ;;
    *)
      echo "FAIL: $var_name=$var_val escapes $direnv_dir/" >&2
      exit 1
      ;;
  esac
}

assert_under_direnv "CARGO_HOME" "$CARGO_HOME" "$(macrodoc_default_cargo_home "$REPO_ROOT")"
assert_under_direnv "GRADLE_USER_HOME" "$GRADLE_USER_HOME"
assert_under_direnv "ANDROID_USER_HOME" "$ANDROID_USER_HOME"
assert_under_direnv "XDG_CACHE_HOME" "$XDG_CACHE_HOME"
assert_under_direnv "RUFF_CACHE_DIR" "$RUFF_CACHE_DIR"
assert_under_direnv "UV_PROJECT_ENVIRONMENT" "$UV_PROJECT_ENVIRONMENT"
assert_under_direnv "BLENDER_USER_CONFIG" "$BLENDER_USER_CONFIG"
assert_under_direnv "BLENDER_USER_SCRIPTS" "$BLENDER_USER_SCRIPTS"
assert_under_direnv "BLENDER_USER_DATAFILES" "$BLENDER_USER_DATAFILES"
assert_under_direnv "BLENDER_USER_EXTENSIONS" "$BLENDER_USER_EXTENSIONS"
assert_under_direnv "BLENDER_USER_RESOURCES" "$BLENDER_USER_RESOURCES"
assert_under_direnv "CLOUDSDK_CONFIG" "$CLOUDSDK_CONFIG"

if [ -e "$REPO_ROOT/.ruff_cache" ]; then
  echo "FAIL: stray repo-root cache detected at $REPO_ROOT/.ruff_cache (must stay under \$REPO_ROOT/.direnv/cache/ruff)" >&2
  exit 1
fi
if [ -e "$REPO_ROOT/.venv" ]; then
  echo "FAIL: stray repo-root virtualenv detected at $REPO_ROOT/.venv (must stay under \$REPO_ROOT/.direnv/ml-venv)" >&2
  exit 1
fi
if [ -e "$REPO_ROOT/.pytest_cache" ]; then
  echo "FAIL: stray repo-root pytest cache detected at $REPO_ROOT/.pytest_cache" >&2
  exit 1
fi

REAL_HOME="${HOME:-}"
host_present=()
if [ -e "/Applications/Blender.app" ]; then
  host_present+=("/Applications/Blender.app")
fi
if [ -n "$REAL_HOME" ]; then
  for p in \
    "$REAL_HOME/Library/Android" \
    "$REAL_HOME/.gradle" \
    "$REAL_HOME/Library/Application Support/Blender" \
    "$REAL_HOME/Library/Caches/Blender" \
    "$REAL_HOME/.config/colab-cli"; do
    if [ -e "$p" ]; then
      host_present+=("$p")
    fi
  done
fi
if [ "${#host_present[@]}" -gt 0 ]; then
  if [ "$STRICT_HOST" -eq 1 ]; then
    echo "FAIL: host paths exist under --strict-host: ${host_present[*]}" >&2
    exit 1
  fi
  echo "HOST NOTE: pre-existing host tool paths detected (ignored; Macrodoc keeps all caches under .direnv/): ${host_present[*]}"
else
  echo "HOST CLEAN (zero host Android/Gradle/Blender/Colab tool paths present)"
fi

echo "m-env-doctor PASSED"
