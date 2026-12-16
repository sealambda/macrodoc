#!/usr/bin/env bash
# SPDX-License-Identifier: MPL-2.0
set -euo pipefail

# Hermetic google-colab-cli wrapper for Clean-Room MacroDoc-Synth3D-CC0 rendering & training.
# Guarantees zero writes outside $REPO_ROOT/.direnv/ and automatic remote GPU session stop via EXIT/INT/TERM trap.

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="${MACRODOC_REPO_ROOT:-$(cd "$SCRIPT_DIR/../.." && pwd)}"
PY_SRC_DIR="$REPO_ROOT/python/src"
REAL_HOME="${HOME:-}"

# shellcheck source=scripts/train/colab_gpu_pool.sh
source "$SCRIPT_DIR/colab_gpu_pool.sh"
# shellcheck source=scripts/train/colab_sync.sh
source "$SCRIPT_DIR/colab_sync.sh"

export UV_CACHE_DIR="${UV_CACHE_DIR:-$REPO_ROOT/.direnv/cache/uv}"
export UV_TOOL_DIR="$REPO_ROOT/.direnv/tools/uv-tools"
export UV_TOOL_BIN_DIR="$REPO_ROOT/.direnv/tools/uv-tools/bin"
export XDG_CONFIG_HOME="$REPO_ROOT/.direnv/xdg/config"
export XDG_DATA_HOME="$REPO_ROOT/.direnv/xdg/data"
export PATH="$UV_TOOL_BIN_DIR:$PATH"

COLAB_STATE_DIR="$REPO_ROOT/.direnv/cache/colab-cli"
COLAB_HOME="$REPO_ROOT/.direnv/cache/colab-home"
COLAB_TOKENS_DIR="$COLAB_HOME/tokens"
COLAB_TOKEN_FILE="$COLAB_TOKENS_DIR/oauth_token.json"
COLAB_CONFIG="$COLAB_STATE_DIR/sessions.json"
COLAB_BIN="$UV_TOOL_BIN_DIR/colab"
COLAB_PYTHON="$UV_TOOL_DIR/google-colab-cli/bin/python"
BUNDLE_TAR="$COLAB_STATE_DIR/cleanroom_bundle.tar.gz"
OUT_MODELS_DIR="$REPO_ROOT/.direnv/models/trained/core-cv"
RESUME_CACHE_DIR="$REPO_ROOT/.direnv/cache/cloud-resume"
LOGS_DIR="$REPO_ROOT/.direnv/logs"
RELAY_JOB_PENDING="$LOGS_DIR/relay_job.json"
RELAY_JOB_ACTIVE="$LOGS_DIR/relay_job.active.json"
RELAY_JOB_LAST="$LOGS_DIR/relay_job.last.json"

ORIG_ARGS=("$@")
mkdir -p "$UV_CACHE_DIR" "$UV_TOOL_DIR" "$UV_TOOL_BIN_DIR" \
  "$XDG_CONFIG_HOME" "$XDG_DATA_HOME" "$COLAB_STATE_DIR" \
  "$COLAB_HOME/.config/colab-cli" "$COLAB_TOKENS_DIR" "$OUT_MODELS_DIR" \
  "$RESUME_CACHE_DIR" "$LOGS_DIR"
chmod 700 "$COLAB_TOKENS_DIR"

USING_RELAY_JOB=0
AUTH_MODE=0
DRY_RUN=0
SMOKE=0
CLOUD_GATES=0
RESPECT_COUNTS=0
REAP_ORPHANS=0
GPU="G4"
GPU_EXPLICIT=0
GPU_FALLBACK=""
GPU_FALLBACK_EXPLICIT=0
HIGH_MEM="auto"
PUBLIC_API="${COLAB_CLI_PUBLIC_API:-}"
HIGH_TIER_ROUNDS=3
ALLOW_L4_FALLBACK=1
DOCS=4000
SCENES=12000
SAMPLES=24
WORKERS="auto"
CHUNK_SIZE=""
CHUNK_START=""
CHUNK_END=""
COMPRESS_LEVEL="1"
RESUME=1
MAX_HOURS=""
STAGE="all"
COMPILE_FLAG=""
PACKED_CACHE_FLAG=""
DISTILL_TEACHER=0
QAT=0
DOCSEG_INPUT_CHANNELS=4
EXPORT_PRECISION="both"
ASSET_CATALOG="core"
HARVEST_SESSION=""
DOCSEG_EPOCHS=""
DOCSEG_TEACHER_EPOCHS=""
DOCSEG_QAT_EPOCHS=""
DOCSEG_BATCH_SIZE=""
DOCSEG_LR=""
UVDOC_EPOCHS=""
UVDOC_TEACHER_EPOCHS=""
UVDOC_QAT_EPOCHS=""
UVDOC_BATCH_SIZE=""
UVDOC_LR=""

