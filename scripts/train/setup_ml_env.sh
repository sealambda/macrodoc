#!/usr/bin/env bash
# SPDX-License-Identifier: MPL-2.0
# Hermetic M5 Pro Blender Cycles Metal + PyTorch MPS setup under $REPO_ROOT/.direnv/.
set -euo pipefail

REPO_ROOT="$(git rev-parse --show-toplevel 2> /dev/null || pwd)"
cd "$REPO_ROOT"

FORCE=0
while [ "$#" -gt 0 ]; do
  case "$1" in
    --force)
      FORCE=1; shift
      ;;
    -h | --help)
      echo "Usage: setup_ml_env.sh [--force]"
      exit 0
      ;;
    *)
      echo "ERROR: unknown option '$1'" >&2
      exit 2
      ;;
  esac
done

export BLENDER_USER_CONFIG="$REPO_ROOT/.direnv/cache/blender/config"
export BLENDER_USER_SCRIPTS="$REPO_ROOT/.direnv/cache/blender/scripts"
export BLENDER_USER_DATAFILES="$REPO_ROOT/.direnv/cache/blender/datafiles"
export BLENDER_USER_EXTENSIONS="$REPO_ROOT/.direnv/cache/blender/extensions"
export BLENDER_USER_RESOURCES="$REPO_ROOT/.direnv/cache/blender/resources"
export TMPDIR="$REPO_ROOT/.direnv/cache/blender/tmp"
export UV_CACHE_DIR="$REPO_ROOT/.direnv/cache/uv"
export UV_PROJECT_ENVIRONMENT="$REPO_ROOT/.direnv/ml-venv"
export PIP_CACHE_DIR="$REPO_ROOT/.direnv/cache/pip"

mkdir -p \
  "$BLENDER_USER_CONFIG" \
  "$BLENDER_USER_SCRIPTS" \
  "$BLENDER_USER_DATAFILES" \
  "$BLENDER_USER_EXTENSIONS" \
  "$BLENDER_USER_RESOURCES" \
  "$TMPDIR" \
  "$UV_CACHE_DIR" \
  "$PIP_CACHE_DIR" \
  "$REPO_ROOT/.direnv/tools/blender"

HOST_PATHS=(
  "/Applications/Blender.app"
  "$HOME/Library/Application Support/Blender"
  "$HOME/Library/Caches/Blender"
)

snapshot_host_state() {
  local p
  for p in "${HOST_PATHS[@]}"; do
    if [ -e "$p" ]; then
      stat -c '%n|%Y|%s' "$p" 2> /dev/null || /usr/bin/stat -f '%N|%m|%z' "$p"
    else
      printf '%s|ABSENT\n' "$p"
    fi
  done
}

HOST_STATE_BEFORE="$(snapshot_host_state)"

assert_host_untouched() {
  local after
  after="$(snapshot_host_state)"
  if [ "$after" != "$HOST_STATE_BEFORE" ]; then
    echo "FAIL: host Blender paths were modified!" >&2
    diff -u <(printf '%s\n' "$HOST_STATE_BEFORE") <(printf '%s\n' "$after") || true
    exit 1
  fi
}

# renovate: datasource=custom.endoflife-lts depName=blender versioning=semver
BLENDER_VERSION="4.5.17"
BLENDER_DMG_NAME="blender-${BLENDER_VERSION}-macos-arm64.dmg"
BLENDER_DMG_URL="https://download.blender.org/release/Blender${BLENDER_VERSION%.*}/${BLENDER_DMG_NAME}"
BLENDER_DMG_SHA256="42e93c32d8c7a2eff057139de332fbab029ba21d08163b14269e7c342163e406"

DMG_PATH="$REPO_ROOT/.direnv/cache/blender/${BLENDER_DMG_NAME}"
BLENDER_APP_DIR="$REPO_ROOT/.direnv/tools/blender/Blender.app"
BLENDER_BIN="${MACRODOC_BLENDER_BIN:-$BLENDER_APP_DIR/Contents/MacOS/Blender}"
BLENDER_STAMP="$REPO_ROOT/.direnv/tools/blender/.blender-version.sha256"

if [ -n "${MACRODOC_BLENDER_BIN:-}" ] && { [ ! -f "$BLENDER_BIN" ] || [ ! -x "$BLENDER_BIN" ]; }; then
  echo "FAIL: MACRODOC_BLENDER_BIN is not an executable file: $BLENDER_BIN" >&2
  exit 1
fi

MOUNT_DIR=""
cleanup() {
  if [ -n "$MOUNT_DIR" ] && [ -d "$MOUNT_DIR" ]; then
    hdiutil detach "$MOUNT_DIR" -force > /dev/null 2>&1 || true
    rmdir "$MOUNT_DIR" > /dev/null 2>&1 || true
  fi
}
trap cleanup EXIT

sha256_file() {
  if command -v shasum > /dev/null 2>&1; then
    shasum -a 256 "$1" | awk '{print $1}'
  else
    sha256sum "$1" | awk '{print $1}'
  fi
}

OS_NAME="$(uname -s)"
ARCH_NAME="$(uname -m)"

