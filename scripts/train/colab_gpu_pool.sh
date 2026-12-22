#!/usr/bin/env bash
# SPDX-License-Identifier: MPL-2.0
# Sourced by scripts/train/run_colab_train.sh.
# Owns OAuth keyring isolation verification, hermetic google-colab-cli bootstrap,
# GPU tier candidate planning, Compute Unit (CU) rate probing, orphan assignment
# reaping, and multi-round high-mem / fallback Colab GPU allocation.

verify_keyring_isolation() {
  python3 -m py_compile "${PY_SRC_DIR:-}/macrodoc_dev/colab_host/colab_file_keyring.py"
  [ -x "${COLAB_PYTHON:-}" ] || return 0
  local probe_dir
  probe_dir="$(mktemp -d "${COLAB_STATE_DIR:-}/keyring-probe.XXXXXX")"
  local probe_token="$probe_dir/tokens/oauth_token.json"
  HOME="${COLAB_HOME:-}" \
    XDG_CONFIG_HOME="${COLAB_HOME:-}/.config" \
    PYTHONPATH="${PY_SRC_DIR:-}${PYTHONPATH:+:$PYTHONPATH}" \
    PYTHON_KEYRING_BACKEND="macrodoc_dev.colab_host.colab_file_keyring.ColabFileKeyring" \
    MACRODOC_COLAB_TOKEN_FILE="$probe_token" \
    "${COLAB_PYTHON:-}" - << 'PY'
import os
import stat
from pathlib import Path
import keyring

kr = keyring.get_keyring()
assert type(kr).__name__ == "ColabFileKeyring", f"Unexpected keyring backend: {type(kr)}"

token_path = Path(os.environ["MACRODOC_COLAB_TOKEN_FILE"])
keyring.set_password("google-colab-cli", "oauth_token", '{"token":"dry-run-probe"}')
assert keyring.get_password("google-colab-cli", "oauth_token") == '{"token":"dry-run-probe"}'
dir_mode = stat.S_IMODE(token_path.parent.stat().st_mode)
file_mode = stat.S_IMODE(token_path.stat().st_mode)
assert dir_mode == 0o700, f"Expected 0700 token dir mode, got {oct(dir_mode)}"
assert file_mode == 0o600, f"Expected 0600 token file mode, got {oct(file_mode)}"
keyring.delete_password("google-colab-cli", "oauth_token")
assert keyring.get_password("google-colab-cli", "oauth_token") is None
PY
  rm -rf "$probe_dir"
}

ensure_colab_cli() {
  if [ ! -x "${COLAB_BIN:-}" ]; then
    command -v uv > /dev/null 2>&1 || {
      echo "FAIL: 'uv' not found in PATH" >&2
      exit 1
    }
    # renovate: datasource=pypi depName=google-colab-cli
    local version="0.8.1"
    echo "[cloud] Installing google-colab-cli==$version hermetically into ${UV_TOOL_DIR:-} ..."
    uv tool install --force "google-colab-cli==$version"
  fi
  if [ ! -x "${COLAB_BIN:-}" ]; then
    echo "FAIL: expected colab binary missing at ${COLAB_BIN:-}" >&2
    exit 1
  fi
}

validate_gpu_tier() {
  case "$1" in
    G4 | H100 | A100 | L4 | T4 | NONE) ;;
    *)
      echo "FAIL: unsupported GPU tier '$1' (allowed: G4, H100, A100, L4, T4, NONE)" >&2
      exit 2
      ;;
  esac
}

add_gpu_candidate() {
  local cand="$1"
  local existing
  [ -z "$cand" ] && return 0
  validate_gpu_tier "$cand"
  for existing in "${GPU_CANDIDATES[@]+"${GPU_CANDIDATES[@]}"}"; do
    if [ "$existing" = "$cand" ]; then
      return 0
    fi
  done
  GPU_CANDIDATES+=("$cand")
}

