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

CMD="${1:-verify}"
MODELS_ROOT="$REPO_ROOT/.direnv/models"
DL_DIR="$MODELS_ROOT/downloads"
STAGE_DIR="$MODELS_ROOT/staging"
PACKS_DIR="$MODELS_ROOT/packs"
KEYS_DIR="$MODELS_ROOT/keys"
INSTALLED_DIR="$MODELS_ROOT/installed"
FIXTURES_DIR="$MODELS_ROOT/fixtures"

sha256_of() {
  if command -v sha256sum > /dev/null 2>&1; then
    sha256sum "$1" | awk '{print $1}'
  else
    shasum -a 256 "$1" | awk '{print $1}'
  fi
}

fetch_pinned() {
  local fname="$1"
  local expected="$2"
  local url="$3"
  local dst="$DL_DIR/$fname"
  mkdir -p "$DL_DIR"
  if [ -f "$dst" ]; then
    local got
    got="$(sha256_of "$dst")"
    if [ "$got" = "$expected" ]; then
      echo "CACHED    $fname ($expected)"
      return 0
    fi
    echo "RE-FETCH  $fname (checksum mismatch: got $got, expected $expected)"
    rm -f "$dst"
  fi
  echo "DOWNLOAD  $fname <- $url"
  local tmp="$dst.part"
  rm -f "$tmp"
  curl --fail --location --retry 3 --retry-delay 2 -o "$tmp" "$url"
  local actual
  actual="$(sha256_of "$tmp")"
  if [ "$actual" != "$expected" ]; then
    rm -f "$tmp"
    echo "FAIL: SHA-256 mismatch for $fname (expected $expected, got $actual)" >&2
    exit 1
  fi
  mv -f "$tmp" "$dst"
  echo "VERIFIED  $fname ($actual)"
}

do_hydrate() {
  echo "=== m-models hydrate ==="
  fetch_pinned "ppocrv5_mobile_det.onnx" "a431985659dc921974177a95adcfbb90fd9e51989a5e04d70d0b75f597b6e61d" \
    "https://huggingface.co/PaddlePaddle/PP-OCRv5_mobile_det_onnx/resolve/main/inference.onnx"
  fetch_pinned "ppocrv5_mobile_rec.onnx" "da72dc72ca4dc220df0dfde68c1dedc31c58d3e76a25871122e5056227d50092" \
    "https://huggingface.co/PaddlePaddle/PP-OCRv5_mobile_rec_onnx/resolve/main/inference.onnx"
  fetch_pinned "ppocrv5_rec_inference.yml" "5dfeb2777f6d0db8177d8128a8acfcf6e6276dc4ac73ea3bf0dc06d6a5e85d8e" \
    "https://huggingface.co/PaddlePaddle/PP-OCRv5_mobile_rec_onnx/resolve/main/inference.yml"
  fetch_pinned "pp_doclayout_s.onnx" "33688dbee1c23e34b81777e97cb428eb40f24b242c02b5f623484959e830aec8" \
    "https://huggingface.co/stefanj0/PP-DocLayout-S-ONNX/resolve/main/pp_doclayout_s.onnx"

  macrodoc_nix_py qa ppocr-keys "$DL_DIR"

  mkdir -p "$INSTALLED_DIR/core-cv"
  macrodoc_py cleanroom docseg \
    --export-init-onnx --out-onnx "$INSTALLED_DIR/core-cv/mobilenetv4_docseg_320.onnx"
  macrodoc_py cleanroom uvdoc \
    --export-init-onnx --out-onnx "$INSTALLED_DIR/core-cv/uvdoc_crease_65x45.onnx"

  docseg_bytes="$(wc -c < "$INSTALLED_DIR/core-cv/mobilenetv4_docseg_320.onnx" | tr -d ' ')"
  uvdoc_bytes="$(wc -c < "$INSTALLED_DIR/core-cv/uvdoc_crease_65x45.onnx" | tr -d ' ')"
  if [ "$docseg_bytes" -gt 1572864 ]; then
    echo "FAIL: mobilenetv4_docseg_320.onnx exceeds 1.5 MiB ($docseg_bytes bytes)" >&2
    exit 1
  fi
  if [ "$uvdoc_bytes" -gt 8388608 ]; then
    echo "FAIL: uvdoc_crease_65x45.onnx exceeds 8.0 MiB ($uvdoc_bytes bytes)" >&2
    exit 1
  fi

  docseg_sha="$(sha256_of "$INSTALLED_DIR/core-cv/mobilenetv4_docseg_320.onnx")"
  uvdoc_sha="$(sha256_of "$INSTALLED_DIR/core-cv/uvdoc_crease_65x45.onnx")"
  printf '%s  mobilenetv4_docseg_320.onnx\n%s  uvdoc_crease_65x45.onnx\n' \
    "$docseg_sha" "$uvdoc_sha" > "$INSTALLED_DIR/core-cv/core-cv-models.sha256"
  echo "Core-CV clean-room ONNX checkpoints ready ($docseg_bytes B / $uvdoc_bytes B)"
}