if [ "$OS_NAME" = "Darwin" ]; then
  if [ "$ARCH_NAME" != "arm64" ]; then
    echo "FAIL: macOS setup requires arm64 (Apple Silicon), got $ARCH_NAME" >&2
    exit 1
  fi

  if [ -n "${MACRODOC_BLENDER_BIN:-}" ]; then
    echo "Using Blender from MACRODOC_BLENDER_BIN: ${BLENDER_BIN}"
  elif [ "$FORCE" -eq 1 ] || [ ! -x "$BLENDER_BIN" ] || [ ! -f "$BLENDER_STAMP" ] \
    || [ "$(cat "$BLENDER_STAMP" 2> /dev/null || true)" != "${BLENDER_VERSION}:${BLENDER_DMG_SHA256}" ]; then
    if [ "$FORCE" -eq 1 ] || [ ! -f "$DMG_PATH" ] || [ "$(sha256_file "$DMG_PATH")" != "$BLENDER_DMG_SHA256" ]; then
      echo "Downloading pinned Blender ${BLENDER_VERSION} macOS arm64 DMG (set MACRODOC_BLENDER_BIN to use an installed one)..."
      TMP_DMG="${DMG_PATH}.part.$$"
      rm -f "$TMP_DMG"
      curl -fL --retry 3 --retry-delay 2 -o "$TMP_DMG" "$BLENDER_DMG_URL"
      ACTUAL_SHA="$(sha256_file "$TMP_DMG")"
      if [ "$ACTUAL_SHA" != "$BLENDER_DMG_SHA256" ]; then
        rm -f "$TMP_DMG"
        echo "FAIL: SHA-256 mismatch for ${BLENDER_DMG_NAME}: expected ${BLENDER_DMG_SHA256}, got ${ACTUAL_SHA}" >&2
        exit 1
      fi
      mv -f "$TMP_DMG" "$DMG_PATH"
      echo "Verified ${BLENDER_DMG_NAME} (${ACTUAL_SHA})"
    else
      echo "Using cached Blender DMG (${BLENDER_DMG_SHA256})"
    fi

    MOUNT_DIR="$(mktemp -d "$TMPDIR/blender_mnt.XXXXXX")"
    echo "Mounting ${BLENDER_DMG_NAME} read-only at ${MOUNT_DIR}..."
    hdiutil attach -nobrowse -readonly -mountpoint "$MOUNT_DIR" "$DMG_PATH" > /dev/null
    if [ ! -d "$MOUNT_DIR/Blender.app" ]; then
      echo "FAIL: Blender.app not found inside ${BLENDER_DMG_NAME}" >&2
      exit 1
    fi
    rm -rf "$BLENDER_APP_DIR"
    ditto "$MOUNT_DIR/Blender.app" "$BLENDER_APP_DIR"
    hdiutil detach "$MOUNT_DIR" > /dev/null
    rmdir "$MOUNT_DIR"
    MOUNT_DIR=""
    printf '%s:%s\n' "$BLENDER_VERSION" "$BLENDER_DMG_SHA256" > "$BLENDER_STAMP"
  else
    echo "Blender ${BLENDER_VERSION} already unpacked and verified at ${BLENDER_APP_DIR}"
  fi

  echo "Verifying Cycles Metal GPU compute device under --background --factory-startup..."
  "$BLENDER_BIN" --background --factory-startup --python-expr "
import bpy
prefs = bpy.context.preferences.addons['cycles'].preferences
prefs.compute_device_type = 'METAL'
prefs.get_devices()
metal_devs = [d for d in prefs.devices if d.type == 'METAL']
if not metal_devs:
    raise SystemExit('FAIL: no Cycles METAL device found')
for d in metal_devs:
    d.use = True
    print(f'Cycles Metal device active: {d.name} (type={d.type}, use={d.use})')
scene = bpy.context.scene
scene.render.engine = 'CYCLES'
scene.cycles.device = 'GPU'
print(f'Blender {bpy.app.version_string} Cycles device={scene.cycles.device}')
"
else
  BLENDER_BIN="${MACRODOC_BLENDER_BIN:-$(command -v blender || true)}"
  if [ -z "$BLENDER_BIN" ]; then
    echo "FAIL: blender not found on Linux PATH" >&2
    exit 1
  fi
  "$BLENDER_BIN" --background --factory-startup --version
fi

VENV_DIR="$REPO_ROOT/.direnv/ml-venv"
VENV_PY="$VENV_DIR/bin/python"

echo "Syncing hermetic PyTorch MPS environment at ${VENV_DIR} from uv.lock..."
BASE_PY="$(command -v python3)"
UV_PROJECT_ENVIRONMENT="$VENV_DIR" uv sync --locked --extra ml --no-dev --python "$BASE_PY" --no-install-project
uv pip install --python "$VENV_PY" --no-build-isolation --no-deps -e "$REPO_ROOT"

# The dev shell sets PYTHONPATH to the Nix packages, which would hide the packages of the venv.
env -u PYTHONPATH "$VENV_PY" - << 'PY'
import platform
import numpy as np
import onnx
import onnxruntime as ort
import onnxscript
import PIL
import scipy
import torch
import yaml

print(
    f"ML venv ready: python={platform.python_version()} torch={torch.__version__} "
    f"onnx={onnx.__version__} ort={ort.__version__} onnxscript={onnxscript.__version__} "
    f"scipy={scipy.__version__} numpy={np.__version__}"
)
if platform.system() == "Darwin":
    mps_avail = torch.backends.mps.is_available()
    mps_built = torch.backends.mps.is_built()
    print(f"torch.backends.mps.is_available() == {mps_avail} (built={mps_built})")
    if not mps_avail:
        raise SystemExit("FAIL: PyTorch MPS is not available on Apple Silicon")
    x = torch.ones((2, 2), device="mps")
    assert float((x + 1.0).sum().cpu()) == 8.0
PY

assert_host_untouched
echo "Host Blender paths confirmed untouched: /Applications/Blender.app, ~/Library/Application Support/Blender, ~/Library/Caches/Blender"
echo "setup_ml_env PASSED"