build_gpu_candidate_plan() {
  local gpu_val="${GPU:-G4}"
  local gpu_fb="${GPU_FALLBACK:-}"
  local gpu_explicit="${GPU_EXPLICIT:-0}"
  local gpu_fb_explicit="${GPU_FALLBACK_EXPLICIT:-0}"
  local stage_val="${STAGE:-all}"
  local allow_l4="${ALLOW_L4_FALLBACK:-1}"
  local _part _trimmed cand_gpu
  local _fallback_parts=()

  if [ "$gpu_explicit" -eq 0 ] && [ "$gpu_fb_explicit" -eq 0 ]; then
    if [ "$stage_val" = "corpus" ] || [ "$stage_val" = "patch-labels" ]; then
      gpu_val="NONE"
      gpu_fb=""
    else
      gpu_fb="G4,H100,A100,L4"
    fi
  fi

  GPU_CANDIDATES=()
  if [ "$gpu_explicit" -eq 1 ]; then
    add_gpu_candidate "$gpu_val"
  fi

  if [ -n "$gpu_fb" ]; then
    IFS=',' read -r -a _fallback_parts <<< "$gpu_fb"
    for _part in "${_fallback_parts[@]}"; do
      _trimmed="$(printf '%s' "$_part" | tr -d '[:space:]')"
      add_gpu_candidate "$_trimmed"
    done
  elif [ "$gpu_explicit" -eq 0 ]; then
    add_gpu_candidate "$gpu_val"
  fi

  if [ "${#GPU_CANDIDATES[@]}" -eq 0 ]; then
    echo "FAIL: empty GPU candidate list" >&2
    exit 2
  fi

  HIGH_TIER_CANDS=()
  FALLBACK_CANDS=()
  CPU_ONLY_CAND=0
  for cand_gpu in "${GPU_CANDIDATES[@]}"; do
    case "$cand_gpu" in
      NONE) CPU_ONLY_CAND=1 ;;
      G4 | H100 | A100) HIGH_TIER_CANDS+=("$cand_gpu") ;;
      L4 | T4)
        if [ "$allow_l4" -eq 1 ] || { [ "$gpu_explicit" -eq 1 ] && [ "$gpu_val" = "$cand_gpu" ]; }; then
          FALLBACK_CANDS+=("$cand_gpu")
        fi
        ;;
    esac
  done

  if [ "$CPU_ONLY_CAND" -eq 0 ] && [ "${#HIGH_TIER_CANDS[@]}" -eq 0 ] && [ "${#FALLBACK_CANDS[@]}" -eq 0 ]; then
    echo "FAIL: no eligible GPU candidates remain after applying --no-l4-fallback" >&2
    exit 2
  fi
}

cleanup_orphan_colab_assignments() {
  local sess_out line ep
  if [ ! -x "${COLAB_BIN:-}" ]; then
    return 0
  fi
  sess_out="$(run_colab sessions 2> /dev/null || true)"
  while IFS= read -r line; do
    case "$line" in
      "[?] "*)
        ep="${line#\[?\] }"
        ep="${ep%% *}"
        if [ -n "$ep" ]; then
          echo "[cloud] Reaping orphaned Colab assignment '$ep' to prevent GPU burn..." >&2
          run_colab stop -s "$ep" > /dev/null 2>&1 || true
        fi
        ;;
    esac
  done <<< "$sess_out"
}

probe_colab_pre_cu_rate() {
  local usage_out="" usage_rc=0
  echo "[cloud] Checking Colab Compute Unit balance & active assignments..." >&2
  set +e
  usage_out="$(run_colab usage 2>&1)"
  usage_rc=$?
  set -e
  if [ "$usage_rc" -eq 0 ]; then
    printf '%s\n' "$usage_out" >&2
    if printf '%s' "$usage_out" | grep -qiE '(Current balance|Paid Compute Units):[[:space:]]*0(\.0+)?([[:space:]]|$)'; then
      echo "[cloud] WARN: Compute Units balance appears to be 0; continuing with Colab tier probe..." >&2
    fi
    python3 - "$usage_out" << 'PY'
import re, sys
m = re.search(r"Usage rate:\s*([0-9]+(?:\.[0-9]+)?)\s*/hr", sys.argv[1], re.IGNORECASE)
if m:
    val = float(m.group(1))
    if val > 0.0:
        print(f"{val:.4f}")
PY
  else
    echo "[cloud] WARN: colab usage pre-flight check returned exit $usage_rc (continuing cautiously)" >&2
  fi
}