while [ "$#" -gt 0 ]; do
  case "$1" in
    --auth | auth)
      AUTH_MODE=1
      shift
      ;;
    --gpu)
      if [ "$#" -lt 2 ]; then
        echo "FAIL: --gpu requires a tier (G4|H100|A100|L4|T4|NONE)" >&2; exit 2
      fi
      GPU="$2"
      GPU_EXPLICIT=1
      shift 2
      ;;
    --gpu=*)
      GPU="${1#--gpu=}"
      GPU_EXPLICIT=1
      shift
      ;;
    --gpu-fallback)
      if [ "$#" -lt 2 ]; then
        echo "FAIL: --gpu-fallback requires a comma-separated list (e.g. G4,H100,A100,L4)" >&2; exit 2
      fi
      GPU_FALLBACK="$2"
      GPU_FALLBACK_EXPLICIT=1
      shift 2
      ;;
    --gpu-fallback=*)
      GPU_FALLBACK="${1#--gpu-fallback=}"
      GPU_FALLBACK_EXPLICIT=1
      shift
      ;;
    --high-mem)
      HIGH_MEM="1"
      shift
      ;;
    --no-high-mem)
      HIGH_MEM="0"
      shift
      ;;
    --public-api)
      PUBLIC_API=1
      shift
      ;;
    --no-public-api)
      PUBLIC_API=0
      shift
      ;;
    --high-tier-rounds)
      if [ "$#" -lt 2 ]; then
        echo "FAIL: --high-tier-rounds requires a positive integer" >&2; exit 2
      fi
      HIGH_TIER_ROUNDS="$2"
      shift 2
      ;;
    --high-tier-rounds=*)
      HIGH_TIER_ROUNDS="${1#--high-tier-rounds=}"
      shift
      ;;
    --no-l4-fallback)
      ALLOW_L4_FALLBACK=0
      shift
      ;;
    --reap-orphans)
      REAP_ORPHANS=1
      shift
      ;;
    --no-reap-orphans)
      REAP_ORPHANS=0
      shift
      ;;
    --workers)
      if [ "$#" -lt 2 ]; then
        echo "FAIL: --workers requires auto or an integer" >&2; exit 2
      fi
      WORKERS="$2"
      shift 2
      ;;
    --workers=*)
      WORKERS="${1#--workers=}"
      shift
      ;;
    --chunk-size)
      if [ "$#" -lt 2 ]; then
        echo "FAIL: --chunk-size requires an integer" >&2; exit 2
      fi
      CHUNK_SIZE="$2"
      shift 2
      ;;
    --chunk-size=*)
      CHUNK_SIZE="${1#--chunk-size=}"
      shift
      ;;
    --chunk-start)
      if [ "$#" -lt 2 ]; then
        echo "FAIL: --chunk-start requires an integer" >&2; exit 2
      fi
      CHUNK_START="$2"
      shift 2
      ;;
    --chunk-start=*)
      CHUNK_START="${1#--chunk-start=}"
      shift
      ;;
    --chunk-end)
      if [ "$#" -lt 2 ]; then
        echo "FAIL: --chunk-end requires an integer" >&2; exit 2
      fi
      CHUNK_END="$2"
      shift 2
      ;;
    --chunk-end=*)
      CHUNK_END="${1#--chunk-end=}"
      shift
      ;;
    --resume)
      RESUME=1
      shift
      ;;
    --no-resume)
      RESUME=0
      shift
      ;;
    --max-hours)
      if [ "$#" -lt 2 ]; then
        echo "FAIL: --max-hours requires a number" >&2; exit 2
      fi
      MAX_HOURS="$2"
      shift 2
      ;;
    --max-hours=*)
      MAX_HOURS="${1#--max-hours=}"
      shift
      ;;
    --docs)
      if [ "$#" -lt 2 ]; then
        echo "FAIL: --docs requires an integer" >&2; exit 2
      fi
      DOCS="$2"
      shift 2
      ;;
    --docs=*)
      DOCS="${1#--docs=}"
      shift
      ;;
    --scenes)
      if [ "$#" -lt 2 ]; then
        echo "FAIL: --scenes requires an integer" >&2; exit 2
      fi
      SCENES="$2"
      shift 2
      ;;
    --scenes=*)
      SCENES="${1#--scenes=}"
      shift
      ;;
    --samples)
      if [ "$#" -lt 2 ]; then
        echo "FAIL: --samples requires an integer" >&2; exit 2
      fi
      SAMPLES="$2"
      shift 2
      ;;
    --samples=*)
      SAMPLES="${1#--samples=}"
      shift
      ;;
    --smoke)
      SMOKE=1
      shift
      ;;
    --cloud-gates)
      CLOUD_GATES=1
      shift
      ;;
    --respect-counts)
      RESPECT_COUNTS=1
      shift
      ;;
    --distill-teacher)
      DISTILL_TEACHER=1
      shift
      ;;
    --no-distill-teacher)
      DISTILL_TEACHER=0
      shift
      ;;
    --qat)
      QAT=1
      shift
      ;;
    --no-qat)
      QAT=0
      shift
      ;;
    --docseg-input-channels)
      if [ "$#" -lt 2 ]; then
        echo "FAIL: --docseg-input-channels requires 3 or 4" >&2; exit 2
      fi
      DOCSEG_INPUT_CHANNELS="$2"
      shift 2
      ;;
    --docseg-input-channels=*)
      DOCSEG_INPUT_CHANNELS="${1#--docseg-input-channels=}"
      shift
      ;;
    --export-precision)
      if [ "$#" -lt 2 ]; then
        echo "FAIL: --export-precision requires auto|int8|fp16|both" >&2; exit 2
      fi
      EXPORT_PRECISION="$2"
      shift 2
      ;;
    --export-precision=*)
      EXPORT_PRECISION="${1#--export-precision=}"
      shift
      ;;
    --asset-catalog)
      if [ "$#" -lt 2 ]; then
        echo "FAIL: --asset-catalog requires core|expanded" >&2; exit 2
      fi
      ASSET_CATALOG="$2"
      shift 2
      ;;
    --asset-catalog=*)
      ASSET_CATALOG="${1#--asset-catalog=}"
      shift
      ;;
    --compress-level)
      if [ "$#" -lt 2 ]; then
        echo "FAIL: --compress-level requires an integer" >&2; exit 2
      fi
      COMPRESS_LEVEL="$2"
      shift 2
      ;;
    --compress-level=*)
      COMPRESS_LEVEL="${1#--compress-level=}"
      shift
      ;;
    --docseg-epochs)
      if [ "$#" -lt 2 ]; then
        echo "FAIL: --docseg-epochs requires an integer" >&2; exit 2
      fi
      DOCSEG_EPOCHS="$2"
      shift 2
      ;;
    --docseg-epochs=*)
      DOCSEG_EPOCHS="${1#--docseg-epochs=}"
      shift
      ;;
    --docseg-teacher-epochs)
      if [ "$#" -lt 2 ]; then
        echo "FAIL: --docseg-teacher-epochs requires an integer" >&2; exit 2
      fi
      DOCSEG_TEACHER_EPOCHS="$2"
      shift 2
      ;;
    --docseg-teacher-epochs=*)
      DOCSEG_TEACHER_EPOCHS="${1#--docseg-teacher-epochs=}"
      shift
      ;;
    --docseg-qat-epochs)
      if [ "$#" -lt 2 ]; then
        echo "FAIL: --docseg-qat-epochs requires an integer" >&2; exit 2
      fi
      DOCSEG_QAT_EPOCHS="$2"
      shift 2
      ;;
    --docseg-qat-epochs=*)
      DOCSEG_QAT_EPOCHS="${1#--docseg-qat-epochs=}"
      shift
      ;;
    --docseg-batch-size)
      if [ "$#" -lt 2 ]; then
        echo "FAIL: --docseg-batch-size requires an integer" >&2; exit 2
      fi
      DOCSEG_BATCH_SIZE="$2"
      shift 2
      ;;
    --docseg-batch-size=*)
      DOCSEG_BATCH_SIZE="${1#--docseg-batch-size=}"
      shift
      ;;
    --docseg-lr)
      if [ "$#" -lt 2 ]; then
        echo "FAIL: --docseg-lr requires a number" >&2; exit 2
      fi
      DOCSEG_LR="$2"
      shift 2
      ;;
    --docseg-lr=*)
      DOCSEG_LR="${1#--docseg-lr=}"
      shift
      ;;
    --uvdoc-epochs)
      if [ "$#" -lt 2 ]; then
        echo "FAIL: --uvdoc-epochs requires an integer" >&2; exit 2
      fi
      UVDOC_EPOCHS="$2"
      shift 2
      ;;
    --uvdoc-epochs=*)
      UVDOC_EPOCHS="${1#--uvdoc-epochs=}"
      shift
      ;;
    --uvdoc-teacher-epochs)
      if [ "$#" -lt 2 ]; then
        echo "FAIL: --uvdoc-teacher-epochs requires an integer" >&2; exit 2
      fi
      UVDOC_TEACHER_EPOCHS="$2"
      shift 2
      ;;
    --uvdoc-teacher-epochs=*)
      UVDOC_TEACHER_EPOCHS="${1#--uvdoc-teacher-epochs=}"
      shift
      ;;
    --uvdoc-qat-epochs)
      if [ "$#" -lt 2 ]; then
        echo "FAIL: --uvdoc-qat-epochs requires an integer" >&2; exit 2
      fi
      UVDOC_QAT_EPOCHS="$2"
      shift 2
      ;;
    --uvdoc-qat-epochs=*)
      UVDOC_QAT_EPOCHS="${1#--uvdoc-qat-epochs=}"
      shift
      ;;
    --uvdoc-batch-size)
      if [ "$#" -lt 2 ]; then
        echo "FAIL: --uvdoc-batch-size requires an integer" >&2; exit 2
      fi
      UVDOC_BATCH_SIZE="$2"
      shift 2
      ;;
    --uvdoc-batch-size=*)
      UVDOC_BATCH_SIZE="${1#--uvdoc-batch-size=}"
      shift
      ;;
    --uvdoc-lr)
      if [ "$#" -lt 2 ]; then
        echo "FAIL: --uvdoc-lr requires a number" >&2; exit 2
      fi
      UVDOC_LR="$2"
      shift 2
      ;;
    --uvdoc-lr=*)
      UVDOC_LR="${1#--uvdoc-lr=}"
      shift
      ;;
    --stage)
      if [ "$#" -lt 2 ]; then
        echo "FAIL: --stage requires all|corpus|render|train|patch-labels" >&2; exit 2
      fi
      STAGE="$2"
      shift 2
      ;;
    --stage=*)
      STAGE="${1#--stage=}"
      shift
      ;;
    --compile)
      COMPILE_FLAG="--compile"
      shift
      ;;
    --no-compile)
      COMPILE_FLAG="--no-compile"
      shift
      ;;
    --packed-cache)
      PACKED_CACHE_FLAG="--packed-cache"
      shift
      ;;
    --no-packed-cache)
      PACKED_CACHE_FLAG="--no-packed-cache"
      shift
      ;;
    --harvest-session)
      if [ "$#" -lt 2 ]; then
        echo "FAIL: --harvest-session requires a session name" >&2; exit 2
      fi
      HARVEST_SESSION="$2"
      shift 2
      ;;
    --harvest-session=*)
      HARVEST_SESSION="${1#--harvest-session=}"
      shift
      ;;
    --dry-run)
      DRY_RUN=1
      shift
      ;;
    -h | --help)
      echo "Usage: m-train cloud-auth | m-train cloud [--gpu G4|H100|A100|L4|T4|NONE] [--gpu-fallback G4,H100,A100,L4] [--high-mem|--no-high-mem] [--public-api|--no-public-api] [--high-tier-rounds N] [--no-l4-fallback] [--reap-orphans|--no-reap-orphans] [--docs N] [--scenes N] [--samples S] [--workers auto|N] [--chunk-size N] [--chunk-start N] [--chunk-end N] [--compress-level N] [--stage all|corpus|render|train|patch-labels] [--distill-teacher|--no-distill-teacher] [--qat|--no-qat] [--docseg-input-channels 3|4] [--export-precision auto|int8|fp16|both] [--asset-catalog core|expanded] [--compile|--no-compile] [--packed-cache|--no-packed-cache] [--docseg-epochs N] [--docseg-teacher-epochs N] [--docseg-qat-epochs N] [--docseg-batch-size N] [--docseg-lr R] [--uvdoc-epochs N] [--uvdoc-teacher-epochs N] [--uvdoc-qat-epochs N] [--uvdoc-batch-size N] [--uvdoc-lr R] [--harvest-session NAME] [--resume|--no-resume] [--max-hours H] [--smoke] [--cloud-gates] [--respect-counts] [--dry-run]"
      exit 0
      ;;
    *)
      echo "FAIL: unknown flag '$1'" >&2
      exit 2
      ;;
  esac
