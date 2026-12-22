#!/usr/bin/env bash
# SPDX-License-Identifier: MPL-2.0
set -euo pipefail

if [ -z "${MACRODOC_COMMON_LOADED:-}" ]; then
  _m_script_dir="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
  # shellcheck source=scripts/m-common.sh
  source "$_m_script_dir/m-common.sh"
fi
macrodoc_init_env

SUBCMD="${1:-status}"
SERVICES_DIR="$REPO_ROOT/.direnv/services"
GIT_DIR="$SERVICES_DIR/git"
PL_DIR="$SERVICES_DIR/paperless"
CT_DIR="$SERVICES_DIR/container"
PACKS_SVC_DIR="$SERVICES_DIR/packs"
PACKS_DIR="$REPO_ROOT/.direnv/models/packs"
KEYS_DIR="$REPO_ROOT/.direnv/models/keys"
ENV_FILE="$SERVICES_DIR/env.sh"
GIT_HTTP_PORT="${MACRODOC_GIT_HTTP_PORT:-22223}"
PAPERLESS_PORT="${MACRODOC_PAPERLESS_PORT:-28000}"
PACKS_PORT="${MACRODOC_PACKS_PORT:-18765}"

is_pid_running() {
  local pidfile="$1"
  if [ -f "$pidfile" ]; then
    local pid
    pid="$(cat "$pidfile")"
    if [ -n "$pid" ] && kill -0 "$pid" 2> /dev/null; then
      return 0
    fi
  fi
  return 1
}

stop_pidfile() {
  local pidfile="$1"
  if [ -f "$pidfile" ]; then
    local pid
    pid="$(cat "$pidfile")"
    if [ -n "$pid" ] && kill -0 "$pid" 2> /dev/null; then
      kill "$pid" 2> /dev/null || true
      for _ in $(seq 1 20); do
        kill -0 "$pid" 2> /dev/null || break
        sleep 0.25
      done
      kill -9 "$pid" 2> /dev/null || true
    fi
    rm -f "$pidfile"
  fi
}

start_git_stack() {
  mkdir -p "$GIT_DIR/repos" "$GIT_DIR/lfs" "$GIT_DIR/logs"
  if [ ! -d "$GIT_DIR/repos/inbox-sha1.git" ]; then
    git init --bare --initial-branch=main "$GIT_DIR/repos/inbox-sha1.git" > /dev/null
    git -C "$GIT_DIR/repos/inbox-sha1.git" config http.receivepack true
    git -C "$GIT_DIR/repos/inbox-sha1.git" config uploadpack.allowFilter true
    git -C "$GIT_DIR/repos/inbox-sha1.git" config receive.denyNonFastForwards true
  fi
  if [ ! -d "$GIT_DIR/repos/inbox-sha256.git" ]; then
    git init --bare --object-format=sha256 --initial-branch=main "$GIT_DIR/repos/inbox-sha256.git" > /dev/null
    git -C "$GIT_DIR/repos/inbox-sha256.git" config http.receivepack true
    git -C "$GIT_DIR/repos/inbox-sha256.git" config uploadpack.allowFilter true
    git -C "$GIT_DIR/repos/inbox-sha256.git" config receive.denyNonFastForwards true
  fi

  if ! is_pid_running "$GIT_DIR/http.pid"; then
    macrodoc_nix_py services git-http-lfs \
      --host 127.0.0.1 \
      --port "$GIT_HTTP_PORT" \
      --repos-dir "$GIT_DIR/repos" \
      --lfs-dir "$GIT_DIR/lfs" \
      --git-bin "$(command -v git)" \
      > "$GIT_DIR/logs/http.log" 2>&1 &
    echo "$!" > "$GIT_DIR/http.pid"
  fi

  local git_http_ready=0
  for _ in $(seq 1 30); do
    if curl --noproxy '*' -fsS "http://127.0.0.1:$GIT_HTTP_PORT/healthz" > /dev/null 2>&1; then
      git_http_ready=1
      break
    fi
    sleep 0.2
  done
  if [ "$git_http_ready" -ne 1 ]; then
    echo "FAIL: local git HTTP+LFS server failed to pass /healthz on 127.0.0.1:$GIT_HTTP_PORT" >&2
    exit 1
  fi
}

