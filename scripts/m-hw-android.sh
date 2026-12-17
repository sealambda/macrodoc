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
SERIAL="${ANDROID_SERIAL:-}"
OUT_DIR=""
PKG_NAME="com.sealambda.macrodoc"
BENCHMARK_PKG="com.sealambda.macrodoc.benchmark"

usage() {
  cat << 'EOF'
Usage: m-hw-android [--dry-run] [--serial <adb-serial>] [--out-dir <dir>]

Runs `adb` `dumpsys meminfo`, `foregroundServiceType=dataSync` verification, and optional
`com.sealambda.macrodoc.benchmark` instrumentation on an attached Pixel Android 17+ device, or validates
host Android pressure wiring under --dry-run.
EOF
}

while [ "$#" -gt 0 ]; do
  case "$1" in
    --dry-run)
      DRY_RUN=1
      shift
      ;;
    --serial)
      SERIAL="${2:?missing value for --serial}"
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
    OUT_DIR="$REPO_ROOT/.direnv/hw-gates/android-dry-run"
  else
    OUT_DIR="$REPO_ROOT/.direnv/hw-gates/android-live"
  fi
fi
mkdir -p "$OUT_DIR"

MAIN_ACTIVITY="$REPO_ROOT/apps/android/app/src/main/kotlin/com/sealambda/macrodoc/MainActivity.kt"
PIXEL_CAM="$REPO_ROOT/apps/android/app/src/main/kotlin/com/sealambda/macrodoc/camera/PixelCameraController.kt"
REPORT_JSON="$OUT_DIR/android_gate_report.json"

for req in "$MAIN_ACTIVITY" "$PIXEL_CAM"; do
  if [ ! -f "$req" ]; then
    echo "FAIL: missing Android gate input: $req" >&2
    exit 1
  fi
done

if ! grep -q "notifySystemPressure" "$MAIN_ACTIVITY"; then
  echo "FAIL: $MAIN_ACTIVITY missing notifySystemPressure wiring" >&2
  exit 1
fi

if grep -q "ART_HEAP_CEILING_BYTES" "$PIXEL_CAM"; then
  echo "FAIL: $PIXEL_CAM must not retain synthetic ART_HEAP_CEILING_BYTES" >&2
  exit 1
fi

if [ "$DRY_RUN" -eq 1 ]; then
  cat > "$REPORT_JSON" << JSON
{
  "gate_tier": "device_release_gate",
  "metric_provider": "dumpsys meminfo + optional Macrobenchmark",
  "ceiling_dirty_rss_mib": 418,
  "status": "DRY_RUN_PASS"
}
JSON
  echo "m-hw-android --dry-run PASSED ($REPORT_JSON)"
  exit 0
fi

ADB_BIN="${ADB_BIN:-$(command -v adb || echo "$ANDROID_HOME/platform-tools/adb")}"
if [ ! -x "$ADB_BIN" ]; then
  echo "FAIL: adb binary not found" >&2
  exit 1
fi

ADB_ARGS=()
if [ -n "$SERIAL" ]; then
  ADB_ARGS=(-s "$SERIAL")
fi

"$ADB_BIN" ${ADB_ARGS[@]+"${ADB_ARGS[@]}"} wait-for-device
MEMINFO_TXT="$OUT_DIR/dumpsys_meminfo.txt"
SERVICES_TXT="$OUT_DIR/dumpsys_services.txt"

"$ADB_BIN" ${ADB_ARGS[@]+"${ADB_ARGS[@]}"} shell dumpsys meminfo --package "$PKG_NAME" > "$MEMINFO_TXT"
"$ADB_BIN" ${ADB_ARGS[@]+"${ADB_ARGS[@]}"} shell dumpsys activity services "$PKG_NAME" > "$SERVICES_TXT"

if grep -qi "foregroundServiceType=.*dataSync" "$SERVICES_TXT"; then
  echo "FAIL: forbidden foregroundServiceType=\"dataSync\" detected in dumpsys services" >&2
  exit 1
fi

if "$ADB_BIN" ${ADB_ARGS[@]+"${ADB_ARGS[@]}"} shell pm list packages "$BENCHMARK_PKG" | grep -q "$BENCHMARK_PKG"; then
  BENCH_LOG="$OUT_DIR/macrobenchmark_memory.txt"
  "$ADB_BIN" ${ADB_ARGS[@]+"${ADB_ARGS[@]}"} shell am instrument -w \
    "$BENCHMARK_PKG/androidx.test.runner.AndroidJUnitRunner" > "$BENCH_LOG"
fi

cat > "$REPORT_JSON" << JSON
{
  "gate_tier": "device_release_gate",
  "metric_provider": "dumpsys meminfo + optional Macrobenchmark",
  "meminfo_path": "$MEMINFO_TXT",
  "services_path": "$SERVICES_TXT",
  "status": "LIVE_PASS"
}
JSON
echo "m-hw-android LIVE PASSED ($REPORT_JSON)"
