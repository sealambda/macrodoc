#!/usr/bin/env bash
# SPDX-License-Identifier: MPL-2.0
# Air-gapped ONNX Runtime CMake FetchContent mirror verifier.
# Populates and SHA-256-verifies `onnxruntime_CMAKE_DEPS_MIRROR_DIR` without network access,
# unless `--download` is passed to fill missing archives in the `--mirror` directory first.
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
MANIFEST="${SCRIPT_DIR}/ort-deps.sha256"
OUT_DIR="build/ort-cmake-deps"
MIRROR_DIR="${MACRODOC_ORT_MIRROR_DIR:-}"
CHECK_ONLY=0
DOWNLOAD=0

while [[ $# -gt 0 ]]; do
  case "$1" in
    --verify-sha256)
      MANIFEST="${2:?missing manifest path}"
      shift 2
      ;;
    --out)
      OUT_DIR="${2:?missing output directory}"
      shift 2
      ;;
    --mirror)
      MIRROR_DIR="${2:?missing mirror directory}"
      shift 2
      ;;
    --check-only)
      CHECK_ONLY=1
      shift
      ;;
    --download)
      DOWNLOAD=1
      shift
      ;;
    *)
      if [[ -z "${MIRROR_DIR}" && -d "$1" ]]; then
        MIRROR_DIR="$1"
        shift
      else
        echo "Usage: $0 [--verify-sha256 <manifest>] [--out <dir>] [--mirror <local-dir>] [--download] [--check-only]" >&2
        exit 2
      fi
      ;;
  esac
done

if [[ ! -f "${MANIFEST}" ]]; then
  echo "ERROR: missing ORT dependency manifest ${MANIFEST}" >&2
  exit 3
fi

sha256_of() {
  if command -v sha256sum > /dev/null 2>&1; then
    sha256sum "$1" | awk '{print $1}'
  else
    shasum -a 256 "$1" | awk '{print $1}'
  fi
}

ENTRY_COUNT=0
VERIFIED_COUNT=0

if [[ "${DOWNLOAD}" -eq 1 ]]; then
  mkdir -p "${MIRROR_DIR:?--download needs --mirror <dir>}"
fi

if [[ "${CHECK_ONLY}" -eq 0 ]]; then
  if [[ -z "${MIRROR_DIR}" || ! -d "${MIRROR_DIR}" ]]; then
    echo "ERROR: air-gapped mirror directory is required (pass --mirror <dir> or set MACRODOC_ORT_MIRROR_DIR, or pass --check-only)." >&2
    exit 2
  fi
  mkdir -p "${OUT_DIR}"
  ABS_OUT_DIR="$(cd "${OUT_DIR}" && pwd)"
fi