start_paperless_stack() {
  mkdir -p "$PL_DIR/data" "$PL_DIR/media" "$PL_DIR/export" "$PL_DIR/consume" "$CT_DIR/app-root" "$CT_DIR/logs"

  local backend="none"
  local cbin=""
  local nix_container="${MACRODOC_NIX_CONTAINER_BIN:-}"

  if [ "$(uname -s)" = "Darwin" ]; then
    local path_container
    path_container="$(command -v container 2> /dev/null || true)"
    for candidate in "$nix_container" "$path_container" "/opt/homebrew/bin/container"; do
      if [ -n "$candidate" ] && [ -x "$candidate" ]; then
        echo "Trying Apple container CLI: $candidate"
        if "$candidate" system status > /dev/null 2>&1; then
          # Host apiserver is already running; verify candidate can actually query it.
          if "$candidate" ls > /dev/null 2>&1; then
            cbin="$candidate"
            backend="apple-container"
            break
          else
            echo "WARN: $candidate CLI incompatible with running apiserver; trying next runtime" >&2
          fi
        elif "$candidate" system start \
          --app-root "$CT_DIR/app-root" \
          --log-root "$CT_DIR/logs" \
          --enable-kernel-install \
          --timeout 60 > "$CT_DIR/logs/system-start.log" 2>&1; then
          cbin="$candidate"
          backend="apple-container"
          echo "$candidate" > "$CT_DIR/started_by_macrodoc"
          break
        else
          echo "WARN: $candidate system start failed; checking next runtime" >&2
          cat "$CT_DIR/logs/system-start.log" >&2 || true
        fi
      fi
    done
  fi

  if [ "$backend" = "apple-container" ]; then
    # renovate: datasource=docker depName=redis
    local redis_image="redis:8.12.2-alpine@sha256:7c001f908c1ff6b7cb87fabf75dce17abea4de0f4a4a1e26d94a43a7c2a4ddb2"
    # renovate: datasource=docker depName=ghcr.io/paperless-ngx/paperless-ngx
    local paperless_image="ghcr.io/paperless-ngx/paperless-ngx:3.6.0@sha256:1b19c2776eac9188d3ce2dde9795ef97260c190ba8ad5abf77a3f8a74e2125d0"
    echo "$backend" > "$PL_DIR/backend"
    echo "$cbin" > "$PL_DIR/container_bin"
    "$cbin" network inspect macrodoc-net > /dev/null 2>&1 || "$cbin" network create macrodoc-net > /dev/null

    if ! "$cbin" inspect macrodoc-redis > /dev/null 2>&1; then
      "$cbin" run -d --name macrodoc-redis --network macrodoc-net \
        "$redis_image" > /dev/null
    else
      "$cbin" start macrodoc-redis > /dev/null 2>&1 || true
    fi

    local redis_ip=""
    for _ in $(seq 1 20); do
      redis_ip="$("$cbin" inspect macrodoc-redis | jq -r '.[0].status.networks[0].ipv4Address // .[0].networks[0].ipv4Address // empty' | cut -d/ -f1 || true)"
      if [ -n "$redis_ip" ]; then break; fi
      sleep 0.5
    done
    local redis_host="${redis_ip:-macrodoc-redis}"

    if ! "$cbin" inspect macrodoc-paperless > /dev/null 2>&1; then
      "$cbin" run -d --name macrodoc-paperless --network macrodoc-net \
        -m 2G -c 2 \
        -p "127.0.0.1:$PAPERLESS_PORT:8000" \
        -v "$PL_DIR/data:/usr/src/paperless/data" \
        -v "$PL_DIR/media:/usr/src/paperless/media" \
        -v "$PL_DIR/export:/usr/src/paperless/export" \
        -v "$PL_DIR/consume:/usr/src/paperless/consume" \
        -e "PAPERLESS_REDIS=redis://$redis_host:6379" \
        -e "PAPERLESS_SECRET_KEY=macrodoc-ephemeral-dev-secret" \
        -e "PAPERLESS_ADMIN_USER=macrodoc" \
        -e "PAPERLESS_ADMIN_PASSWORD=macrodoc-dev-pass" \
        -e "PAPERLESS_URL=http://127.0.0.1:$PAPERLESS_PORT" \
        -e "PAPERLESS_OCR_LANGUAGE=eng" \
        "$paperless_image" > /dev/null
    else
      "$cbin" start macrodoc-paperless > /dev/null 2>&1 || true
    fi

    echo "Waiting for Paperless-ngx on http://127.0.0.1:$PAPERLESS_PORT/api/tags/?page_size=1 ..."
    local ready=0
    for _ in $(seq 1 120); do
      local code
      code="$(curl --noproxy '*' -s -o /dev/null -w '%{http_code}' -H "Accept: application/json; version=10" -u macrodoc:macrodoc-dev-pass "http://127.0.0.1:$PAPERLESS_PORT/api/tags/?page_size=1" || echo "000")" # gitleaks:allow
      if [ "$code" = "200" ]; then
        ready=1
        break
      fi
      sleep 2
    done
    if [ "$ready" -ne 1 ]; then
      echo "FAIL: Paperless-ngx failed health check" >&2
      "$cbin" logs macrodoc-paperless 2>&1 | tail -n 60 >&2 || true
      exit 1
    fi
  else
    echo "FAIL: No working Apple container runtime available on this host." >&2
    exit 1
  fi
}

