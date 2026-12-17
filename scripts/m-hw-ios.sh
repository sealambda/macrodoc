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
DEVICE_ID="${IOS_DEVICE:-}"
SCHEME="${IOS_SCHEME:-Macrodoc-Full}"
TEAM_ID="${DEVELOPMENT_TEAM:-${IOS_DEVELOPMENT_TEAM:-}}"
BUNDLE_ID_PREFIX="${IOS_BUNDLE_ID_PREFIX:-}"
OUT_DIR=""

usage() {
  cat << 'EOF'
Usage: m-hw-ios [--dry-run] [--device <udid>] [--scheme <Macrodoc-Full|Macrodoc-Sideload>] [--team <team_id>] [--bundle-id-prefix <prefix>] [--out-dir <dir>]

Runs native XCTMemoryMetric device release gates (`MemoryMetricsTests`) on an attached physical
iPhone (iOS 27+), or validates the native XCTest harness offline under --dry-run.
EOF
}

while [ "$#" -gt 0 ]; do
  case "$1" in
    --dry-run)
      DRY_RUN=1
      shift
      ;;
    --device)
      DEVICE_ID="${2:?missing value for --device}"
      shift 2
      ;;
    --scheme)
      SCHEME="${2:?missing value for --scheme}"
      shift 2
      ;;
    --team)
      TEAM_ID="${2:?missing value for --team}"
      shift 2
      ;;
    --bundle-id-prefix)
      BUNDLE_ID_PREFIX="${2:?missing value for --bundle-id-prefix}"
      shift 2
      ;;
    --out-dir)
      OUT_DIR="${2:?missing value for --out-dir}"
      shift 2
      ;;
    -h | --help)
      usage
      exit 0
      ;;
    *)
      echo "FAIL: unknown argument '$1'" >&2
      usage >&2
      exit 2
      ;;
  esac
done

if [ -z "$OUT_DIR" ]; then
  if [ "$DRY_RUN" -eq 1 ]; then
    OUT_DIR="$REPO_ROOT/.direnv/hw-gates/ios-dry-run"
  else
    OUT_DIR="$REPO_ROOT/.direnv/hw-gates/ios-live"
  fi
fi
mkdir -p "$OUT_DIR"

TEST_SWIFT="$REPO_ROOT/apps/ios/MacrodocTests/MemoryMetricsTests.swift"
FFI_HEADER="$REPO_ROOT/crates/macrodoc-ffi/include/macrodoc_frame_ffi.h"
PROJECT_YML="$REPO_ROOT/apps/ios/project.yml"
REPORT_JSON="$OUT_DIR/ios_gate_report.json"

for req in "$TEST_SWIFT" "$FFI_HEADER" "$PROJECT_YML"; do
  if [ ! -f "$req" ]; then
    echo "FAIL: missing required iOS gate input: $req" >&2
    exit 1
  fi
done

if ! grep -q "XCTMemoryMetric" "$TEST_SWIFT"; then
  echo "FAIL: $TEST_SWIFT must declare XCTMemoryMetric" >&2
  exit 1
fi

if [ "$DRY_RUN" -eq 1 ]; then
  cat > "$REPORT_JSON" << JSON
{
  "gate_tier": "device_release_gate",
  "metric_provider": "XCTMemoryMetric",
  "test_target": "MacrodocTests/MemoryMetricsTests",
  "ceiling_dirty_rss_mib": 418,
  "status": "DRY_RUN_PASS"
}
JSON
  echo "m-hw-ios --dry-run PASSED ($REPORT_JSON)"
  exit 0
fi

if [ "$(uname -s)" != "Darwin" ]; then
  echo "FAIL: live iOS XCTMemoryMetric release gate requires macOS with Xcode 27+" >&2
  exit 1
fi

if [ -z "$DEVICE_ID" ]; then
  echo "FAIL: --device <udid> or IOS_DEVICE env var required for live XCTMemoryMetric profiling" >&2
  exit 1
fi

XCRESULT="$OUT_DIR/MacrodocMemoryMetrics.xcresult"
DERIVED_DIR="${XCODE_DERIVED_DATA_PATH:-$REPO_ROOT/.direnv/cache/xcode/DerivedData}"
SPM_DIR="${XCODE_SOURCE_PACKAGES_PATH:-$REPO_ROOT/.direnv/cache/xcode/SourcePackages}"
rm -rf "$XCRESULT"

if command -v xcodegen > /dev/null 2>&1; then
  (
    cd "$REPO_ROOT/apps/ios"
    xcodegen generate --spec project.yml > /dev/null
  )
fi

TEST_TARGET="MacrodocTests"
if [ "$SCHEME" = "Macrodoc-Sideload" ]; then
  TEST_TARGET="MacrodocSideloadTests"
fi

EXTRA_XCODE_ARGS=()
if [ -n "$TEAM_ID" ]; then
  EXTRA_XCODE_ARGS+=(
    -allowProvisioningUpdates
    -allowProvisioningDeviceRegistration
    "CODE_SIGN_STYLE=Automatic"
    "DEVELOPMENT_TEAM=$TEAM_ID"
  )
fi
if [ -n "$BUNDLE_ID_PREFIX" ]; then
  EXTRA_XCODE_ARGS+=("PRODUCT_BUNDLE_IDENTIFIER=${BUNDLE_ID_PREFIX}.\$(TARGET_NAME:rfc1034identifier)")
fi

assert_ios_onnxruntime_framework_built
macrodoc_run_apple /usr/bin/xcodebuild test \
  -project "$REPO_ROOT/apps/ios/Macrodoc.xcodeproj" \
  -scheme "$SCHEME" \
  -destination "id=$DEVICE_ID" \
  -derivedDataPath "$DERIVED_DIR" \
  -clonedSourcePackagesDirPath "$SPM_DIR" \
  -only-testing:"${TEST_TARGET}/MemoryMetricsTests" \
  -only-testing:"${TEST_TARGET}/SqlcipherLinkageTests" \
  -resultBundlePath "$XCRESULT" \
  "${EXTRA_XCODE_ARGS[@]}"

cat > "$REPORT_JSON" << JSON
{
  "gate_tier": "device_release_gate",
  "metric_provider": "XCTMemoryMetric",
  "scheme": "$SCHEME",
  "test_target": "${TEST_TARGET}/MemoryMetricsTests",
  "xcresult": "$XCRESULT",
  "status": "LIVE_PASS"
}
JSON
echo "m-hw-ios LIVE PASSED ($REPORT_JSON)"