while read -r expected_sha filename spdx; do
  [[ -z "${expected_sha:-}" || "${expected_sha}" == \#* ]] && continue
  if [[ -z "${filename:-}" || -z "${spdx:-}" ]]; then
    echo "ERROR: malformed manifest line in ${MANIFEST}: ${expected_sha}" >&2
    exit 4
  fi
  case "${spdx}" in
    MIT | Apache-2.0 | MPL-2.0 | BSD-2-Clause | BSD-3-Clause | ISC | Zlib) ;;
    *)
      echo "ERROR: disallowed non-OSI SPDX license '${spdx}' for ${filename}" >&2
      exit 5
      ;;
  esac
  ENTRY_COUNT=$((ENTRY_COUNT + 1))

  if [[ ! "${expected_sha}" =~ ^[0-9a-f]{64}$ ]]; then
    echo "ERROR: ${filename} holds invalid or placeholder digest '${expected_sha}'; every ORT dependency must have a pinned 64-hex SHA-256." >&2
    exit 6
  fi

  if [[ -n "${MIRROR_DIR}" ]]; then
    rel_url=""
    case "${filename}" in
      onnxruntime-v1.27.1.tar.gz)
        rel_url="github.com/microsoft/onnxruntime/archive/refs/tags/v1.27.1.tar.gz"
        ;;
      abseil-cpp-20250814.0.zip)
        rel_url="github.com/abseil/abseil-cpp/archive/refs/tags/20250814.0.zip"
        ;;
      eigen-1d8b82b0740839c0de7f1242a3585e3390ff5f33.zip)
        rel_url="github.com/eigen-mirror/eigen/archive/1d8b82b0740839c0de7f1242a3585e3390ff5f33/eigen-1d8b82b0740839c0de7f1242a3585e3390ff5f33.zip"
        ;;
      flatbuffers-v23.5.26.zip)
        rel_url="github.com/google/flatbuffers/archive/refs/tags/v23.5.26.zip"
        ;;
      nlohmann_json-v3.11.3.zip)
        rel_url="github.com/nlohmann/json/archive/refs/tags/v3.11.3.zip"
        ;;
      protobuf-v21.12.zip)
        rel_url="github.com/protocolbuffers/protobuf/archive/refs/tags/v21.12.zip"
        ;;
      re2-2024-07-02.zip)
        rel_url="github.com/google/re2/archive/refs/tags/2024-07-02.zip"
        ;;
      safeint-3.0.28.zip)
        rel_url="github.com/dcleblanc/SafeInt/archive/refs/tags/3.0.28.zip"
        ;;
      xnnpack-3cf85e705098622d59056dcb8f5f963ea7bb0a00.zip)
        rel_url="github.com/google/XNNPACK/archive/3cf85e705098622d59056dcb8f5f963ea7bb0a00.zip"
        ;;
      pthreadpool-dcc9f28589066af0dbd4555579281230abbf74dd.zip)
        rel_url="github.com/google/pthreadpool/archive/dcc9f28589066af0dbd4555579281230abbf74dd.zip"
        ;;
      cpuinfo-403d652dca4c1046e8145950b1c0997a9f748b57.zip)
        rel_url="github.com/pytorch/cpuinfo/archive/403d652dca4c1046e8145950b1c0997a9f748b57.zip"
        ;;
      fxdiv-63058eff77e11aa15bf531df5dd34395ec3017c8.zip)
        rel_url="github.com/Maratyszcza/FXdiv/archive/63058eff77e11aa15bf531df5dd34395ec3017c8.zip"
        ;;
      fp16-0a92994d729ff76a58f692d3028ca1b64b145d91.zip)
        rel_url="github.com/Maratyszcza/FP16/archive/0a92994d729ff76a58f692d3028ca1b64b145d91.zip"
        ;;
      psimd-072586a71b55b7f8c584153d223e95687148a900.zip)
        rel_url="github.com/Maratyszcza/psimd/archive/072586a71b55b7f8c584153d223e95687148a900.zip"
        ;;
      kleidiai-v1.20.0.tar.gz)
        rel_url="github.com/ARM-software/kleidiai/archive/refs/tags/v1.20.0.tar.gz"
        ;;
    esac
    src="${MIRROR_DIR}/${filename}"
    if [[ "${DOWNLOAD}" -eq 1 && ! -f "${src}" && -n "${rel_url}" ]]; then
      curl --fail --location --retry 3 --silent --show-error -o "${src}.part" "https://${rel_url}"
      mv -f "${src}.part" "${src}"
    fi
    if [[ ! -f "${src}" ]]; then
      echo "ERROR: missing mirrored archive ${src}" >&2
      exit 7
    fi
    actual_sha="$(sha256_of "${src}")"
    if [[ "${actual_sha}" != "${expected_sha}" ]]; then
      echo "ERROR: SHA-256 mismatch for ${filename}: expected ${expected_sha}, got ${actual_sha}" >&2
      exit 8
    fi
    if [[ "${CHECK_ONLY}" -eq 0 ]]; then
      cp -f "${src}" "${OUT_DIR}/${filename}"
      if [[ -n "${rel_url}" ]]; then
        mirror_dst="${OUT_DIR}/${rel_url}"
        mkdir -p "$(dirname "${mirror_dst}")"
        ln -sf "${ABS_OUT_DIR}/${filename}" "${mirror_dst}"
      fi
    fi
    VERIFIED_COUNT=$((VERIFIED_COUNT + 1))
  elif [[ -f "${OUT_DIR}/${filename}" ]]; then
    actual_sha="$(sha256_of "${OUT_DIR}/${filename}")"
    if [[ "${actual_sha}" != "${expected_sha}" ]]; then
      echo "ERROR: SHA-256 mismatch in ${OUT_DIR}/${filename}: expected ${expected_sha}, got ${actual_sha}" >&2
      exit 8
    fi
    VERIFIED_COUNT=$((VERIFIED_COUNT + 1))
  fi
done < "${MANIFEST}"

if ((ENTRY_COUNT == 0)); then
  echo "ERROR: manifest ${MANIFEST} contains 0 entries" >&2
  exit 9
fi

if [[ "${CHECK_ONLY}" -eq 1 ]]; then
  echo "Checked ${MANIFEST}: ${ENTRY_COUNT} OSI-approved ORT dependency entries (${VERIFIED_COUNT} verified on disk)."
else
  echo "Verified ${VERIFIED_COUNT}/${ENTRY_COUNT} ORT CMake dependencies into ${OUT_DIR} for onnxruntime_CMAKE_DEPS_MIRROR_DIR."
fi