probe_colab_live_cu_rate() {
  local pre_cu_rate="${1:-}"
  local post_usage_out="" post_usage_rc=0 live_rate=""
  set +e
  post_usage_out="$(run_colab usage 2>&1)"
  post_usage_rc=$?
  set -e
  if [ "$post_usage_rc" -eq 0 ]; then
    live_rate="$(python3 - "$post_usage_out" "$pre_cu_rate" << 'PY'
import re, sys
txt = sys.argv[1]
pre_raw = sys.argv[2].strip()
m_rate = re.search(r"Usage rate:\s*([0-9]+(?:\.[0-9]+)?)\s*/hr", txt, re.IGNORECASE)
m_cnt = re.search(r"Active assignments:\s*([0-9]+)", txt, re.IGNORECASE)
if m_rate:
    post_rate = float(m_rate.group(1))
    active_cnt = int(m_cnt.group(1)) if m_cnt else 1
    if active_cnt <= 1:
        val = post_rate
    elif pre_raw:
        val = max(0.0, post_rate - float(pre_raw))
    else:
        val = -1.0
    if val > 0.0:
        print(f"{val:.4f}")
PY
    )"
    if [ -n "$live_rate" ]; then
      echo "[cloud] Live Colab per-session billing rate detected: ${live_rate} CU/hr" >&2
      printf '%s\n' "$live_rate"
    fi
  fi
}

try_alloc_session() {
  local cand_gpu="$1"
  local use_hm="$2"
  local round_label="$3"
  local cand_lower cand_session alloc_out alloc_rc
  local new_args=()
  cand_lower="$(printf '%s' "$cand_gpu" | tr '[:upper:]' '[:lower:]')"
  if [ "$cand_gpu" = "NONE" ]; then
    cand_session="macrodoc-cpu-$$"
    new_args=("new" "-s" "$cand_session")
  else
    cand_session="macrodoc-${cand_lower}-$$"
    new_args=("new" "-s" "$cand_session" "--gpu" "$cand_gpu")
  fi
  if [ "$use_hm" = "1" ]; then
    new_args+=("--high-mem")
  fi
  echo "[cloud] Attempting Colab session '$cand_session' (tier=$cand_gpu high_mem=$use_hm public_api=${PUBLIC_API:-auto} round=$round_label)..."
  set +e
  alloc_out="$(COLAB_CLI_ASSIGN_RETRIES=1 COLAB_CLI_RETRY_BACKOFF=3 run_colab "${new_args[@]}" 2>&1)"
  alloc_rc=$?
  set -e
  if [ "$alloc_rc" -eq 0 ]; then
    printf '%s\n' "$alloc_out"
    SESSION_NAME="$cand_session"
    SELECTED_GPU="$cand_gpu"
    SESSION_CREATED=1
    SESSION_ENDPOINT="$(python3 - "${COLAB_CONFIG:-}" "$SESSION_NAME" "${SESSION_BACKUP:-}" << 'PY'
import json, os, sys
from pathlib import Path
cfg_p, sname, bkp_p = Path(sys.argv[1]), sys.argv[2], Path(sys.argv[3])
data = json.loads(cfg_p.read_text(encoding="utf-8")) if cfg_p.is_file() else {}
entry = data.get(sname)
if isinstance(entry, dict):
    bkp_p.write_text(json.dumps(entry, indent=2), encoding="utf-8")
    os.chmod(bkp_p, 0o600)
    print(entry.get("endpoint", ""))
PY
    )"
    sleep 8
    return 0
  fi
  printf '%s\n' "$alloc_out" >&2
  if printf '%s' "$alloc_out" | grep -qiE 'HTTP (412|429|500|502|503|504)|too many requests|internal server error|bad gateway|service unavailable|gateway timeout|rate limit|readtimeout|connection reset|remote end closed|capacity|unavailable|not available|precondition failed|timed out|rejected accelerator|cannot assign|failed to assign|quota|no backend|denied'; then
    LAST_RETRYABLE_RC=$alloc_rc
    return 1
  fi
  echo "FAIL: non-retryable colab session allocation error for tier '$cand_gpu'" >&2
  exit "$alloc_rc"
}