done

if [ -n "${MACRODOC_RELAY_JOB_ACTIVE:-}" ] && [ -f "${MACRODOC_RELAY_JOB_ACTIVE}" ]; then
  RELAY_JOB_ACTIVE="${MACRODOC_RELAY_JOB_ACTIVE}"
  USING_RELAY_JOB=1
elif [ "$DRY_RUN" -eq 0 ] && [ "$AUTH_MODE" -eq 0 ] && [ -z "$HARVEST_SESSION" ] && [ -f "$RELAY_JOB_PENDING" ]; then
  mv -f "$RELAY_JOB_PENDING" "$RELAY_JOB_ACTIVE"
  USING_RELAY_JOB=1
fi

if [ "$USING_RELAY_JOB" -eq 1 ]; then
  echo "[cloud] Applying one-shot job config from $RELAY_JOB_ACTIVE"
  while IFS=$'\t' read -r rk rv; do
    case "$rk" in
      AUTH_MODE) AUTH_MODE="$rv" ;;
      DRY_RUN) DRY_RUN="$rv" ;;
      SMOKE) SMOKE="$rv" ;;
      CLOUD_GATES) CLOUD_GATES="$rv" ;;
      RESPECT_COUNTS) RESPECT_COUNTS="$rv" ;;
      GPU)
        GPU="$rv"
        GPU_EXPLICIT=1
        ;;
      GPU_FALLBACK)
        GPU_FALLBACK="$rv"
        GPU_FALLBACK_EXPLICIT=1
        ;;
      HIGH_MEM) HIGH_MEM="$rv" ;;
      PUBLIC_API) PUBLIC_API="$rv" ;;
      HIGH_TIER_ROUNDS) HIGH_TIER_ROUNDS="$rv" ;;
      ALLOW_L4_FALLBACK) ALLOW_L4_FALLBACK="$rv" ;;
      DOCS) DOCS="$rv" ;;
      SCENES) SCENES="$rv" ;;
      SAMPLES) SAMPLES="$rv" ;;
      WORKERS) WORKERS="$rv" ;;
      CHUNK_SIZE) CHUNK_SIZE="$rv" ;;
      CHUNK_START) CHUNK_START="$rv" ;;
      CHUNK_END) CHUNK_END="$rv" ;;
      COMPRESS_LEVEL) COMPRESS_LEVEL="$rv" ;;
      RESUME) RESUME="$rv" ;;
      MAX_HOURS) MAX_HOURS="$rv" ;;
      STAGE) STAGE="$rv" ;;
      COMPILE_MODEL) COMPILE_FLAG="$([ "$rv" = "1" ] && echo "--compile" || echo "--no-compile")" ;;
      PACKED_CACHE) PACKED_CACHE_FLAG="$([ "$rv" = "1" ] && echo "--packed-cache" || echo "--no-packed-cache")" ;;
      DISTILL_TEACHER) DISTILL_TEACHER="$rv" ;;
      QAT) QAT="$rv" ;;
      DOCSEG_INPUT_CHANNELS) DOCSEG_INPUT_CHANNELS="$rv" ;;
      EXPORT_PRECISION) EXPORT_PRECISION="$rv" ;;
      ASSET_CATALOG) ASSET_CATALOG="$rv" ;;
      HARVEST_SESSION) HARVEST_SESSION="$rv" ;;
      REAP_ORPHANS) REAP_ORPHANS="$rv" ;;
      DOCSEG_EPOCHS) DOCSEG_EPOCHS="$rv" ;;
      DOCSEG_TEACHER_EPOCHS) DOCSEG_TEACHER_EPOCHS="$rv" ;;
      DOCSEG_QAT_EPOCHS) DOCSEG_QAT_EPOCHS="$rv" ;;
      DOCSEG_BATCH_SIZE) DOCSEG_BATCH_SIZE="$rv" ;;
      DOCSEG_LR) DOCSEG_LR="$rv" ;;
      UVDOC_EPOCHS) UVDOC_EPOCHS="$rv" ;;
      UVDOC_TEACHER_EPOCHS) UVDOC_TEACHER_EPOCHS="$rv" ;;
      UVDOC_QAT_EPOCHS) UVDOC_QAT_EPOCHS="$rv" ;;
      UVDOC_BATCH_SIZE) UVDOC_BATCH_SIZE="$rv" ;;
      UVDOC_LR) UVDOC_LR="$rv" ;;
    esac
  done < <(python3 - "$RELAY_JOB_ACTIVE" << 'PY'
import json
import sys

with open(sys.argv[1], "r", encoding="utf-8") as f:
    cfg = json.load(f)

bool_keys = {
    "auth_mode": "AUTH_MODE",
    "dry_run": "DRY_RUN",
    "smoke": "SMOKE",
    "cloud_gates": "CLOUD_GATES",
    "respect_counts": "RESPECT_COUNTS",
    "resume": "RESUME",
    "public_api": "PUBLIC_API",
    "allow_l4_fallback": "ALLOW_L4_FALLBACK",
    "compile": "COMPILE_MODEL",
    "packed_cache": "PACKED_CACHE",
    "distill_teacher": "DISTILL_TEACHER",
    "qat": "QAT",
    "reap_orphans": "REAP_ORPHANS",
}
scalar_keys = {
    "gpu": "GPU",
    "high_mem": "HIGH_MEM",
    "high_tier_rounds": "HIGH_TIER_ROUNDS",
    "docs": "DOCS",
    "scenes": "SCENES",
    "samples": "SAMPLES",
    "workers": "WORKERS",
    "chunk_size": "CHUNK_SIZE",
    "chunk_start": "CHUNK_START",
    "chunk_end": "CHUNK_END",
    "compress_level": "COMPRESS_LEVEL",
    "max_hours": "MAX_HOURS",
    "stage": "STAGE",
    "docseg_input_channels": "DOCSEG_INPUT_CHANNELS",
    "export_precision": "EXPORT_PRECISION",
    "asset_catalog": "ASSET_CATALOG",
    "harvest_session": "HARVEST_SESSION",
    "docseg_epochs": "DOCSEG_EPOCHS",
    "docseg_teacher_epochs": "DOCSEG_TEACHER_EPOCHS",
    "docseg_qat_epochs": "DOCSEG_QAT_EPOCHS",
    "docseg_batch_size": "DOCSEG_BATCH_SIZE",
    "docseg_lr": "DOCSEG_LR",
    "uvdoc_epochs": "UVDOC_EPOCHS",
    "uvdoc_teacher_epochs": "UVDOC_TEACHER_EPOCHS",
    "uvdoc_qat_epochs": "UVDOC_QAT_EPOCHS",
    "uvdoc_batch_size": "UVDOC_BATCH_SIZE",
    "uvdoc_lr": "UVDOC_LR",
}
for k, env_k in bool_keys.items():
    if k in cfg and cfg[k] is not None:
        print(f"{env_k}\t{1 if bool(cfg[k]) else 0}")
for k, env_k in scalar_keys.items():
    if k in cfg and cfg[k] is not None:
        print(f"{env_k}\t{cfg[k]}")
if "gpu_fallback" in cfg and cfg["gpu_fallback"] is not None:
    gf = cfg["gpu_fallback"]
    if isinstance(gf, list):
        gf = ",".join(str(x) for x in gf)
    print(f"GPU_FALLBACK\t{gf}")
PY
  )
