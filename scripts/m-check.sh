#!/usr/bin/env bash
# SPDX-License-Identifier: MPL-2.0
set -euo pipefail

if [ -z "${MACRODOC_COMMON_LOADED:-}" ]; then
  _m_script_dir="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
  # shellcheck source=scripts/m-common.sh
  source "$_m_script_dir/m-common.sh"
fi

usage="Usage: m-check [--static-only | --apple-only | [--rust-only] [--cargo-profile NAME]]"
SCOPE=all
TEST_PROFILE=""
while [ "$#" -gt 0 ]; do
  case "$1" in
    --static-only | --rust-only | --apple-only)
      if [ "$SCOPE" != all ]; then
        echo "$usage" >&2
        exit 2
      fi
      SCOPE="${1#--}"
      shift
      ;;
    --cargo-profile)
      TEST_PROFILE="${2:?$usage}"
      shift 2
      ;;
    *)
      echo "$usage" >&2
      exit 2
      ;;
  esac
done
if [ -n "$TEST_PROFILE" ] && [[ "$SCOPE" == static-only || "$SCOPE" == apple-only ]]; then
  echo "$usage" >&2
  exit 2
fi
if [ "$SCOPE" = apple-only ] && [ "$(uname -s)" != Darwin ]; then
  echo "FAIL: m-check --apple-only needs a Mac with Xcode" >&2
  exit 2
fi
TEST_PROFILE="${TEST_PROFILE:-dev}"

# In a linked worktree, Git exports GIT_DIR to the pre-push hook. The tests that run Git on their own
# repositories would then change this one.
mapfile -t git_local_vars < <(git rev-parse --local-env-vars)
unset "${git_local_vars[@]}"

if [ "$SCOPE" = static-only ]; then
  REPO_ROOT="${MACRODOC_REPO_ROOT:-$(git rev-parse --show-toplevel 2> /dev/null || pwd)}"
  export MACRODOC_REPO_ROOT="$REPO_ROOT"
else
  macrodoc_init_env
fi

cd "$REPO_ROOT"

run_gitleaks_check() {
  if [ -e "$REPO_ROOT/.git" ]; then
    local scan_dir rc=0 f
    scan_dir="$(mktemp -d "${TMPDIR:-/tmp}/macrodoc-gitleaks.XXXXXX")"
    while IFS= read -r -d '' f; do
      if [ -e "$f" ]; then
        printf '%s\0' "$f"
      fi
    done < <(git ls-files --cached --others --exclude-standard -z) \
      | tar --null -T - -cf - \
      | tar -xf - -C "$scan_dir"
    (cd "$scan_dir" && gitleaks dir --no-banner --redact --config "$REPO_ROOT/.gitleaks.toml" .) || rc=$?
    rm -rf "$scan_dir"
    return "$rc"
  else
    (cd "$REPO_ROOT" && gitleaks dir --no-banner --redact --config "$REPO_ROOT/.gitleaks.toml" .)
  fi
}

run_banned_blob_check() {
  local bad
  local pattern='(\.(onnx|gguf|spv|wasm|tflite|metallib|apk|aab|ipa|jks|keystore|p8|p12|pfx|pkcs12|cer|pem|key|der|mobileprovision)$|(^|/)(google-services\.json|signing\.env|ExportOptions\.plist|.*play-service-account.*\.json)$)'
  if [ -e "$REPO_ROOT/.git" ]; then
    bad="$(git -c core.quotePath=false ls-files --cached --others --exclude-standard | grep -Ei "$pattern" || true)"
  else
    bad="$(find . -type f | grep -Ei "$pattern" || true)"
  fi
  if [ -n "$bad" ]; then
    echo "FAIL: banned binary or signing credential artifact in repository tree:" >&2
    printf '%s\n' "$bad" >&2
    exit 1
  fi
}

run_anti_suppression_check() {
  if rg -n 'ast-grep[-]ignore|swiftlint[:]disable' \
    --glob '!.direnv/**' \
    --glob '!target/**' \
    --glob '!build/**' \
    --glob '!apps/android/build/**' \
    --glob '!apps/android/app/build/**' \
    --glob '!rules/ast-grep-tests/**' \
    .; then
    echo "FAIL: inline ast-grep or SwiftLint disable suppressions are forbidden" >&2
    exit 1
  fi
}

