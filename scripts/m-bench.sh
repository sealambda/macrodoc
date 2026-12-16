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

SUBCMD="${1:-}"
if [ -z "$SUBCMD" ]; then
  echo "Usage: m-bench {generate|self-test|score|blind-pack|bradley-terry} [args...]" >&2
  exit 2
fi
shift

case "$SUBCMD" in
  generate)
    macrodoc_nix_py bench generate "$@"
    ;;
  self-test)
    macrodoc_nix_py bench score --synthetic-self-test "$@"
    ;;
  score)
    macrodoc_nix_py bench score "$@"
    ;;
  blind-pack)
    macrodoc_nix_py bench blind-pack "$@"
    ;;
  bradley-terry)
    macrodoc_nix_py bench bradley-terry "$@"
    ;;
  *)
    echo "Usage: m-bench {generate|self-test|score|blind-pack|bradley-terry} [args...]" >&2
    exit 2
    ;;
esac
