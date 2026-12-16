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

DRY_RUN=0
VARIANT="both"
DEVICE_ID="${IOS_DEVICE:-}"
PACKS_DIR="${MACRODOC_PACKS_DIR:-$REPO_ROOT/.direnv/models/packs}"
BUNDLE_PREFIX="${IOS_BUNDLE_PREFIX:-com.sealambda.macrodoc}"
TEAM_ID="${DEVELOPMENT_TEAM:-}"
CONFIGURATION="Release"

usage() {
  cat << 'EOF'
Usage: m-ios-deploy <build|install|stage-packs> [options]

Subcommands:
  build         Build signed Macrodoc-Full and 1-App-ID Macrodoc-Sideload (.app)
  install       Install built app(s) onto attached iPhone via xcrun devicectl
  stage-packs   Push .tar.zst, .manifest.json, and pack-verifying.pub to Documents/PackStaging/
                (into Macrodoc-Full unless --variant sideload)

Options:
  --variant <full|sideload|both>   Target variant (default: both)
  --device <udid-or-name>          Target iOS device for devicectl (or IOS_DEVICE env)
  --packs-dir <dir>                Signed packs directory (default: .direnv/models/packs)
  --configuration <Release|Debug>  Xcode configuration (default: Release)
  --dry-run                        Print and validate commands without running xcodebuild/devicectl
  -h, --help                       Show this help

Environment:
  DEVELOPMENT_TEAM    Apple Developer Team ID (required for live signed build)
  IOS_BUNDLE_PREFIX   Bundle ID prefix (default: com.sealambda.macrodoc)
  IOS_DEVICE          Default devicectl device identifier
EOF
}

if [ "$#" -lt 1 ]; then
  usage >&2
  exit 2
fi

SUBCMD="$1"
shift

case "$SUBCMD" in
  -h | --help)
    usage
    exit 0
    ;;
  build | install | stage-packs)
    ;;
  *)
    echo "FAIL: unknown subcommand '$SUBCMD'" >&2
    usage >&2
    exit 2
    ;;
esac

while [ "$#" -gt 0 ]; do
  case "$1" in
    --dry-run)
      DRY_RUN=1
      shift
      ;;
    --variant)
      VARIANT="${2:?missing value for --variant}"
      shift 2
      ;;
    --device)
      DEVICE_ID="${2:?missing value for --device}"
      shift 2
      ;;
    --packs-dir)
      PACKS_DIR="${2:?missing value for --packs-dir}"
      shift 2
      ;;
    --configuration)
      CONFIGURATION="${2:?missing value for --configuration}"
      shift 2
      ;;
    -h | --help)
      usage
      exit 0
      ;;
    *)
      echo "FAIL: unknown option '$1'" >&2
      usage >&2
      exit 2
      ;;
  esac
done

case "$VARIANT" in
  full | sideload | both) ;;
  *)
    echo "FAIL: --variant must be full, sideload, or both (got '$VARIANT')" >&2
    exit 2
    ;;
esac

run_cmd() {
  if [ "$DRY_RUN" -eq 1 ]; then
    printf '[dry-run]'
    printf ' %q' "$@"
    printf '\n'
  else
    "$@"
  fi
}

run_apple_clean() {
  macrodoc_run_apple "$@"
}

require_device() {
  if [ -z "$DEVICE_ID" ]; then
    if [ "$DRY_RUN" -eq 1 ]; then
      DEVICE_ID="00000000-0000-0000-0000-DRYRUNDEVICE"
    else
      echo "FAIL: --device or IOS_DEVICE env var is required for '$SUBCMD'" >&2
      exit 1
    fi
  fi
}

DD_BASE="${XCODE_DERIVED_DATA_PATH:-$REPO_ROOT/.direnv/cache/xcode/DerivedData}"
DD_FULL="${DD_BASE}-Full-Signed"
DD_SIDELOAD="${DD_BASE}-Sideload-Signed"
SPM_CACHE="${XCODE_SOURCE_PACKAGES_PATH:-$REPO_ROOT/.direnv/cache/xcode/SourcePackages}"
IOS_RUNTIMES_DIR="${MACRODOC_IOS_RUNTIMES_DIR:-$REPO_ROOT/.direnv/cache/mobile-runtimes/ios}"
APP_BUNDLE_ID="$BUNDLE_PREFIX"
if [ "$VARIANT" = "sideload" ]; then
  APP_BUNDLE_ID="${BUNDLE_PREFIX}.sideload"
fi
APP_FULL_PATH="$DD_FULL/Build/Products/${CONFIGURATION}-iphoneos/Macrodoc.app"
APP_SIDELOAD_PATH="$DD_SIDELOAD/Build/Products/${CONFIGURATION}-iphoneos/Macrodoc-Sideload.app"

