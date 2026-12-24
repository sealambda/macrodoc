#!/usr/bin/env bash
# SPDX-License-Identifier: MPL-2.0
set -euo pipefail

if [ -z "${MACRODOC_COMMON_LOADED:-}" ]; then
  _m_script_dir="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
  # shellcheck source=scripts/m-common.sh
  source "$_m_script_dir/m-common.sh"
fi
macrodoc_init_env
macrodoc_load_signing_env
cd "$REPO_ROOT"

DRY_RUN=0
UPLOAD=0
BUNDLE_OCR=1
VARIANT="both"
DEVICE_ID="${IOS_DEVICE:-}"
PACKS_DIR="${MACRODOC_PACKS_DIR:-$REPO_ROOT/.direnv/models/packs}"
BUNDLE_PREFIX="${IOS_BUNDLE_PREFIX:-${IOS_BUNDLE_ID:-com.sealambda.macrodoc}}"
TEAM_ID="${DEVELOPMENT_TEAM:-${IOS_DEVELOPMENT_TEAM:-}}"
CONFIGURATION="Release"

usage() {
  cat << 'EOF'
Usage: m-ios-deploy <build|install|stage-packs|archive> [options]

Subcommands:
  build         Build signed Macrodoc-Full and 1-App-ID Macrodoc-Sideload (.app)
  install       Install built app(s) onto attached iPhone via xcrun devicectl
  stage-packs   Push .tar.zst, .manifest.json, and pack-verifying.pub to Documents/PackStaging/
                (into Macrodoc-Full unless --variant sideload)
  archive       Archive Macrodoc-Full (.xcarchive) and export/upload App Store IPA via ASC API key

Options:
  --variant <full|sideload|both>   Target variant (default: both)
  --device <udid-or-name>          Target iOS device for devicectl (or IOS_DEVICE env)
  --packs-dir <dir>                Signed packs directory (default: .direnv/models/packs)
  --configuration <Release|Debug>  Xcode configuration (default: Release)
  --no-bundle-ocr                  Skip default bundling of ppocrv5-base OCR pack
  --upload                         Upload archive directly to App Store Connect (archive only)
  --dry-run                        Print and validate commands without running xcodebuild/devicectl
  -h, --help                       Show this help

Environment (also loaded from chmod-600 .direnv/secrets/signing.env when present):
  DEVELOPMENT_TEAM    Apple Developer Team ID (required for live signed build/archive)
  IOS_BUNDLE_PREFIX   Bundle ID prefix (default: com.sealambda.macrodoc)
  IOS_DEVICE          Default devicectl device identifier
  ASC_API_KEY_PATH    Path to App Store Connect .p8 API key (optional; cloud-managed distribution)
  ASC_API_KEY_ID      App Store Connect API Key ID
  ASC_API_ISSUER_ID   App Store Connect Issuer UUID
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
  build | install | stage-packs | archive)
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
    --upload)
      UPLOAD=1
      shift
      ;;
    --no-bundle-ocr)
      BUNDLE_OCR=0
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
ARCHIVE_BASE="$REPO_ROOT/.direnv/cache/xcode/Archives"
ARCHIVE_PATH="$ARCHIVE_BASE/Macrodoc.xcarchive"
EXPORT_DIR="$ARCHIVE_BASE/export"
SPM_CACHE="${XCODE_SOURCE_PACKAGES_PATH:-$REPO_ROOT/.direnv/cache/xcode/SourcePackages}"
APP_BUNDLE_ID="$BUNDLE_PREFIX"
if [ "$VARIANT" = "sideload" ]; then
  APP_BUNDLE_ID="${BUNDLE_PREFIX}.sideload"
fi
APP_FULL_PATH="$DD_FULL/Build/Products/${CONFIGURATION}-iphoneos/Macrodoc.app"
APP_SIDELOAD_PATH="$DD_SIDELOAD/Build/Products/${CONFIGURATION}-iphoneos/Macrodoc-Sideload.app"