write_env_file() {
  cat > "$ENV_FILE" << EOF
export MACRODOC_LIVE_GIT_HTTP_URL="http://127.0.0.1:$GIT_HTTP_PORT/inbox-sha1.git"
export MACRODOC_LIVE_GIT_HTTP_SHA256_URL="http://127.0.0.1:$GIT_HTTP_PORT/inbox-sha256.git"
export MACRODOC_LIVE_GIT_LFS_URL="http://127.0.0.1:$GIT_HTTP_PORT/inbox-sha1.git/info/lfs"
export MACRODOC_LIVE_GIT_REPO_PATH="$GIT_DIR/repos/inbox-sha1.git"
export MACRODOC_LIVE_PAPERLESS_URL="http://127.0.0.1:$PAPERLESS_PORT"
export MACRODOC_LIVE_PAPERLESS_USER="macrodoc"
export MACRODOC_LIVE_PAPERLESS_PASS="macrodoc-dev-pass"
EOF
}

start_packs_server() {
  if [ ! -f "$PACKS_DIR/catalog.json" ] \
    || [ ! -f "$PACKS_DIR/core-cv.tar.zst" ] \
    || [ ! -f "$PACKS_DIR/ppocrv5-base.tar.zst" ]; then
    m-models pack
  fi
  mkdir -p "$PACKS_SVC_DIR"
  if ! is_pid_running "$PACKS_SVC_DIR/packs.pid"; then
    macrodoc_nix_py services packs-http serve \
      --host 0.0.0.0 \
      --port "$PACKS_PORT" \
      --packs-dir "$PACKS_DIR" \
      > "$PACKS_SVC_DIR/packs.log" 2>&1 &
    echo "$!" > "$PACKS_SVC_DIR/packs.pid"
  fi
  local ready=0
  for _ in $(seq 1 30); do
    if curl --noproxy '*' -fsS "http://127.0.0.1:$PACKS_PORT/healthz" > /dev/null 2>&1; then
      ready=1
      break
    fi
    sleep 0.2
  done
  if [ "$ready" -ne 1 ]; then
    echo "FAIL: LAN pack HTTP server failed to start on port $PACKS_PORT" >&2
    tail -n 40 "$PACKS_SVC_DIR/packs.log" >&2 || true
    exit 1
  fi
  if ! is_pid_running "$PACKS_SVC_DIR/packs.pid"; then
    echo "FAIL: LAN pack HTTP server PID in $PACKS_SVC_DIR/packs.pid exited (possible port $PACKS_PORT collision)" >&2
    rm -f "$PACKS_SVC_DIR/packs.pid"
    tail -n 40 "$PACKS_SVC_DIR/packs.log" >&2 || true
    exit 1
  fi
  macrodoc_nix_py services packs-http pairing-info \
    --port "$PACKS_PORT" \
    --pubkey-file "$KEYS_DIR/pack-verifying.pub"
}

