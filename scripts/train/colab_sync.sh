#!/usr/bin/env bash
# SPDX-License-Identifier: MPL-2.0
# Sourced by scripts/train/run_colab_train.sh.
# Owns clean-room package bundle packaging/verification, dry-run static invariant checks,
# --harvest-session lightweight artifact recovery, and colab_supervisor sync/verification.

run_colab_harvest_session() {
  local harvest_args=() harvest_backup
  if [ "${DRY_RUN:-0}" -eq 1 ]; then
    python3 -m py_compile "${PY_SRC_DIR:-}/macrodoc_dev/colab_host/colab_supervisor.py"
    assert_host_clean
    echo "[cloud-harvest] --dry-run OK (session=${HARVEST_SESSION:-} public_api=${PUBLIC_API:-auto}; lightweight artifacts only, read-only, zero session teardown)"
    return 0
  fi
  ensure_colab_cli
  harvest_args=(
    "--colab-bin" "${COLAB_BIN:-}"
    "--colab-config" "${COLAB_CONFIG:-}"
    "--colab-home" "${COLAB_HOME:-}"
    "--colab-token-file" "${COLAB_TOKEN_FILE:-}"
    "--xdg-data-home" "${XDG_DATA_HOME:-}"
    "--xdg-cache-home" "${REPO_ROOT:-}/.direnv/cache/xdg"
    "--script-dir" "${PY_SRC_DIR:-}"
    "--repo-root" "${REPO_ROOT:-}"
    "--session-name" "${HARVEST_SESSION:-}"
    "--gpu-tier" "${GPU:-G4}"
    "--remote-root" "/content/macrodoc-cleanroom"
    "--out-models-dir" "${OUT_MODELS_DIR:-}"
    "--resume-cache-dir" "${RESUME_CACHE_DIR:-}"
    "--harvest-only"
  )
  if [ "${PUBLIC_API:-}" = "1" ]; then
    harvest_args+=("--public-api")
  fi
  harvest_backup="${COLAB_STATE_DIR:-}/session_backup.${HARVEST_SESSION:-}.json"
  if [ -f "$harvest_backup" ]; then
    harvest_args+=("--session-backup" "$harvest_backup")
  fi
  PYTHONPATH="${PY_SRC_DIR:-}${PYTHONPATH:+:$PYTHONPATH}" \
    python3 -u -m macrodoc_dev.colab_host.colab_supervisor "${harvest_args[@]}"
  assert_host_clean
}

