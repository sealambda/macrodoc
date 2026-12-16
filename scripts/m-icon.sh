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

ICON_SWIFT_DIR="$REPO_ROOT/scripts/icon"
ICON_ASSETS_DIR="$REPO_ROOT/.direnv/datasets/cc0-assets/icon-assets"
ICON_CACHE_DIR="$REPO_ROOT/.direnv/cache/icon"
ICON_OUT_DEFAULT="$ICON_CACHE_DIR/out"
APP_ICON_DEST="$REPO_ROOT/apps/ios/MacrodocApp/Assets.xcassets/AppIcon.appiconset/AppIcon.png"
SRGB_ICC="/System/Library/ColorSync/Profiles/sRGB Profile.icc"

usage() {
  echo "Usage: m-icon {fetch|render|audit|install} [args...]" >&2
}

SUBCMD="${1:-}"
if [ -z "$SUBCMD" ]; then
  usage
  exit 2
fi
shift

require_darwin() {
  if [ "$(uname -s)" != "Darwin" ]; then
    echo "FAIL: m-icon $SUBCMD requires macOS (Xcode Swift, sips, and Cycles Metal)" >&2
    exit 1
  fi
}

resolve_ffmpeg() {
  local cand
  if [ -n "${MACRODOC_FFMPEG_BIN:-}" ] && [ -x "$MACRODOC_FFMPEG_BIN" ]; then
    echo "$MACRODOC_FFMPEG_BIN"
    return 0
  fi
  if command -v ffmpeg > /dev/null 2>&1; then
    command -v ffmpeg
    return 0
  fi
  for cand in /run/current-system/sw/bin/ffmpeg /opt/homebrew/bin/ffmpeg /usr/local/bin/ffmpeg; do
    if [ -x "$cand" ]; then
      echo "$cand"
      return 0
    fi
  done
  return 1
}

run_isolated_swift() {
  local swift_cache="$ICON_CACHE_DIR/swift-module-cache"
  local clang_cache="$ICON_CACHE_DIR/clang-module-cache"
  local tmp_dir="$ICON_CACHE_DIR/tmp"
  mkdir -p "$swift_cache" "$clang_cache" "$tmp_dir"
  macrodoc_run_apple env \
    TMPDIR="$tmp_dir" \
    CLANG_MODULE_CACHE_PATH="$clang_cache" \
    SWIFT_MODULECACHE_PATH="$swift_cache" \
    /usr/bin/swift -module-cache-path "$swift_cache" "$@"
}

assert_srgb_opaque_1024() {
  local png="$1"
  if [ ! -f "$png" ]; then
    echo "FAIL: icon PNG not found: $png" >&2
    exit 1
  fi
  local meta
  meta="$(macrodoc_run_apple /usr/bin/sips -g pixelWidth -g pixelHeight -g samplesPerPixel -g bitsPerSample -g hasAlpha -g space -g profile "$png")"
  macrodoc_nix_py qa icon-meta "$png" "$meta"
}

do_fetch() {
  macrodoc_nix_py icon fetch --assets-dir "$ICON_ASSETS_DIR" "$@"
}