stage_ios_runtime_dylibs() {
  local app_dir="$1"
  local dylibs=()
  while IFS= read -r -d '' dylib; do
    dylibs+=("$dylib")
  done < <(find "$IOS_RUNTIMES_DIR" -maxdepth 1 -type f -name '*.dylib' -print0 2> /dev/null | sort -z)

  if [ "${#dylibs[@]}" -eq 0 ]; then
    return 0
  fi
  run_cmd mkdir -p "$app_dir/Frameworks"
  run_cmd cp -f "${dylibs[@]}" "$app_dir/Frameworks/"

  # Xcode signed the app before this copy: sign the dylibs with the same identity, then reseal the app.
  local identity="DRYRUNIDENTITY"
  if [ "$DRY_RUN" -eq 0 ]; then
    identity="$(run_apple_clean /usr/bin/codesign -dvv "$app_dir" 2>&1 | sed -n 's/^Authority=//p' | head -n 1)"
  fi
  run_cmd run_apple_clean /usr/bin/codesign --force --sign "$identity" "${dylibs[@]/#*\//$app_dir/Frameworks/}"
  run_cmd run_apple_clean /usr/bin/codesign --force --sign "$identity" \
    --preserve-metadata=identifier,entitlements,flags "$app_dir"
  run_cmd run_apple_clean /usr/bin/codesign --verify --deep --strict "$app_dir"
}

do_build() {
  if [ -z "$TEAM_ID" ]; then
    if [ "$DRY_RUN" -eq 1 ]; then
      TEAM_ID="DRYRUNTEAM0"
    else
      echo "FAIL: DEVELOPMENT_TEAM env var must be set for signed device builds" >&2
      exit 1
    fi
  fi

  mkdir -p "$DD_FULL" "$DD_SIDELOAD" "$SPM_CACHE"

  if [ "$VARIANT" = "full" ] || [ "$VARIANT" = "both" ]; then
    # apps/ios/project.yml sets PRODUCT_BUNDLE_IDENTIFIER per target
    # (Macrodoc-Full = com.sealambda.macrodoc, MacrodocShareExt = com.sealambda.macrodoc.share).
    # Never pass top-level PRODUCT_BUNDLE_IDENTIFIER on Macrodoc-Full CLI, as xcodebuild
    # applies it globally and clobbers MacrodocShareExt's bundle ID.
    if [ "$BUNDLE_PREFIX" != "com.sealambda.macrodoc" ]; then
      if [ "$DRY_RUN" -eq 1 ]; then
        echo "[dry-run] NOTE: Macrodoc-Full keeps project.yml bundle IDs (com.sealambda.macrodoc / com.sealambda.macrodoc.share); custom IOS_BUNDLE_PREFIX=$BUNDLE_PREFIX applies only to Macrodoc-Sideload"
      else
        echo "FAIL: custom IOS_BUNDLE_PREFIX='$BUNDLE_PREFIX' is not supported for Macrodoc-Full (apps/ios/project.yml hardcodes com.sealambda.macrodoc + com.sealambda.macrodoc.share); use --variant sideload" >&2
        exit 1
      fi
    fi
    run_cmd run_apple_clean /usr/bin/xcodebuild \
      -project "$REPO_ROOT/apps/ios/Macrodoc.xcodeproj" \
      -scheme Macrodoc-Full \
      -configuration "$CONFIGURATION" \
      -sdk iphoneos \
      -derivedDataPath "$DD_FULL" \
      -clonedSourcePackagesDirPath "$SPM_CACHE" \
      -allowProvisioningUpdates \
      "DEVELOPMENT_TEAM=$TEAM_ID" \
      "CODE_SIGN_STYLE=Automatic" \
      "LD_RUNPATH_SEARCH_PATHS=\$(inherited) @executable_path/Frameworks" \
      build
    stage_ios_runtime_dylibs "$APP_FULL_PATH"
    echo "Macrodoc-Full app path: $APP_FULL_PATH (share ext ID: com.sealambda.macrodoc.share)"
  fi

  if [ "$VARIANT" = "sideload" ] || [ "$VARIANT" = "both" ]; then
    local sideload_extra=()
    if [ "$BUNDLE_PREFIX" != "com.sealambda.macrodoc" ]; then
      sideload_extra+=("PRODUCT_BUNDLE_IDENTIFIER=${BUNDLE_PREFIX}.sideload")
    fi
    run_cmd run_apple_clean /usr/bin/xcodebuild \
      -project "$REPO_ROOT/apps/ios/Macrodoc.xcodeproj" \
      -scheme Macrodoc-Sideload \
      -configuration "$CONFIGURATION" \
      -sdk iphoneos \
      -derivedDataPath "$DD_SIDELOAD" \
      -clonedSourcePackagesDirPath "$SPM_CACHE" \
      -allowProvisioningUpdates \
      "DEVELOPMENT_TEAM=$TEAM_ID" \
      ${sideload_extra[@]+"${sideload_extra[@]}"} \
      "CODE_SIGN_STYLE=Automatic" \
      "LD_RUNPATH_SEARCH_PATHS=\$(inherited) @executable_path/Frameworks" \
      build
    if [ "$DRY_RUN" -eq 0 ] && { [ -e "$APP_SIDELOAD_PATH/PlugIns" ] || [ -n "$(find "$APP_SIDELOAD_PATH" -name '*.appex' 2> /dev/null)" ]; }; then
      echo "FAIL: Macrodoc-Sideload must stay strictly 1-App-ID (zero .appex)" >&2
      exit 1
    fi
    stage_ios_runtime_dylibs "$APP_SIDELOAD_PATH"
    echo "Macrodoc-Sideload app path: $APP_SIDELOAD_PATH (bundle ID: ${BUNDLE_PREFIX}.sideload)"
  fi
}