fi

case "$STAGE" in
  all | corpus | render | train | patch-labels) ;;
  *)
    echo "FAIL: unsupported --stage '$STAGE' (allowed: all, corpus, render, train, patch-labels)" >&2
    exit 2
    ;;
esac

case "$DOCSEG_INPUT_CHANNELS" in
  3 | 4) ;;
  *)
    echo "FAIL: unsupported --docseg-input-channels '$DOCSEG_INPUT_CHANNELS' (allowed: 3, 4)" >&2
    exit 2
    ;;
esac

case "$EXPORT_PRECISION" in
  auto | int8 | fp16 | both) ;;
  *)
    echo "FAIL: unsupported --export-precision '$EXPORT_PRECISION' (allowed: auto, int8, fp16, both)" >&2
    exit 2
    ;;
esac

case "$ASSET_CATALOG" in
  core | expanded) ;;
  *)
    echo "FAIL: unsupported --asset-catalog '$ASSET_CATALOG' (allowed: core, expanded)" >&2
    exit 2
    ;;
esac

if [ "$HIGH_MEM" = "true" ] || [ "$HIGH_MEM" = "True" ]; then HIGH_MEM="1"; fi
if [ "$HIGH_MEM" = "false" ] || [ "$HIGH_MEM" = "False" ]; then HIGH_MEM="0"; fi
if [ "$PUBLIC_API" = "true" ] || [ "$PUBLIC_API" = "True" ]; then PUBLIC_API="1"; fi
if [ "$PUBLIC_API" = "false" ] || [ "$PUBLIC_API" = "False" ]; then PUBLIC_API="0"; fi