run_stale_tag_check() {
  if rg -n '\b(RFC[-]001|F[-]R[1-4]-[0-9]+|P[0-2]\.[0-9]+|P[0-2]-[0-9]+|SC-[0-9]{2}[a-z]?|D-[0-9]{2}|V[1-5]-[0-9]{1,2})\b' \
    crates apps python scripts nix packaging; then
    echo "FAIL: internal planning/audit tags must not appear in source code (cite standards or docs/decisions/ instead)" >&2
    exit 1
  fi
}

run_crate_dag_check() {
  cargo metadata --offline --no-deps --format-version 1 | jq -e '
    {
      "macrodoc-imaging": [],
      "macrodoc-ml":      ["macrodoc-imaging"],
      "macrodoc-vault":   ["macrodoc-imaging"],
      "macrodoc-engine":  ["macrodoc-imaging", "macrodoc-ml", "macrodoc-vault"],
      "macrodoc-ffi":     ["macrodoc-imaging", "macrodoc-ml", "macrodoc-vault", "macrodoc-engine"],
      "macrodoc-tools":   ["macrodoc-imaging", "macrodoc-ml", "macrodoc-vault", "macrodoc-engine"]
    } as $allowed
    | .packages
    | all(
        .name as $pkg
        | ($allowed[$pkg] // error("unknown workspace crate: " + $pkg)) as $ok
        | [.dependencies[] | select(.path != null) | .name]
        | all(. as $dep | $ok | index($dep) != null)
      )
  ' > /dev/null
}

run_file_size_check() {
  local max_lines=1000
  local fail=0 f lines
  local -a files=()
  if [ -e "$REPO_ROOT/.git" ]; then
    mapfile -t files < <(git -c core.quotePath=false ls-files --cached --others --exclude-standard | grep -E '\.(rs|py|sh)$' | sort)
  else
    mapfile -t files < <(
      find . \( -path './.direnv' -o -path './target' -o -path './build' -o -path './apps/android/build' -o -path './apps/android/app/build' \) -prune \
        -o -type f \( -name '*.rs' -o -name '*.py' -o -name '*.sh' \) -print | sed 's|^\./||' | sort
    )
  fi
  for f in "${files[@]}"; do
    [ -f "$f" ] || continue
    lines="$(wc -l < "$f" | tr -d ' ')"
    if [ "$lines" -gt "$max_lines" ]; then
      echo "FAIL: $f has $lines lines (ceiling: $max_lines lines)" >&2
      fail=1
    fi
  done
  if [ "$fail" -ne 0 ]; then
    exit 1
  fi
}

run_rust_checks() {
  echo "=== [10/12] Rust Clippy (host + Android) & rustdoc ==="
  cargo clippy --offline --locked --workspace --all-targets -- -D warnings
  cargo clippy --offline --locked -p macrodoc-vault -p macrodoc-engine -p macrodoc-ffi --target aarch64-linux-android -- -D warnings
  RUSTDOCFLAGS="-D warnings" cargo doc --offline --locked --no-deps --workspace

  echo "=== [11/12] Rust supply chain, unused deps & 4-tier crate DAG ==="
  GIT_CONFIG_COUNT=1 GIT_CONFIG_KEY_0=safe.directory GIT_CONFIG_VALUE_0="${MACRODOC_ADVISORY_DB_SRC:-}" \
    cargo deny --offline --locked check all
  cargo shear
  run_crate_dag_check

  echo "=== [12/12] Rust test suite ($TEST_PROFILE profile) & host runtime hygiene ==="
  cargo nextest run --offline --workspace --locked --cargo-profile "$TEST_PROFILE" --no-tests=fail --status-level=pass --failure-output=immediate
  assert_host_runtime_no_openssl
}

run_apple_checks() {
  local -a plist_files
  echo "=== [Mac] Swift format & lint, property lists & Clippy for iOS ==="
  macrodoc_run_apple /usr/bin/xcrun swift format lint --strict --recursive --configuration .swift-format apps/ios scripts/icon
  swiftlint lint --strict --quiet --config .swiftlint.yml
  mapfile -t plist_files < <(find apps/ios -type f \( -name '*.plist' -o -name '*.entitlements' \) ! -path '*/build/*' | sort)
  if [ "${#plist_files[@]}" -gt 0 ]; then
    macrodoc_run_apple /usr/bin/plutil -lint -s "${plist_files[@]}"
  fi
  macrodoc_run_apple env \
    IPHONEOS_DEPLOYMENT_TARGET=27.0 \
    CC_aarch64_apple_ios=/usr/bin/clang \
    CXX_aarch64_apple_ios=/usr/bin/clang++ \
    AR_aarch64_apple_ios=/usr/bin/ar \
    RANLIB_aarch64_apple_ios=/usr/bin/ranlib \
    CARGO_TARGET_AARCH64_APPLE_IOS_LINKER=/usr/bin/clang \
    cargo clippy --offline --locked -p macrodoc-vault -p macrodoc-engine -p macrodoc-ffi --target aarch64-apple-ios -- -D warnings
}

case "$SCOPE" in
  rust-only)
    run_rust_checks
    echo "m-check --rust-only PASSED"
    exit 0
    ;;
  apple-only)
    run_apple_checks
    # Apple builds compile another SQLCipher than Linux, and the FFI tests use real IOSurface buffers.
    cargo nextest run --offline --locked -p macrodoc-vault -p macrodoc-ffi --no-tests=fail
    echo "m-check --apple-only PASSED"
    exit 0
    ;;
