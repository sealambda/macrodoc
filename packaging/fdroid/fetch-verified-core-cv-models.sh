#!/usr/bin/env bash
# SPDX-License-Identifier: MPL-2.0
# Verifies clean-room core CV ONNX models against packaging/fdroid/core-cv-models.sha256.
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
MANIFEST="${SCRIPT_DIR}/core-cv-models.sha256"
OUT_DIR="build/core-cv-models"
LOCAL_MIRROR="${MACRODOC_CORE_CV_MIRROR_DIR:-}"

sha256_of_file() {
  local target="$1"
  if command -v sha256sum > /dev/null 2>&1; then
    sha256sum "${target}" | awk '{print $1}'
  elif command -v shasum > /dev/null 2>&1; then
    shasum -a 256 "${target}" | awk '{print $1}'
  else
    echo "ERROR: neither sha256sum nor shasum found in PATH" >&2
    exit 2
  fi
}

POSITIONAL=()
while [[ $# -gt 0 ]]; do
  case "$1" in
    --verify-sha256)
      MANIFEST="${2:-}"
      shift 2
      ;;
    --mirror)
      LOCAL_MIRROR="${2:-}"
      shift 2
      ;;
    --out)
      OUT_DIR="${2:-}"
      shift 2
      ;;
    -h | --help)
      echo "Usage: $0 [--verify-sha256 <manifest>] [--mirror <dir>] [--out <dir>] | <local-verified-onnx-dir> [out-dir]" >&2
      exit 0
      ;;
    *)
      POSITIONAL+=("$1")
      shift
      ;;
  esac
done

if [[ -z "${LOCAL_MIRROR}" && ${#POSITIONAL[@]} -ge 1 ]]; then
  LOCAL_MIRROR="${POSITIONAL[0]}"
fi
if [[ ${#POSITIONAL[@]} -ge 2 ]]; then
  OUT_DIR="${POSITIONAL[1]}"
fi

if [[ ! -f "${MANIFEST}" ]]; then
  echo "ERROR: missing SHA-256 manifest ${MANIFEST}" >&2
  exit 2
fi

if [[ -z "${LOCAL_MIRROR}" || ! -d "${LOCAL_MIRROR}" ]]; then
  # Still validate manifest digests when invoked with --verify-sha256 in prebuild so placeholders fail clearly.
  while read -r expected_sha filename _rest; do
    [[ -z "${expected_sha}" || "${expected_sha}" == \#* ]] && continue
    if [[ ! "${expected_sha}" =~ ^[0-9a-f]{64}$ ]]; then
      echo "ERROR: ${filename} still holds placeholder digest '${expected_sha}'; run clean-room training release first." >&2
      exit 3
    fi
  done < "${MANIFEST}"
  echo "Usage: $0 [--verify-sha256 <manifest>] [--mirror <dir>] [--out <dir>] | <local-verified-onnx-dir> [out-dir]" >&2
  exit 2
fi

mkdir -p "${OUT_DIR}"
TOTAL_BYTES=0

while read -r expected_sha filename max_bytes spdx; do
  [[ -z "${expected_sha}" || "${expected_sha}" == \#* ]] && continue
  if [[ ! "${expected_sha}" =~ ^[0-9a-f]{64}$ ]]; then
    echo "ERROR: ${filename} still holds placeholder digest '${expected_sha}'; run clean-room training release first." >&2
    exit 3
  fi
  src="${LOCAL_MIRROR}/${filename}"
  if [[ ! -f "${src}" ]]; then
    echo "ERROR: missing model artifact ${src}" >&2
    exit 4
  fi
  actual_sha="$(sha256_of_file "${src}")"
  if [[ "${actual_sha}" != "${expected_sha}" ]]; then
    echo "ERROR: SHA-256 mismatch on ${filename}: expected ${expected_sha}, got ${actual_sha}" >&2
    exit 5
  fi
  size_bytes="$(wc -c < "${src}" | tr -d ' ')"
  if ((size_bytes > max_bytes)); then
    echo "ERROR: ${filename} (${size_bytes} B) exceeds ceiling (${max_bytes} B)" >&2
    exit 6
  fi
  TOTAL_BYTES=$((TOTAL_BYTES + size_bytes))
  cp -f "${src}" "${OUT_DIR}/${filename}"
  echo "Verified ${filename} (${size_bytes} B, ${spdx})"
done < "${MANIFEST}"

if ((TOTAL_BYTES > 9500000)); then
  echo "ERROR: combined core CV models (${TOTAL_BYTES} B) exceed 9.5 MB ceiling" >&2
  exit 7
fi

echo "Verified clean-room core CV bundle (${TOTAL_BYTES} B) into ${OUT_DIR}"