stop_packs_server() {
  stop_pidfile "$PACKS_SVC_DIR/packs.pid"
}

do_up() {
  mkdir -p "$SERVICES_DIR"
  start_git_stack
  start_paperless_stack
  write_env_file
  echo "m-services UP (env at $ENV_FILE)"
}

do_down() {
  stop_pidfile "$GIT_DIR/http.pid"
  stop_packs_server
  if [ -f "$PL_DIR/container_bin" ]; then
    local cbin
    cbin="$(cat "$PL_DIR/container_bin")"
    if [ -x "$cbin" ]; then
      "$cbin" stop macrodoc-paperless macrodoc-redis > /dev/null 2>&1 || true
      "$cbin" rm macrodoc-paperless macrodoc-redis > /dev/null 2>&1 || true
      "$cbin" network delete macrodoc-net > /dev/null 2>&1 || true
      if [ -f "$CT_DIR/started_by_macrodoc" ]; then
        "$cbin" system stop > /dev/null 2>&1 || true
        rm -f "$CT_DIR/started_by_macrodoc"
      fi
    fi
  fi
  rm -f "$ENV_FILE"
  echo "m-services DOWN"
}

case "$SUBCMD" in
  up)
    do_up
    ;;
  down)
    do_down
    ;;
  packs-up)
    start_packs_server
    ;;
  packs-down)
    stop_packs_server
    echo "m-services packs-down"
    ;;
  packs-status)
    echo "packs-server running: $(is_pid_running "$PACKS_SVC_DIR/packs.pid" && echo yes || echo no)"
    if is_pid_running "$PACKS_SVC_DIR/packs.pid"; then
      macrodoc_nix_py services packs-http pairing-info \
        --port "$PACKS_PORT" \
        --pubkey-file "$KEYS_DIR/pack-verifying.pub"
    fi
    ;;
  status)
    echo "git-http/lfs running: $(is_pid_running "$GIT_DIR/http.pid" && echo yes || echo no)"
    echo "packs-server running: $(is_pid_running "$PACKS_SVC_DIR/packs.pid" && echo yes || echo no)"
    if [ -f "$PL_DIR/container_bin" ]; then
      cbin="$(cat "$PL_DIR/container_bin")"
      "$cbin" ls -a 2> /dev/null || echo "container apiserver stopped"
    else
      echo "paperless runtime: not initialized"
    fi
    ;;
  logs)
    tail -n 30 "$GIT_DIR/logs/http.log" "$PACKS_SVC_DIR/packs.log" 2> /dev/null || true
    if [ -f "$PL_DIR/container_bin" ]; then
      cbin="$(cat "$PL_DIR/container_bin")"
      "$cbin" logs macrodoc-paperless 2>&1 | tail -n 50 || true
    fi
    ;;
  reset)
    do_down
    rm -rf "$SERVICES_DIR"
    echo "m-services RESET"
    ;;
  e2e)
    trap 'do_down || true' EXIT INT TERM
    do_up
    set -a
    # shellcheck source=/dev/null
    source "$ENV_FILE"
    set +a
    cd "$REPO_ROOT"
    echo "=== [1/3] Live Paperless-ngx E2E suite ==="
    cargo test --offline --locked --release -p macrodoc-engine --test live_paperless_e2e -- --include-ignored --nocapture
    echo "=== [2/3] Live Git Smart HTTP + LFS E2E suite ==="
    cargo test --offline --locked --release -p macrodoc-engine --test live_git_http_lfs_e2e -- --include-ignored --nocapture
    echo "=== [3/3] Bare Git repository fsck --full --strict ==="
    git -C "$GIT_DIR/repos/inbox-sha1.git" fsck --full --strict
    git -C "$GIT_DIR/repos/inbox-sha256.git" fsck --full --strict
    echo "m-services e2e PASSED"
    ;;
  *)
    echo "Usage: m-services {up|down|status|logs|reset|e2e|packs-up|packs-down|packs-status}" >&2
    exit 2
    ;;
esac