esac

echo "=== [1/12] Formatting (treefmt + justfile) ==="
if [ "$SCOPE" = static-only ]; then
  treefmt --tree-root "$REPO_ROOT" --fail-on-change --no-cache
else
  treefmt --tree-root "$REPO_ROOT" --fail-on-change
fi
just --fmt --unstable --check

echo "=== [2/12] Secrets, banned blobs, SPDX/REUSE & AST structural guards ==="
run_gitleaks_check
run_banned_blob_check
cmp -s LICENSE LICENSES/MPL-2.0.txt || {
  echo "FAIL: root LICENSE drifted from LICENSES/MPL-2.0.txt" >&2
  exit 1
}
reuse lint --quiet
run_anti_suppression_check
run_stale_tag_check
ast-grep test --skip-snapshot-tests
ast-grep scan
run_file_size_check

echo "=== [3/12] Shell & Nix static analysis ==="
mapfile -t sh_files < <(shfmt -f . | grep -E '\.sh$' | grep -vE '^(\./)?(\.direnv|target|build)/' | sort)
if [ "${#sh_files[@]}" -eq 0 ]; then
  echo "FAIL: no shell scripts discovered for shellcheck" >&2
  exit 1
fi
shellcheck "${sh_files[@]}"
statix check flake.nix
statix check nix
deadnix --fail flake.nix nix

echo "=== [4/12] C11 & C++20 FFI header strict validation ==="
ndk_cc="${CC_aarch64_linux_android:?CC_aarch64_linux_android must be set by Nix devShell}"
"$ndk_cc" -x c-header -std=c11 \
  -Wall -Wextra -Wpedantic -Wconversion -Wsign-conversion \
  -Wstrict-prototypes -Wshadow -Wc++-compat -Werror \
  -fsyntax-only crates/macrodoc-ffi/include/macrodoc_frame_ffi.h
"${ndk_cc}++" -x c++-header -std=c++20 \
  -Wall -Wextra -Wpedantic -Wconversion -Wsign-conversion \
  -Wshadow -Werror \
  -fsyntax-only crates/macrodoc-ffi/include/macrodoc_frame_ffi.h

echo "=== [5/12] Structured configs & XML/plist guards ==="
taplo check --no-schema
biome check
yamllint --strict .
mapfile -t xml_files < <(
  find apps -type f \( -name '*.xml' -o -name '*.plist' -o -name '*.entitlements' \) \
    ! -path '*/build/*' ! -path '*/.gradle/*' ! -path '*/.cxx/*' | sort
)
if [ "${#xml_files[@]}" -gt 0 ]; then
  xmllint --noout "${xml_files[@]}"
