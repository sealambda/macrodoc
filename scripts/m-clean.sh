#!/usr/bin/env bash
# SPDX-License-Identifier: MPL-2.0
set -euo pipefail

if [ -z "${MACRODOC_COMMON_LOADED:-}" ]; then
  _m_script_dir="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
  # shellcheck source=scripts/m-common.sh
  source "$_m_script_dir/m-common.sh"
fi
macrodoc_init_env

CLEAN_ALL=0
while [ "$#" -gt 0 ]; do
  case "$1" in
    --all)
      CLEAN_ALL=1
      shift
      ;;
    -h | --help)
      echo "Usage: m-clean [--all]"
      echo "Removes rebuildable build/service artifacts inside target/ and .direnv/."
      echo "Preserves .direnv/cache/{cargo,gradle,cloud-resume,colab-*} unless --all is passed (which also clears cargo and gradle caches)."
      exit 0
      ;;
    *)
      echo "Usage: m-clean [--all]" >&2
      exit 2
      ;;
  esac
done

m-services down || true
# Preserve .direnv/cache/cloud-resume and .direnv/cache/colab-* unconditionally, and
# preserve cargo/gradle download caches by default so offline builds stay working.
if [ -d "$REPO_ROOT/.direnv/cache" ]; then
  for entry in "$REPO_ROOT/.direnv/cache"/*; do
    [ -e "$entry" ] || continue
    base="$(basename "$entry")"
    case "$base" in
      cloud-resume | colab-*)
        echo "Preserving .direnv/cache/$base"
        ;;
      cargo | gradle)
        if [ "$CLEAN_ALL" -eq 1 ]; then
          rm -rf "$entry"
        else
          echo "Preserving .direnv/cache/$base (pass --all to wipe offline dependency caches)"
        fi
        ;;
      *)
        rm -rf "$entry"
        ;;
    esac
  done
fi
rm -rf "$REPO_ROOT/.direnv/services" "$REPO_ROOT/target"
echo "m-clean PASSED"