asc_auth_flags() {
  ASC_KEY_CONFIGURED=0
  if [ -n "${ASC_API_KEY_PATH:-}" ] || [ -n "${ASC_API_KEY_ID:-}" ] || [ -n "${ASC_API_ISSUER_ID:-}" ]; then
    if [ -z "${ASC_API_KEY_PATH:-}" ] || [ -z "${ASC_API_KEY_ID:-}" ] || [ -z "${ASC_API_ISSUER_ID:-}" ]; then
      echo "FAIL: ASC_API_KEY_PATH, ASC_API_KEY_ID, and ASC_API_ISSUER_ID must all be set together" >&2
      exit 1
    fi
    if [ "$DRY_RUN" -eq 0 ]; then
      if [ ! -f "$ASC_API_KEY_PATH" ] || [ -L "$ASC_API_KEY_PATH" ]; then
        echo "FAIL: ASC_API_KEY_PATH must be a regular non-symlink .p8 file: $ASC_API_KEY_PATH" >&2
        exit 1
      fi
      local p8_mode
      p8_mode="$(macrodoc_file_mode "$ASC_API_KEY_PATH")"
      case "$p8_mode" in
        600 | 400) ;;
        *)
          echo "FAIL: $ASC_API_KEY_PATH has unsafe permissions ($p8_mode); run: chmod 600 \"$ASC_API_KEY_PATH\"" >&2
          exit 1
          ;;
      esac
    fi
    ASC_KEY_CONFIGURED=1
  fi
}