do_render() {
  require_darwin
  local samples=512
  local res=2048
  local out_dir="$ICON_OUT_DEFAULT"
  while [ "$#" -gt 0 ]; do
    case "$1" in
      --samples)
        samples="${2:?missing value for --samples}"
        shift 2
        ;;
      --res)
        res="${2:?missing value for --res}"
        shift 2
        ;;
      --out-dir)
        out_dir="${2:?missing value for --out-dir}"
        shift 2
        ;;
      *)
        echo "Usage: m-icon render [--samples N] [--res N] [--out-dir DIR]" >&2
        exit 2
        ;;
    esac
  done

  local ffmpeg_bin
  ffmpeg_bin="$(resolve_ffmpeg)" || {
    echo "FAIL: ffmpeg not found on PATH (set MACRODOC_FFMPEG_BIN or install ffmpeg)" >&2
    exit 1
  }
  if [ ! -f "$SRGB_ICC" ]; then
    echo "FAIL: macOS sRGB ICC profile missing at $SRGB_ICC" >&2
    exit 1
  fi

  macrodoc_nix_py icon fetch --assets-dir "$ICON_ASSETS_DIR" --verify-only

  mkdir -p "$out_dir"
  local crt_tex="$out_dir/crt_phosphor_2048.png"
  local master_2048="$out_dir/k1_master_${res}.png"
  local master_1024="$out_dir/k1_master_1024.png"

  echo "=== [1/4] Generate 4:3 2048x2048 CRT phosphor texture ==="
  run_isolated_swift "$ICON_SWIFT_DIR/make_crt_texture.swift" "$crt_tex"

  echo "=== [2/4] Render Cycles Metal 4K PBR master (${res}x${res}, ${samples} samples) ==="
  macrodoc_nix_py icon render "$crt_tex" "$ICON_ASSETS_DIR" "$master_2048" "$samples" "$res"

  echo "=== [3/4] Lanczos downsample (${res} -> 1024, rgb24) ==="
  "$ffmpeg_bin" -hide_banner -loglevel error -y \
    -i "$master_2048" \
    -vf "scale=1024:1024:flags=lanczos" \
    -pix_fmt rgb24 \
    "$master_1024"

  echo "=== [4/4] Embed sRGB IEC61966-2.1 ICC profile & verify ==="
  macrodoc_run_apple /usr/bin/sips --matchTo "$SRGB_ICC" "$master_1024" > /dev/null
  assert_srgb_opaque_1024 "$master_1024"
  shasum -a 256 "$master_1024"
}

do_audit() {
  require_darwin
  local icon_path="$APP_ICON_DEST"
  local master_path=""
  local before_path=""
  local out_dir="$ICON_OUT_DEFAULT/audit"
  while [ "$#" -gt 0 ]; do
    case "$1" in
      --icon)
        icon_path="${2:?missing value for --icon}"
        shift 2
        ;;
      --master)
        master_path="${2:?missing value for --master}"
        shift 2
        ;;
      --before)
        before_path="${2:?missing value for --before}"
        shift 2
        ;;
      --out-dir)
        out_dir="${2:?missing value for --out-dir}"
        shift 2
        ;;
      *)
        echo "Usage: m-icon audit [--icon PATH] [--master PATH] [--before PATH] [--out-dir DIR]" >&2
        exit 2
        ;;
    esac
  done

  mkdir -p "$out_dir"
  assert_srgb_opaque_1024 "$icon_path"

  local stress_out="$out_dir/wcag_stress_sheet.png"
  if [ -n "$before_path" ]; then
    run_isolated_swift "$ICON_SWIFT_DIR/wcag_full_stress_audit.swift" "$before_path" "$icon_path" "$stress_out"
  else
    run_isolated_swift "$ICON_SWIFT_DIR/wcag_full_stress_audit.swift" "$icon_path" "$stress_out"
  fi

  local crop_src="${master_path:-$icon_path}"
  run_isolated_swift "$ICON_SWIFT_DIR/make_micro_crops.swift" "$crop_src" "$out_dir/micro_crops_400pct.png"

  local manifest_json="$out_dir/ios_mockup_manifest.json"
  macrodoc_nix_py qa icon-manifest "$icon_path" "$manifest_json"
  run_isolated_swift "$ICON_SWIFT_DIR/render_ios_keycap_mockups.swift" "$manifest_json" "$out_dir"
  echo "m-icon audit PASSED ($out_dir)"
}

do_install() {
  require_darwin
  local src_path="$ICON_OUT_DEFAULT/k1_master_1024.png"
  while [ "$#" -gt 0 ]; do
    case "$1" in
      --from)
        src_path="${2:?missing value for --from}"
        shift 2
        ;;
      *)
        echo "Usage: m-icon install [--from PATH]" >&2
        exit 2
        ;;
    esac
  done

  assert_srgb_opaque_1024 "$src_path"
  run_isolated_swift "$ICON_SWIFT_DIR/wcag_full_stress_audit.swift" "$src_path"
  cp -f "$src_path" "$APP_ICON_DEST"
  assert_srgb_opaque_1024 "$APP_ICON_DEST"
  shasum -a 256 "$APP_ICON_DEST"
  echo "Installed validated AppIcon to $APP_ICON_DEST"
}

case "$SUBCMD" in
  fetch) do_fetch "$@" ;;
  render) do_render "$@" ;;
  audit) do_audit "$@" ;;
  install) do_install "$@" ;;
  *)
    usage
    exit 2
    ;;
esac