do_pack() {
  echo "=== m-models pack ==="
  cargo build --offline --locked --release -p macrodoc-tools --bin macrodoc-pack-tool
  PACK_TOOL="$REPO_ROOT/target/release/macrodoc-pack-tool"
  mkdir -p "$PACKS_DIR" "$KEYS_DIR" "$INSTALLED_DIR"

  if [ ! -f "$KEYS_DIR/pack-signing.seed.hex" ] || [ ! -f "$KEYS_DIR/pack-verifying.pub" ]; then
    "$PACK_TOOL" keygen --out-dir "$KEYS_DIR"
  fi

  CORE_CV_SRC=""
  if [ -f "$MODELS_ROOT/trained/core-cv/mobilenetv4_docseg_320.onnx" ] \
    && [ -f "$MODELS_ROOT/trained/core-cv/uvdoc_crease_65x45.onnx" ]; then
    CORE_CV_SRC="$MODELS_ROOT/trained/core-cv"
  elif [ "${MACRODOC_ALLOW_INIT_CORE_CV_PACK:-0}" = "1" ] \
    && [ -f "$INSTALLED_DIR/core-cv/mobilenetv4_docseg_320.onnx" ] \
    && [ -f "$INSTALLED_DIR/core-cv/uvdoc_crease_65x45.onnx" ]; then
    CORE_CV_SRC="$INSTALLED_DIR/core-cv"
  fi
  if [ -z "$CORE_CV_SRC" ]; then
    echo "FAIL: trained core-cv ONNX artifacts missing under $MODELS_ROOT/trained/core-cv (refusing random-init placeholders; set MACRODOC_ALLOW_INIT_CORE_CV_PACK=1 only for local smoke tests)" >&2
    exit 1
  fi
  echo "Core-CV pack source: $CORE_CV_SRC"

  rm -rf "$STAGE_DIR"
  mkdir -p "$STAGE_DIR/core-cv" "$STAGE_DIR/ppocrv5-base"

  cp -f "$CORE_CV_SRC/mobilenetv4_docseg_320.onnx" "$STAGE_DIR/core-cv/mobilenetv4_docseg_320.onnx"
  cp -f "$CORE_CV_SRC/uvdoc_crease_65x45.onnx" "$STAGE_DIR/core-cv/uvdoc_crease_65x45.onnx"
  (
    cd "$STAGE_DIR/core-cv"
    printf '%s  mobilenetv4_docseg_320.onnx\n%s  uvdoc_crease_65x45.onnx\n' \
      "$(sha256_of mobilenetv4_docseg_320.onnx)" \
      "$(sha256_of uvdoc_crease_65x45.onnx)" > core-cv-models.sha256
  )

  cp -f "$DL_DIR/ppocrv5_mobile_det.onnx" "$STAGE_DIR/ppocrv5-base/ppocrv5_mobile_det.onnx"
  cp -f "$DL_DIR/ppocrv5_mobile_rec.onnx" "$STAGE_DIR/ppocrv5-base/ppocrv5_mobile_rec.onnx"
  cp -f "$DL_DIR/ppocrv5_keys.txt" "$STAGE_DIR/ppocrv5-base/ppocrv5_keys.txt"
  cp -f "$DL_DIR/pp_doclayout_s.onnx" "$STAGE_DIR/ppocrv5-base/pp_doclayout_s.onnx"

  for slug in core-cv ppocrv5-base; do
    "$PACK_TOOL" pack \
      --kind "$slug" \
      --seed "$KEYS_DIR/pack-signing.seed.hex" \
      --src-dir "$STAGE_DIR/$slug" \
      --out-pack "$PACKS_DIR/$slug.tar.zst" \
      --out-manifest "$PACKS_DIR/$slug.manifest.json"
    "$PACK_TOOL" install \
      --manifest "$PACKS_DIR/$slug.manifest.json" \
      --pack "$PACKS_DIR/$slug.tar.zst" \
      --pubkey "$KEYS_DIR/pack-verifying.pub" \
      --install-root "$INSTALLED_DIR"
  done
  "$PACK_TOOL" catalog \
    --packs-dir "$PACKS_DIR" \
    --pubkey "$KEYS_DIR/pack-verifying.pub" \
    --base-url "http://127.0.0.1:${MACRODOC_PACKS_PORT:-18765}" \
    --out "$PACKS_DIR/catalog.json"
  echo "Signed .tar.zst model packs (core-cv, ppocrv5-base) + catalog.json built and installed under $INSTALLED_DIR"
}