build_and_verify_cleanroom_bundle() {
  local py_src="${PY_SRC_DIR:-}"
  local cleanroom_data="$py_src/macrodoc_dev/cleanroom/data"
  local tar_list entry clean_entry
  BUNDLE_FILE_COUNT=0

  if [ "${ASSET_CATALOG:-core}" = "expanded" ]; then
    if [ ! -f "$cleanroom_data/cc0_assets_expanded_2k.json" ] || [ ! -f "$cleanroom_data/cc0_assets_expanded_2k.sha256" ]; then
      echo "FAIL: --asset-catalog expanded requires cc0_assets_expanded_2k.{json,sha256}; run 'm-train assets --res 2k --sync-catalog' first" >&2
      exit 1
    fi
  fi

  local -a bundle_entries=(
    "macrodoc_dev/__init__.py"
    "macrodoc_dev/paths.py"
    "macrodoc_dev/blender.py"
  )
  while IFS= read -r rel; do
    bundle_entries+=("$rel")
  done < <(
    cd "$py_src" || exit 1
    find macrodoc_dev/cleanroom -type f \
      ! -path '*/__pycache__/*' \
      ! -name '*.pyc' \
      ! -name '.*' \
      | sort
  )
  BUNDLE_FILE_COUNT="${#bundle_entries[@]}"

  if [ "${DRY_RUN:-0}" -eq 1 ]; then
    BUNDLE_TAR="$(mktemp "${COLAB_STATE_DIR:-}/dryrun_bundle.XXXXXX")"
  else
    BUNDLE_TAR="${COLAB_STATE_DIR:-}/cleanroom_bundle.$$.tar.gz"
  fi

  # Package strictly allowlisted clean-room package files (zero vault data, keys, host-only code, .onnx, or .gguf).
  COPYFILE_DISABLE=1 tar -czf "$BUNDLE_TAR" -C "$py_src" "${bundle_entries[@]}"

  tar_list="$(tar -tzf "$BUNDLE_TAR")"
  while IFS= read -r entry; do
    clean_entry="${entry#./}"
    [ -z "$clean_entry" ] && continue
    case "$clean_entry" in
      macrodoc_dev/__init__.py | macrodoc_dev/paths.py | macrodoc_dev/blender.py) ;;
      macrodoc_dev/cleanroom/__init__.py) ;;
      macrodoc_dev/cleanroom/core/*.py | macrodoc_dev/cleanroom/blender/*.py | macrodoc_dev/cleanroom/train/*.py | macrodoc_dev/cleanroom/colab/*.py) ;;
      macrodoc_dev/cleanroom/data/*.sha256 | macrodoc_dev/cleanroom/data/*.json) ;;
      *)
        echo "FAIL: unexpected entry '$clean_entry' in clean-room bundle" >&2
        exit 1
        ;;
    esac
  done <<< "$tar_list"
}

run_colab_dry_run_checks() {
  local gpus_str="$1"
  local eff_hi="$2"
  local eff_fb="$3"
  local cpu_only="$4"
  local unpack_tmp exec_help py_file
  local py_src="${PY_SRC_DIR:-}"
  local remote_py="$py_src/macrodoc_dev/cleanroom/colab/remote_colab_pipeline.py"
  local sup_py="$py_src/macrodoc_dev/colab_host/colab_supervisor.py"

  unpack_tmp="$(mktemp -d "${COLAB_STATE_DIR:-}/dryrun.XXXXXX")"
  tar -xzf "$BUNDLE_TAR" -C "$unpack_tmp"
  while IFS= read -r py_file; do
    python3 -m py_compile "$py_file"
  done < <(find "$unpack_tmp" -type f -name '*.py' | sort)
  python3 -m py_compile "$sup_py"
  PYTHONPATH="$unpack_tmp" python3 -B -m macrodoc_dev.cleanroom.colab.remote_colab_pipeline --help > /dev/null
  rm -rf "$unpack_tmp"

  grep -q 'trap cleanup_session EXIT INT TERM' "${SCRIPT_DIR:-}/run_colab_train.sh"
  grep -q 'caffeinate -dims' "${SCRIPT_DIR:-}/run_colab_train.sh"
  grep -q 'relay_job.json' "${SCRIPT_DIR:-}/run_colab_train.sh"
  grep -q 'relay.abort' "$sup_py"
  grep -q -- '--auth oauth2' "${SCRIPT_DIR:-}/run_colab_train.sh"
  grep -q 'whoami' "${SCRIPT_DIR:-}/run_colab_train.sh"
  grep -q 'usage' "${SCRIPT_DIR:-}/run_colab_train.sh"
  if grep -Eq '(^|[[:space:]])(colab|run_colab)[[:space:]]+ssh([[:space:]]|$)' \
    "${SCRIPT_DIR:-}/run_colab_train.sh" \
    "${SCRIPT_DIR:-}/colab_gpu_pool.sh" \
    "${SCRIPT_DIR:-}/colab_sync.sh" \
    "$sup_py"; then
    echo "FAIL: forbidden SSH transport detected in Colab scripts or colab_supervisor.py" >&2
    exit 1
  fi
  grep -q '6a93f1316ea794dec3027129fbc05f48b368184be25a8f993dd0301a6020a204' "$remote_py"
  grep -q 'a6d077d0a95eed5a2eba715b2dae06be954f624ccbf85758a03f389ded33118c' "$remote_py"
  grep -q "filter='data'" "$sup_py"
  grep -q 'stderr=subprocess.STDOUT' "$sup_py"
  python3 - "$py_src" "${SCRIPT_DIR:-}" << 'PY'
import ast
import pathlib
import sys

py_src = pathlib.Path(sys.argv[1])
sdir = pathlib.Path(sys.argv[2])
remote_py = py_src / "macrodoc_dev" / "cleanroom" / "colab" / "remote_colab_pipeline.py"
tree = ast.parse(remote_py.read_text(encoding="utf-8"))
probe_src = None
for node in tree.body:
    if isinstance(node, ast.Assign):
        for target in node.targets:
            if isinstance(target, ast.Name) and target.id == "BLENDER_GPU_PROBE":
                probe_src = ast.literal_eval(node.value)
assert isinstance(probe_src, str) and "OPTIX" in probe_src, "Missing BLENDER_GPU_PROBE string"
ast.parse(probe_src)

scan_files = (
    list((py_src / "macrodoc_dev" / "cleanroom").rglob("*.py"))
    + list((py_src / "macrodoc_dev" / "colab_host").rglob("*.py"))
    + list(sdir.glob("*.sh"))
)
for p in scan_files:
    txt = p.read_text(encoding="utf-8")
    for idx, line in enumerate(txt.splitlines(), 1):
        if "extractall(" in line and "filter=" not in line:
            if p.name in ("run_colab_train.sh", "colab_sync.sh"):
                lines = txt.splitlines()
                prev_ctx = "\n".join(lines[max(0, idx - 4) : idx])
                if 'filter="data"' in prev_ctx:
                    continue
            raise SystemExit(f"FAIL: unguarded extractall() in {p.name}:{idx}: {line.strip()}")
PY
  verify_keyring_isolation
  if [ -x "${COLAB_BIN:-}" ]; then
    run_colab --help > /dev/null
    exec_help="$(run_colab exec --help)"
    grep -q -- '--timeout' <<< "$exec_help"
  fi
  assert_host_clean
  echo "m-train cloud --dry-run PASSED (stage=${STAGE:-all} gpus=${gpus_str} high_tier=[${eff_hi}] fallback=[${eff_fb}] cpu_only=${cpu_only} high_mem=${HIGH_MEM:-auto} public_api=${PUBLIC_API:-auto} high_tier_rounds=${HIGH_TIER_ROUNDS:-3} allow_l4_fallback=${ALLOW_L4_FALLBACK:-1} docs=${DOCS:-4000} scenes=${SCENES:-12000} samples=${SAMPLES:-24} workers=${WORKERS:-auto} chunk_size=${CHUNK_SIZE:-256} chunk_range=${CHUNK_START:-0}:${CHUNK_END:-all} distill=${DISTILL_TEACHER:-0} qat=${QAT:-0} docseg_ch=${DOCSEG_INPUT_CHANNELS:-4} precision=${EXPORT_PRECISION:-both} catalog=${ASSET_CATALOG:-core} resume=${RESUME:-1} max_hours=${MAX_HOURS:-20} smoke=${SMOKE:-0} docseg_ep=${DOCSEG_EPOCHS:-auto} uvdoc_ep=${UVDOC_EPOCHS:-auto} bundle=${BUNDLE_FILE_COUNT} files)"
}

run_colab_supervised_pipeline() {
  local session_name="$1"
  local selected_gpu="$2"
  local live_cu_rate="${3:-}"
  local remote_root="/content/macrodoc-cleanroom"
  local remote_out="$remote_root/out"
  local remote_state="$remote_root/state"
  local pipeline_args=() sup_args=() exec_rc=0

  pipeline_args=(
    "--work-dir" "$remote_root"
    "--out-dir" "$remote_out"
    "--state-dir" "$remote_state"
    "--gpu" "$selected_gpu"
    "--docs" "${DOCS:-4000}"
    "--scenes" "${SCENES:-12000}"
    "--samples" "${SAMPLES:-24}"
    "--workers" "${WORKERS:-auto}"
    "--chunk-size" "${CHUNK_SIZE:-256}"
    "--compress-level" "${COMPRESS_LEVEL:-1}"
    "--max-hours" "${MAX_HOURS:-20}"
    "--stage" "${STAGE:-all}"
    "--docseg-input-channels" "${DOCSEG_INPUT_CHANNELS:-4}"
    "--export-precision" "${EXPORT_PRECISION:-both}"
    "--asset-catalog" "${ASSET_CATALOG:-core}"
  )
  [ -n "$live_cu_rate" ] && pipeline_args+=("--cu-rate" "$live_cu_rate")
  [ -n "${CHUNK_START:-}" ] && pipeline_args+=("--chunk-start" "${CHUNK_START}")
  [ -n "${CHUNK_END:-}" ] && pipeline_args+=("--chunk-end" "${CHUNK_END}")
  [ -n "${COMPILE_FLAG:-}" ] && pipeline_args+=("${COMPILE_FLAG}")
  [ -n "${PACKED_CACHE_FLAG:-}" ] && pipeline_args+=("${PACKED_CACHE_FLAG}")
  if [ "${DISTILL_TEACHER:-0}" -eq 1 ]; then
    pipeline_args+=("--distill-teacher")
  else
    pipeline_args+=("--no-distill-teacher")
  fi
  if [ "${QAT:-0}" -eq 1 ]; then
    pipeline_args+=("--qat")
  else
    pipeline_args+=("--no-qat")
  fi
  if [ "${RESUME:-1}" -eq 1 ]; then
    pipeline_args+=("--resume")
  else
    pipeline_args+=("--no-resume")
  fi
  if [ "${SMOKE:-0}" -eq 1 ]; then
    pipeline_args+=("--smoke")
  fi
  if [ "${CLOUD_GATES:-0}" -eq 1 ]; then
    pipeline_args+=("--cloud-gates")
  fi
  if [ "${RESPECT_COUNTS:-0}" -eq 1 ]; then
    pipeline_args+=("--respect-counts")
  fi
  [ -n "${DOCSEG_EPOCHS:-}" ] && pipeline_args+=("--docseg-epochs" "${DOCSEG_EPOCHS}")
  [ -n "${DOCSEG_TEACHER_EPOCHS:-}" ] && pipeline_args+=("--docseg-teacher-epochs" "${DOCSEG_TEACHER_EPOCHS}")
  [ -n "${DOCSEG_QAT_EPOCHS:-}" ] && pipeline_args+=("--docseg-qat-epochs" "${DOCSEG_QAT_EPOCHS}")
  [ -n "${DOCSEG_BATCH_SIZE:-}" ] && pipeline_args+=("--docseg-batch-size" "${DOCSEG_BATCH_SIZE}")
  [ -n "${DOCSEG_LR:-}" ] && pipeline_args+=("--docseg-lr" "${DOCSEG_LR}")
  [ -n "${UVDOC_EPOCHS:-}" ] && pipeline_args+=("--uvdoc-epochs" "${UVDOC_EPOCHS}")
  [ -n "${UVDOC_TEACHER_EPOCHS:-}" ] && pipeline_args+=("--uvdoc-teacher-epochs" "${UVDOC_TEACHER_EPOCHS}")
  [ -n "${UVDOC_QAT_EPOCHS:-}" ] && pipeline_args+=("--uvdoc-qat-epochs" "${UVDOC_QAT_EPOCHS}")
  [ -n "${UVDOC_BATCH_SIZE:-}" ] && pipeline_args+=("--uvdoc-batch-size" "${UVDOC_BATCH_SIZE}")
  [ -n "${UVDOC_LR:-}" ] && pipeline_args+=("--uvdoc-lr" "${UVDOC_LR}")

  sup_args=(
    "--colab-bin" "${COLAB_BIN:-}"
    "--colab-config" "${COLAB_CONFIG:-}"
    "--colab-home" "${COLAB_HOME:-}"
    "--colab-token-file" "${COLAB_TOKEN_FILE:-}"
    "--xdg-data-home" "${XDG_DATA_HOME:-}"
    "--xdg-cache-home" "${REPO_ROOT:-}/.direnv/cache/xdg"
    "--script-dir" "${PY_SRC_DIR:-}"
    "--repo-root" "${REPO_ROOT:-}"
    "--session-name" "$session_name"
    "--gpu-tier" "$selected_gpu"
    "--remote-root" "$remote_root"
    "--bundle-tar" "$BUNDLE_TAR"
    "--out-models-dir" "${OUT_MODELS_DIR:-}"
    "--resume-cache-dir" "${RESUME_CACHE_DIR:-}"
    "--session-backup" "${SESSION_BACKUP:-}"
    "--stage" "${STAGE:-all}"
  )
  if [ "${RESUME:-1}" -eq 1 ]; then
    sup_args+=("--resume")
  fi
  if [ -n "$live_cu_rate" ]; then
    sup_args+=("--cu-rate" "$live_cu_rate")
  fi
  if [ "${PUBLIC_API:-}" = "1" ]; then
    sup_args+=("--public-api")
  fi

  echo "[cloud] Supervising detached remote_colab_pipeline inside '$session_name' (GPU=$selected_gpu, stage=${STAGE:-all})..."
  set +e
  PYTHONPATH="${PY_SRC_DIR:-}${PYTHONPATH:+:$PYTHONPATH}" \
    python3 -u -m macrodoc_dev.colab_host.colab_supervisor "${sup_args[@]}" -- "${pipeline_args[@]}"
  exec_rc=$?
  set -e
  return "$exec_rc"
}

run_local_post_cloud_verify() {
  local verify_args=()
  if [ "${STAGE:-all}" = "render" ] || [ "${STAGE:-all}" = "corpus" ] || [ "${STAGE:-all}" = "patch-labels" ]; then
    return 0
  fi
  echo "[cloud] Running local M5 Pro Rust mesh + ORT Level3 verification on downloaded ONNX weights..."
  verify_args=("--model-dir" "${OUT_MODELS_DIR:-}")
  if [ -f "${OUT_MODELS_DIR:-}/val_holdout/chunks/chunk_000000.manifest.json" ]; then
    verify_args+=("--data-dir" "${OUT_MODELS_DIR:-}/val_holdout")
  fi
  if [ "${SMOKE:-0}" -eq 1 ] && [ "${CLOUD_GATES:-0}" -eq 0 ]; then
    verify_args+=("--smoke")
  else
    verify_args+=("--cloud-gates")
  fi
  m-train verify "${verify_args[@]}"
}