fi
if [ -f apps/android/app/src/main/AndroidManifest.xml ]; then
  datasync_hits="$(xmllint --xpath "count(//*[contains(@*[local-name()='foregroundServiceType'], 'dataSync')])" apps/android/app/src/main/AndroidManifest.xml)"
  if [ "$datasync_hits" != "0" ]; then
    echo "FAIL: forbidden foregroundServiceType=dataSync in AndroidManifest.xml (AGENTS.md §11)" >&2
    exit 1
  fi
fi

echo "=== [6/12] Markdown, offline links, spelling & prose ==="
rumdl check --no-cache .
mapfile -t md_files < <(
  find . -path './.direnv' -prune -o -path './target' -prune -o -path './build' -prune \
    -o -path './LICENSES' -prune -o -name '*.md' -print | sort
)
lychee --config lychee.toml --include-fragments "${md_files[@]}"
typos
vale --no-global --config "${VALE_CONFIG_PATH:-.vale.ini}" --minAlertLevel=error "${md_files[@]}"

echo "=== [7/12] Python QA, typing & offline test suites ==="
ruff check --no-cache .
if [ "$SCOPE" != static-only ] && [ -x "$REPO_ROOT/.direnv/ml-venv/bin/python" ]; then
  ty check --python "$REPO_ROOT/.direnv/ml-venv"
else
  ty check \
    python/src/macrodoc_dev/__init__.py \
    python/src/macrodoc_dev/__main__.py \
    python/src/macrodoc_dev/cli.py \
    python/src/macrodoc_dev/paths.py \
    python/src/macrodoc_dev/blender.py \
    python/src/macrodoc_dev/qa \
    python/src/macrodoc_dev/services \
    python/src/macrodoc_dev/bench \
    python/src/macrodoc_dev/icon \
    python/src/macrodoc_dev/cleanroom/__init__.py \
    python/src/macrodoc_dev/cleanroom/core \
    python/src/macrodoc_dev/cleanroom/blender \
    python/src/macrodoc_dev/cleanroom/colab \
    python/src/macrodoc_dev/colab_host \
    python/tests
fi
python3 -B -m pytest

echo "=== [8/12] Kotlin static analysis (Detekt) ==="
detekt --config apps/android/detekt.yml --input apps/android/app/src/main/kotlin,apps/android/app/src/test/kotlin

echo "=== [9/12] Clean-room ML contracts & platform metadata invariants ==="
docseg_json="$(macrodoc_py cleanroom docseg --check-contract)"
uvdoc_json="$(macrodoc_py cleanroom uvdoc --check-contract)"
printf '%s\n' "$docseg_json" | jq -e '.weights_license == "Apache-2.0" and (.dataset_provenance | contains("CC0-1.0"))' > /dev/null
printf '%s\n' "$uvdoc_json" | jq -e '.weights_license == "Apache-2.0" and (.dataset_provenance | contains("CC0-1.0"))' > /dev/null
if [ -x "$REPO_ROOT/packaging/fdroid/fetch-verified-onnxruntime-deps.sh" ]; then
  if grep -qi "PENDING_" "$REPO_ROOT/packaging/fdroid/ort-deps.sha256"; then
    echo "FAIL: packaging/fdroid/ort-deps.sha256 contains unpinned PENDING_* placeholder" >&2
    exit 1
  fi
  bash "$REPO_ROOT/packaging/fdroid/fetch-verified-onnxruntime-deps.sh" --check-only
fi
if grep -qiE '<(component|trust)[^>]+(com\.google\.android\.gms|com\.google\.mlkit|androidx\.appsearch|play-services)' "$REPO_ROOT/apps/android/gradle/verification-metadata.xml"; then
  echo "FAIL: forbidden Google proprietary artifact in verification-metadata.xml" >&2
  exit 1
fi
if [ -d apps/ios ]; then
  if rg -n -- '-lsqlite3' apps/ios/project.yml apps/ios/Macrodoc.xcodeproj/project.pbxproj; then
    echo "FAIL: system -lsqlite3 linkage collides with bundled SQLCipher in apps/ios" >&2
    exit 1
  fi
fi

if [ "$SCOPE" = static-only ]; then
  echo "m-check --static-only PASSED"
  exit 0
fi

if [ "$(uname -s)" = Darwin ]; then
  run_apple_checks
fi
run_rust_checks
echo "m-check PASSED"