if ! [[ "$HIGH_TIER_ROUNDS" =~ ^[1-9][0-9]*$ ]]; then
  echo "FAIL: --high-tier-rounds must be a positive integer (got '$HIGH_TIER_ROUNDS')" >&2
  exit 2
fi

if [ "$USING_RELAY_JOB" -eq 1 ] && [ "$DRY_RUN" -eq 0 ] && [ "$AUTH_MODE" -eq 0 ]; then
  if [ "$(uname -s)" = "Darwin" ] && [ "${MACRODOC_CAFFEINATED:-0}" != "1" ] && [ -x /usr/bin/caffeinate ]; then
    echo "[cloud] Wrapping unattended relay job under /usr/bin/caffeinate -dims..."
    export MACRODOC_CAFFEINATED=1
    export MACRODOC_RELAY_JOB_ACTIVE="$RELAY_JOB_ACTIVE"
    exec /usr/bin/caffeinate -dims bash "$SCRIPT_DIR/run_colab_train.sh" "${ORIG_ARGS[@]+"${ORIG_ARGS[@]}"}"
  fi
fi

if [ -z "$CHUNK_SIZE" ]; then
  if [ "$SMOKE" -eq 1 ]; then CHUNK_SIZE="8"; else CHUNK_SIZE="256"; fi