allocate_colab_gpu_session() {
  local high_mem="${HIGH_MEM:-auto}"
  local high_tier_rounds="${HIGH_TIER_ROUNDS:-3}"
  local hm_cpu attempt_round cand_gpu base_s jitter_s

  SESSION_NAME=""
  SESSION_ENDPOINT=""
  SESSION_CREATED=0
  SELECTED_GPU=""
  LAST_RETRYABLE_RC=1

  if [ "$CPU_ONLY_CAND" -eq 1 ] && [ "${#HIGH_TIER_CANDS[@]}" -eq 0 ] && [ "${#FALLBACK_CANDS[@]}" -eq 0 ]; then
    hm_cpu="0"
    if [ "$high_mem" = "1" ]; then hm_cpu="1"; fi
    for attempt_round in 1 2; do
      if try_alloc_session "NONE" "$hm_cpu" "cpu-${attempt_round}"; then
        break
      fi
      sleep $((3 + RANDOM % 5))
    done
  else
    # Phase 1: Multi-round high-tier probe (G4/H100/A100 with --high-mem first) before optional L4 fallback.
    if [ "${#HIGH_TIER_CANDS[@]}" -gt 0 ]; then
      for ((attempt_round = 1; attempt_round <= high_tier_rounds; attempt_round++)); do
        for cand_gpu in "${HIGH_TIER_CANDS[@]}"; do
          if [ "$high_mem" = "1" ] || [ "$high_mem" = "auto" ]; then
            if try_alloc_session "$cand_gpu" "1" "hi-${attempt_round}"; then
              break 2
            fi
          fi
          if [ "$high_mem" = "0" ] || [ "$high_mem" = "auto" ]; then
            if try_alloc_session "$cand_gpu" "0" "hi-${attempt_round}-std"; then
              break 2
            fi
          fi
          echo "[cloud] WARN: high-tier GPU '$cand_gpu' transiently unavailable; trying next candidate..." >&2
        done
        if [ "$attempt_round" -lt "$high_tier_rounds" ]; then
          base_s=$((4 * (1 << (attempt_round - 1))))
          jitter_s=$((base_s + RANDOM % (base_s + 1)))
          echo "[cloud] High-tier GPUs (${HIGH_TIER_CANDS[*]}) unavailable in round ${attempt_round}/${high_tier_rounds}; retrying after ${jitter_s}s backoff..." >&2
          sleep "$jitter_s"
        fi
      done
    fi

    # Phase 2: Optional L4/T4 fallback only after exhausting high-tier rounds.
    if [ "$SESSION_CREATED" -ne 1 ] && [ "${#FALLBACK_CANDS[@]}" -gt 0 ]; then
      echo "[cloud] Falling back to secondary GPU pool (${FALLBACK_CANDS[*]})..." >&2
      for attempt_round in 1 2; do
        for cand_gpu in "${FALLBACK_CANDS[@]}"; do
          if [ "$cand_gpu" = "T4" ]; then
            if [ "$high_mem" = "1" ] || [ "$high_mem" = "auto" ]; then
              if try_alloc_session "$cand_gpu" "1" "fb-${attempt_round}"; then
                break 2
              fi
            fi
            if [ "$high_mem" = "0" ] || [ "$high_mem" = "auto" ]; then
              if try_alloc_session "$cand_gpu" "0" "fb-${attempt_round}-std"; then
                break 2
              fi
            fi
          else
            if try_alloc_session "$cand_gpu" "0" "fb-${attempt_round}"; then
              break 2
            fi
          fi
          echo "[cloud] WARN: fallback GPU '$cand_gpu' unavailable; trying next..." >&2
        done
        if [ "$attempt_round" -eq 1 ]; then
          sleep $((5 + RANDOM % 8))
        fi
      done
    fi
  fi

  if [ "$SESSION_CREATED" -ne 1 ] || [ -z "$SELECTED_GPU" ] || [ -z "$SESSION_NAME" ]; then
    echo "FAIL: exhausted GPU candidates (${GPU_CANDIDATES[*]}) without obtaining a Colab runtime" >&2
    return "$LAST_RETRYABLE_RC"
  fi
  if [ -n "$SESSION_ENDPOINT" ]; then
    echo "[cloud] Acquired Colab session '$SESSION_NAME' (GPU=$SELECTED_GPU endpoint=$SESSION_ENDPOINT)"
  fi
  return 0
}
