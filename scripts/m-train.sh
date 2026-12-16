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

export TMPDIR="$REPO_ROOT/.direnv/cache/blender/tmp"
mkdir -p "$TMPDIR"

SUBCMD="${1:-}"
if [ -z "$SUBCMD" ]; then
  echo "Usage: m-train {setup|assets|corpus|parity|render|docseg|uvdoc|verify|eval-holdout|cloud-auth|cloud|clean} [args...]" >&2
  exit 2
fi
shift

case "$SUBCMD" in
  setup)
    bash "$REPO_ROOT/scripts/train/setup_ml_env.sh" "$@"
    ;;
  assets)
    macrodoc_py cleanroom assets "$@"
    ;;
  corpus)
    macrodoc_py cleanroom corpus "$@"
    ;;
  parity)
    macrodoc_py cleanroom parity "$@"
    ;;
  render)
    use_direct_blender=0
    for arg in "$@"; do
      if [ "$arg" = "--validate-geometry" ]; then
        use_direct_blender=1
        break
      fi
    done
    if [ "$use_direct_blender" -eq 1 ]; then
      macrodoc_py cleanroom render-blender "$@"
    else
      macrodoc_py cleanroom render-pool "$@"
    fi
    ;;
  docseg)
    macrodoc_py cleanroom docseg "$@"
    ;;
  uvdoc)
    macrodoc_py cleanroom uvdoc "$@"
    ;;
  verify)
    docseg_args=(--verify)
    uvdoc_args=(--verify)
    model_dir="$REPO_ROOT/.direnv/models/trained/core-cv"
    has_force_fp16=0
    while [ "$#" -gt 0 ]; do
      case "$1" in
        --data-dir)
          if [ "$#" -lt 2 ]; then
            echo "FAIL: --data-dir requires an argument" >&2
            exit 2
          fi
          docseg_args+=(--data-dir "$2")
          uvdoc_args+=(--data-dir "$2")
          shift 2
          ;;
        --data-dir=*)
          docseg_args+=("$1")
          uvdoc_args+=("$1")
          shift
          ;;
        --model-dir)
          if [ "$#" -lt 2 ]; then
            echo "FAIL: --model-dir requires an argument" >&2
            exit 2
          fi
          model_dir="$2"
          docseg_args+=(--out-onnx "$model_dir/mobilenetv4_docseg_320.onnx")
          uvdoc_args+=(--out-onnx "$model_dir/uvdoc_crease_65x45.onnx")
          shift 2
          ;;
        --model-dir=*)
          model_dir="${1#--model-dir=}"
          docseg_args+=(--out-onnx "$model_dir/mobilenetv4_docseg_320.onnx")
          uvdoc_args+=(--out-onnx "$model_dir/uvdoc_crease_65x45.onnx")
          shift
          ;;
        --out-onnx)
          if [ "$#" -lt 2 ]; then
            echo "FAIL: --out-onnx requires an argument" >&2
            exit 2
          fi
          echo "WARN: ignoring --out-onnx in multi-model 'm-train verify' (use --model-dir instead)" >&2
          shift 2
          ;;
        --out-onnx=*)
          echo "WARN: ignoring --out-onnx in multi-model 'm-train verify' (use --model-dir instead)" >&2
          shift
          ;;
        --smoke)
          docseg_args+=(--smoke)
          uvdoc_args+=(--smoke)
          shift
          ;;
        --force-fp16-pivot)
          uvdoc_args+=(--force-fp16-pivot)
          has_force_fp16=1
          shift
          ;;
        --cloud-gates)
          docseg_args+=(--cloud-gates)
          uvdoc_args+=(--cloud-gates)
          shift
          ;;
        *)
          echo "FAIL: unsupported flag '$1' for m-train verify (supported: --data-dir, --model-dir, --smoke, --force-fp16-pivot, --cloud-gates)" >&2
          exit 2
          ;;
      esac
    done
    if [ "$has_force_fp16" -eq 0 ] && [ -f "$model_dir/validation_report.json" ]; then
      if jq -e '.uvdoc_crease_65x45.precision == "fp16"' "$model_dir/validation_report.json" > /dev/null 2>&1; then
        uvdoc_args+=(--force-fp16-pivot)
      fi
    fi
    macrodoc_py cleanroom docseg "${docseg_args[@]}"
    macrodoc_py cleanroom uvdoc "${uvdoc_args[@]}"
    ;;
  eval-holdout)
    macrodoc_py cleanroom eval-holdout "$@"
    ;;
  cloud-auth)
    bash "$REPO_ROOT/scripts/train/run_colab_train.sh" --auth "$@"
    ;;
  cloud)
    bash "$REPO_ROOT/scripts/train/run_colab_train.sh" "$@"
    ;;
  clean)
    rm -rf \
      "$REPO_ROOT/.direnv/datasets" \
      "$REPO_ROOT/.direnv/models/trained" \
      "$REPO_ROOT/.direnv/cache/blender" \
      "$REPO_ROOT/.direnv/cache/colab-cli" \
      "$REPO_ROOT/.direnv/cache/colab-home" \
      "$REPO_ROOT/.direnv/xdg" \
      "$REPO_ROOT/.direnv/ml-venv" \
      "$REPO_ROOT/.direnv/tools/blender" \
      "$REPO_ROOT/.direnv/tools/uv-tools"
    echo "m-train clean PASSED"
    ;;
  *)
    echo "Usage: m-train {setup|assets|corpus|parity|render|docseg|uvdoc|verify|eval-holdout|cloud-auth|cloud|clean} [args...]" >&2
    exit 2
    ;;
esac