fi
if [ -z "$MAX_HOURS" ]; then
  if [ "$SMOKE" -eq 1 ]; then MAX_HOURS="1"; else MAX_HOURS="20"; fi
fi

build_gpu_candidate_plan

assert_host_clean() {
  if [ -n "$REAL_HOME" ] && [ -e "$REAL_HOME/.config/colab-cli" ]; then
    echo "FAIL: host pollution detected at $REAL_HOME/.config/colab-cli" >&2
    return 1
  fi
}

run_colab() {
  local extra_flags=()
  if [ "$PUBLIC_API" = "1" ]; then
    extra_flags+=("--public-api")
  elif [ "$PUBLIC_API" = "0" ]; then
    extra_flags+=("--no-public-api")
  fi
  HOME="$COLAB_HOME" \
    XDG_CONFIG_HOME="$COLAB_HOME/.config" \
    XDG_DATA_HOME="$REPO_ROOT/.direnv/xdg/data" \
    XDG_CACHE_HOME="$REPO_ROOT/.direnv/cache/xdg" \
    PYTHONPATH="$PY_SRC_DIR${PYTHONPATH:+:$PYTHONPATH}" \
    PYTHON_KEYRING_BACKEND="macrodoc_dev.colab_host.colab_file_keyring.ColabFileKeyring" \
    MACRODOC_COLAB_TOKEN_FILE="$COLAB_TOKEN_FILE" \
    "$COLAB_BIN" "${extra_flags[@]+"${extra_flags[@]}"}" --auth oauth2 --config "$COLAB_CONFIG" "$@" 9>&-
}

