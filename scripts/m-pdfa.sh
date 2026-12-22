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
rm -rf target/test-artifacts/pdfa target/test-artifacts/pdfa-engine
echo "=== [1/4] Run macrodoc-imaging unit/roundtrip tests ==="
cargo nextest run --offline --locked -p macrodoc-imaging --release
echo "=== [2/4] Run macrodoc-tools multi-tile PDF/A-3u pipeline ==="
cargo run --offline --locked --release -p macrodoc-tools --bin macrodoc-pipeline-bench -- --out target/test-artifacts/pdfa-engine

shopt -s nullglob
pdfs=(target/test-artifacts/pdfa/*.pdf target/test-artifacts/pdfa-engine/pdfs/*.pdf)
if [ ${#pdfs[@]} -eq 0 ]; then
  echo "FAIL: no PDF/A artifacts found under target/test-artifacts/{pdfa,pdfa-engine/pdfs}/" >&2
  exit 1
fi

echo "=== [3/4] Strict veraPDF ISO 19005-3 (PDF/A-3u) validation (${#pdfs[@]} PDFs) ==="
verapdf_xml="$(mktemp)"
trap 'rm -f "$verapdf_xml"' EXIT
verapdf --flavour 3u "${pdfs[@]}" > "$verapdf_xml"
macrodoc_nix_py qa verapdf "$verapdf_xml" --expected-count "${#pdfs[@]}"

echo "=== [4/4] Poppler pdftoppm render + optional gs/jbig2dec + synthetic pipeline gate ==="
mkdir -p target/test-artifacts/pdfa/renders
for pdf in "${pdfs[@]}"; do
  base="$(basename "$pdf" .pdf)"
  stderr_file="$(mktemp)"
  pdftoppm -png -r 150 "$pdf" "target/test-artifacts/pdfa/renders/$base" 2> "$stderr_file"
  if [ -s "$stderr_file" ]; then
    cat "$stderr_file" >&2
    rm -f "$stderr_file"
    echo "FAIL: pdftoppm emitted stderr for $pdf" >&2
    exit 1
  fi
  rm -f "$stderr_file"
  if command -v gs > /dev/null 2>&1; then
    gs -dNOPAUSE -dBATCH -dSAFER -sDEVICE=nullpage "$pdf" > /dev/null
  fi
done
if command -v jbig2dec > /dev/null 2>&1; then
  jbig2dec --version > /dev/null 2>&1 || true
fi
macrodoc_nix_py bench synthetic-gate --mode synthetic --report target/test-artifacts/pdfa-engine/report.json
echo "m-pdfa PASSED"