do_verify() {
  echo "=== m-models verify ==="
  if [ ! -f "$INSTALLED_DIR/core-cv/core-cv-models.sha256" ] || [ ! -f "$DL_DIR/ppocrv5_keys.txt" ]; then
    do_hydrate
  fi
  if [ ! -f "$PACKS_DIR/core-cv.manifest.json" ] \
    || [ ! -f "$PACKS_DIR/ppocrv5-base.manifest.json" ] \
    || [ ! -f "$PACKS_DIR/catalog.json" ]; then
    do_pack
  fi

  mkdir -p "$FIXTURES_DIR"
  cat > "$FIXTURES_DIR/receipt.typ" << 'TYP'
#set page(width: 130.048mm, height: 162.56mm, margin: (top: 12mm, left: 10mm, right: 10mm, bottom: 38mm), fill: white)
#set text(font: ("Helvetica Neue", "Libertinus Serif"), size: 13pt, fill: black)

#text(size: 18pt, weight: "bold")[MACRODOC HARDWARE GMBH]
#v(6mm)
#text(size: 13pt, weight: "bold")[INVOICE NO: INV-2026-0412]
#v(5mm)
#text(size: 13pt, weight: "bold")[DATE: 2026-12-12]
#v(5mm)
#text(size: 12.5pt, weight: "bold")[IBAN: DE89370400440532013000]
#v(6mm)
#text(size: 13pt, weight: "bold")[SUBTOTAL: EUR 35.71]
#v(4mm)
#text(size: 13pt, weight: "bold")[VAT 19PCT: EUR 6.79]
#v(5mm)
#text(size: 16pt, weight: "bold")[TOTAL: EUR 42.50]
TYP

  typst compile "$FIXTURES_DIR/receipt.typ" "$FIXTURES_DIR/receipt.pdf"
  pdftoppm -png -r 400 -singlefile "$FIXTURES_DIR/receipt.pdf" "$FIXTURES_DIR/receipt_raw"
  macrodoc_nix_py qa png-to-ppm "$FIXTURES_DIR/receipt_raw.png" "$FIXTURES_DIR/receipt_2048x2560.ppm"

  PDF_OUT="$FIXTURES_DIR/live_receipt_output.pdf"
  rm -f "$PDF_OUT"

  MACRODOC_MODELS_DIR="$INSTALLED_DIR" \
    MACRODOC_MODELS_PACKS_DIR="$PACKS_DIR" \
    MACRODOC_MODELS_PUBKEY="$KEYS_DIR/pack-verifying.pub" \
    MACRODOC_RECEIPT_FIXTURE_PPM="$FIXTURES_DIR/receipt_2048x2560.ppm" \
    MACRODOC_LIVE_MODELS_PDF_OUT="$PDF_OUT" \
    cargo test --offline --locked --release -p macrodoc-engine --test live_models_e2e -- --include-ignored --nocapture --test-threads=1

  test -s "$PDF_OUT"
  verapdf --flavour 2b "$PDF_OUT" > "$FIXTURES_DIR/verapdf_live.xml"
  macrodoc_nix_py qa verapdf "$FIXTURES_DIR/verapdf_live.xml"
  echo "m-models verify PASSED"
}

case "$CMD" in
  hydrate) do_hydrate ;;
  pack) do_pack ;;
  verify) do_verify ;;
  clean)
    rm -rf "$MODELS_ROOT"
    echo "m-models clean PASSED"
    ;;
  *)
    echo "Usage: m-models {hydrate|pack|verify|clean}" >&2
    exit 2
    ;;
esac