if [ "$AUTH_MODE" -eq 1 ]; then
  if [ "$DRY_RUN" -eq 1 ]; then
    verify_keyring_isolation
    if [ -x "$COLAB_BIN" ]; then
      run_colab whoami --help > /dev/null
      run_colab usage --help > /dev/null
    fi
    assert_host_clean
    echo "[cloud-auth] --dry-run OK (UV_TOOL_DIR=$UV_TOOL_DIR, COLAB_HOME=$COLAB_HOME, token_file=$COLAB_TOKEN_FILE, config=$COLAB_CONFIG)"
    exit 0
  fi
  ensure_colab_cli
  run_colab whoami
  run_colab usage
  assert_host_clean
  echo "m-train cloud-auth PASSED (isolated under $COLAB_HOME)"
  exit 0
fi

if [ -n "$HARVEST_SESSION" ]; then
  run_colab_harvest_session
  exit 0
fi

build_and_verify_cleanroom_bundle

SESSION_NAME=""
SESSION_ENDPOINT=""
SESSION_BACKUP="$COLAB_STATE_DIR/session_backup.$$.json"
SESSION_CREATED=0
ALLOC_LOCK_FILE="$COLAB_STATE_DIR/.alloc.lockfile"
ALLOC_LOCK_HELD=0

acquire_alloc_lock() {
  local waited=0 lock_rc=0
  mkdir -p "$(dirname "$ALLOC_LOCK_FILE")"
  exec 9>> "$ALLOC_LOCK_FILE"
  while true; do
    set +e
    python3 - << 'PY'
import errno, fcntl, sys
try:
    fcntl.flock(9, fcntl.LOCK_EX | fcntl.LOCK_NB)
except OSError as exc:
    if exc.errno in (errno.EAGAIN, errno.EACCES, errno.EWOULDBLOCK):
        sys.exit(1)
    sys.exit(2)
PY
    lock_rc=$?
    set -e
    if [ "$lock_rc" -eq 0 ]; then
      ALLOC_LOCK_HELD=1
      return 0
    fi
    if [ "$lock_rc" -ne 1 ]; then
      echo "[cloud] WARN: allocation flock error (rc=$lock_rc); proceeding cautiously" >&2
      exec 9>&-
      return 0
    fi
    waited=$((waited + 1))
    if [ "$waited" -ge 120 ]; then
      echo "[cloud] WARN: allocation lock busy >120s; proceeding cautiously" >&2
      exec 9>&-
      return 0
    fi
    sleep 1
  done
}