stage_ios_ocr_pack() {
  local app_dir="$1"
  local had_stale=0
  if [ "$DRY_RUN" -eq 0 ] && { [ -e "$app_dir/core-cv" ] || [ -e "$app_dir/ppocrv5-base" ]; }; then
    had_stale=1
  fi
  if [ "$BUNDLE_OCR" -eq 0 ] && [ "$had_stale" -eq 0 ]; then
    return 0
  fi
  run_cmd rm -rf "$app_dir/core-cv" "$app_dir/ppocrv5-base"
  if [ "$BUNDLE_OCR" -eq 1 ]; then
    if [ "$DRY_RUN" -eq 1 ]; then
      echo "[dry-run] stage_ppocrv5_base_bundle $app_dir/ppocrv5-base"
    else
      stage_ppocrv5_base_bundle "$app_dir/ppocrv5-base"
    fi
  fi
  # Xcode signed the app before modifying resources: reseal the bundle with the same identity.
  local identity="DRYRUNIDENTITY"
  if [ "$DRY_RUN" -eq 0 ]; then
    identity="$(run_apple_clean /usr/bin/codesign -dvv "$app_dir" 2>&1 | sed -n 's/^Authority=//p' | head -n 1)"
  fi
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
  if [ "$DRY_RUN" -eq 0 ]; then
    assert_ios_onnxruntime_framework_built
  fi
  # Checked before the build, because Xcode would seal a leftover dylib into the signature.
  if [ "$VARIANT" = "full" ] || [ "$VARIANT" = "both" ]; then
    assert_ios_frameworks_only_onnxruntime "$APP_FULL_PATH"
  fi
  if [ "$VARIANT" = "sideload" ] || [ "$VARIANT" = "both" ]; then
    assert_ios_frameworks_only_onnxruntime "$APP_SIDELOAD_PATH"
  fi
  local dest_args=()
  if [ -n "$DEVICE_ID" ]; then
    dest_args=(-destination "id=$DEVICE_ID" -allowProvisioningDeviceRegistration)
  fi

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
      ${dest_args[@]+"${dest_args[@]}"} \
      -derivedDataPath "$DD_FULL" \
      -clonedSourcePackagesDirPath "$SPM_CACHE" \
      -allowProvisioningUpdates \
      "DEVELOPMENT_TEAM=$TEAM_ID" \
      "CODE_SIGN_STYLE=Automatic" \
      "LD_RUNPATH_SEARCH_PATHS=\$(inherited) @executable_path/Frameworks" \
      build
    stage_ios_ocr_pack "$APP_FULL_PATH"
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
      ${dest_args[@]+"${dest_args[@]}"} \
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
    stage_ios_ocr_pack "$APP_SIDELOAD_PATH"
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

do_archive() {
  if [ -z "$TEAM_ID" ]; then
    if [ "$DRY_RUN" -eq 1 ]; then
      TEAM_ID="DRYRUNTEAM0"
    else
      echo "FAIL: DEVELOPMENT_TEAM env var (or .direnv/secrets/signing.env) required for archive" >&2
      exit 1
    fi
  fi
  asc_auth_flags
  # Keep export signing on Xcode Cloud-Managed Distribution so least-privilege `App Manager`
  # `.p8` keys (which Apple blocks from `-exportArchive` cloud signing) still upload via `altool`.
  local dest="export"
  if [ "$UPLOAD" -eq 1 ] && [ "$ASC_KEY_CONFIGURED" -eq 0 ]; then
    dest="upload"
  fi
  local export_plist="$ARCHIVE_BASE/ExportOptions.plist"
  mkdir -p "$ARCHIVE_BASE" "$EXPORT_DIR" "$SPM_CACHE"
  if [ "$DRY_RUN" -eq 0 ]; then
    assert_ios_onnxruntime_framework_built
    rm -rf "$ARCHIVE_PATH" "$EXPORT_DIR"
    mkdir -p "$EXPORT_DIR"
    cat > "$export_plist" << PLIST
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
	<key>destination</key>
	<string>${dest}</string>
	<key>method</key>
	<string>app-store-connect</string>
	<key>signingStyle</key>
	<string>automatic</string>
	<key>stripSwiftSymbols</key>
	<true/>
	<key>teamID</key>
	<string>${TEAM_ID}</string>
	<key>uploadSymbols</key>
	<true/>
</dict>
</plist>
PLIST
  else
    echo "[dry-run] write $export_plist (method=app-store-connect, signingStyle=automatic, destination=$dest)"
  fi
  run_cmd run_apple_clean /usr/bin/xcodebuild \
    -project "$REPO_ROOT/apps/ios/Macrodoc.xcodeproj" \
    -scheme Macrodoc-Full \
    -configuration Release \
    -sdk iphoneos \
    -derivedDataPath "$ARCHIVE_BASE/DerivedData" \
    -archivePath "$ARCHIVE_PATH" \
    -clonedSourcePackagesDirPath "$SPM_CACHE" \
    -allowProvisioningUpdates \
    "DEVELOPMENT_TEAM=$TEAM_ID" \
    "CODE_SIGN_STYLE=Automatic" \
    "LD_RUNPATH_SEARCH_PATHS=\$(inherited) @executable_path/Frameworks" \
    archive
  stage_ios_ocr_pack "$ARCHIVE_PATH/Products/Applications/Macrodoc.app"
  run_cmd run_apple_clean /usr/bin/xcodebuild \
    -exportArchive \
    -archivePath "$ARCHIVE_PATH" \
    -exportOptionsPlist "$export_plist" \
    -exportPath "$EXPORT_DIR" \
    -allowProvisioningUpdates
  if [ "$UPLOAD" -eq 1 ] && [ "$ASC_KEY_CONFIGURED" -eq 1 ]; then
    local p8_dir
    p8_dir="$(dirname "$ASC_API_KEY_PATH")"
    run_cmd env "API_PRIVATE_KEYS_DIR=$p8_dir" \
      /usr/bin/xcrun altool --upload-app \
      -f "$EXPORT_DIR/Macrodoc.ipa" \
      -t ios \
      --apiKey "$ASC_API_KEY_ID" \
      --apiIssuer "$ASC_API_ISSUER_ID"
    dest="upload (altool API key)"
  fi
  echo "App Store archive complete ($dest): $ARCHIVE_PATH -> $EXPORT_DIR"
}

case "$SUBCMD" in
  build) do_build ;;
  install) do_install ;;
  stage-packs) do_stage_packs ;;
  archive) do_archive ;;
esac