do_install() {
  require_device
  if [ "$VARIANT" = "full" ] || [ "$VARIANT" = "both" ]; then
    if [ "$DRY_RUN" -eq 0 ] && [ ! -d "$APP_FULL_PATH" ]; then
      echo "FAIL: missing built app at $APP_FULL_PATH; run 'm-ios-deploy build' first" >&2
      exit 1
    fi
    run_cmd run_apple_clean /usr/bin/xcrun devicectl device install app \
      --device "$DEVICE_ID" \
      "$APP_FULL_PATH"
  fi
  if [ "$VARIANT" = "sideload" ] || [ "$VARIANT" = "both" ]; then
    if [ "$DRY_RUN" -eq 0 ] && [ ! -d "$APP_SIDELOAD_PATH" ]; then
      echo "FAIL: missing built app at $APP_SIDELOAD_PATH; run 'm-ios-deploy build' first" >&2
      exit 1
    fi
    run_cmd run_apple_clean /usr/bin/xcrun devicectl device install app \
      --device "$DEVICE_ID" \
      "$APP_SIDELOAD_PATH"
  fi
}

do_stage_packs() {
  require_device
  local default_pub="$REPO_ROOT/.direnv/models/keys/pack-verifying.pub"
  if [ -f "$PACKS_DIR/pack-verifying.pub" ]; then
    default_pub="$PACKS_DIR/pack-verifying.pub"
  fi

  if [ "$DRY_RUN" -eq 1 ]; then
    echo "Staging signed model packs from $PACKS_DIR into $APP_BUNDLE_ID Documents/PackStaging/ (dry-run)"
    run_cmd /usr/bin/xcrun devicectl device copy to \
      --device "$DEVICE_ID" \
      --domain-type appDataContainer \
      --domain-identifier "$APP_BUNDLE_ID" \
      --source "$PACKS_DIR/core-cv.tar.zst" \
      --destination "Documents/PackStaging/core-cv.tar.zst"
    run_cmd /usr/bin/xcrun devicectl device copy to \
      --device "$DEVICE_ID" \
      --domain-type appDataContainer \
      --domain-identifier "$APP_BUNDLE_ID" \
      --source "$PACKS_DIR/core-cv.manifest.json" \
      --destination "Documents/PackStaging/core-cv.manifest.json"
    run_cmd /usr/bin/xcrun devicectl device copy to \
      --device "$DEVICE_ID" \
      --domain-type appDataContainer \
      --domain-identifier "$APP_BUNDLE_ID" \
      --source "$default_pub" \
      --destination "Documents/PackStaging/pack-verifying.pub"
    return 0
  fi

  if [ ! -d "$PACKS_DIR" ]; then
    echo "FAIL: packs directory does not exist: $PACKS_DIR" >&2
    exit 1
  fi

  local copied=0
  local saw_pub=0
  for file in "$PACKS_DIR"/*.tar.zst "$PACKS_DIR"/*.manifest.json "$PACKS_DIR"/*.pub; do
    if [ ! -f "$file" ]; then
      continue
    fi
    local base
    base="$(basename "$file")"
    if [[ "$base" == *.pub ]]; then
      saw_pub=1
    fi
    run_apple_clean /usr/bin/xcrun devicectl device copy to \
      --device "$DEVICE_ID" \
      --domain-type appDataContainer \
      --domain-identifier "$APP_BUNDLE_ID" \
      --source "$file" \
      --destination "Documents/PackStaging/$base"
    copied=$((copied + 1))
  done

  if [ "$saw_pub" -eq 0 ] && [ -f "$default_pub" ]; then
    run_apple_clean /usr/bin/xcrun devicectl device copy to \
      --device "$DEVICE_ID" \
      --domain-type appDataContainer \
      --domain-identifier "$APP_BUNDLE_ID" \
      --source "$default_pub" \
      --destination "Documents/PackStaging/$(basename "$default_pub")"
    copied=$((copied + 1))
  fi

  if [ "$copied" -eq 0 ]; then
    echo "FAIL: no .tar.zst, .manifest.json, or .pub artifacts found in $PACKS_DIR" >&2
    exit 1
  fi
  echo "Staged $copied pack artifact(s) into $APP_BUNDLE_ID Documents/PackStaging/"
}

case "$SUBCMD" in
  build) do_build ;;
  install) do_install ;;
  stage-packs) do_stage_packs ;;
esac