release_alloc_lock() {
  if [ "$ALLOC_LOCK_HELD" -eq 1 ]; then
    exec 9>&-
    ALLOC_LOCK_HELD=0
  fi
}

cleanup_session() {
  if [ "$SESSION_CREATED" -eq 1 ] && [ -x "$COLAB_BIN" ]; then
    if [ -n "$SESSION_NAME" ]; then
      echo "[cloud] Stopping Colab session '$SESSION_NAME' to prevent GPU compute burn..." >&2
      run_colab stop -s "$SESSION_NAME" > /dev/null 2>&1 || true
    fi
    if [ -n "$SESSION_ENDPOINT" ]; then
      run_colab stop -s "$SESSION_ENDPOINT" > /dev/null 2>&1 || true
    fi
  fi
  release_alloc_lock
  rm -f "$SESSION_BACKUP" "$BUNDLE_TAR" > /dev/null 2>&1 || true
  if [ "$USING_RELAY_JOB" -eq 1 ] && [ -f "$RELAY_JOB_ACTIVE" ]; then
    mv -f "$RELAY_JOB_ACTIVE" "$RELAY_JOB_LAST" > /dev/null 2>&1 || true
  fi
  assert_host_clean || true
}
trap cleanup_session EXIT INT TERM

if [ "$DRY_RUN" -eq 1 ]; then
  run_colab_dry_run_checks \
    "${GPU_CANDIDATES[*]}" \
    "${HIGH_TIER_CANDS[*]:-none}" \
    "${FALLBACK_CANDS[*]:-none}" \
    "$CPU_ONLY_CAND"
  exit 0
fi

ensure_colab_cli

acquire_alloc_lock
if [ "$REAP_ORPHANS" -eq 1 ]; then
  cleanup_orphan_colab_assignments
fi

PRE_CU_RATE="$(probe_colab_pre_cu_rate)"

set +e
allocate_colab_gpu_session
alloc_pool_rc=$?
set -e
release_alloc_lock
if [ "$alloc_pool_rc" -ne 0 ]; then
  exit "$alloc_pool_rc"
fi

LIVE_CU_RATE="$(probe_colab_live_cu_rate "$PRE_CU_RATE")"

set +e
run_colab_supervised_pipeline "$SESSION_NAME" "$SELECTED_GPU" "$LIVE_CU_RATE"
exec_rc=$?
set -e

if [ "$exec_rc" -eq 43 ]; then
  # Preserve remote VM alive when pre-teardown lightweight sync failed or poll loop lost connectivity
  # so finished/paused checkpoints and outputs can be recovered via --harvest-session.
  SESSION_CREATED=0
  if [ -f "$SESSION_BACKUP" ]; then
    cp -f "$SESSION_BACKUP" "$COLAB_STATE_DIR/session_backup.${SESSION_NAME}.json"
    chmod 600 "$COLAB_STATE_DIR/session_backup.${SESSION_NAME}.json"
  fi
  echo "WARN: supervisor exited with code 43 (sync incomplete or poll lost); preserving Colab session '$SESSION_NAME' (NOT stopping VM)." >&2
  echo "Recover lightweight artifacts with: bash scripts/train/run_colab_train.sh --harvest-session \"$SESSION_NAME\"" >&2
  exit 43
fi

run_colab stop -s "$SESSION_NAME" > /dev/null 2>&1 || true
if [ -n "$SESSION_ENDPOINT" ]; then
  run_colab stop -s "$SESSION_ENDPOINT" > /dev/null 2>&1 || true
fi
rm -f "$SESSION_BACKUP" > /dev/null 2>&1 || true
SESSION_CREATED=0

echo "[cloud] Verifying post-stop Colab assignment cleanup..."
run_colab usage || true

if [ "$exec_rc" -eq 42 ]; then
  echo "[cloud] Session paused cleanly at watchdog/abort boundary (rc=42); resume cache saved under $RESUME_CACHE_DIR" >&2
  exit 42
fi
if [ "$exec_rc" -ne 0 ]; then
  echo "FAIL: remote Colab pipeline exited with code $exec_rc (see $COLAB_HOME/.config/colab-cli/history/${SESSION_NAME}.jsonl and $COLAB_HOME/.config/colab-cli/colab.log)" >&2
  exit "$exec_rc"
fi

run_local_post_cloud_verify
assert_host_clean
echo "m-train cloud PASSED -> $OUT_MODELS_DIR"
