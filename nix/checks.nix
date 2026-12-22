# SPDX-License-Identifier: MPL-2.0
{
  pkgs,
  lib,
  packages,
  extraSources,
}:

let
  toolchains = import ./toolchains.nix { inherit pkgs lib extraSources; };
  inherit (packages)
    m-env-doctor
    m-check
    m-pdfa
    m-ios
    m-ios-deploy
    m-icon
    m-android
    m-hw-ios
    m-hw-android
    m-services
    m-models
    m-train
    m-bench
    m-clean
    ;
in
{
  tooling-smoke =
    pkgs.runCommand "macrodoc-tooling-smoke"
      {
        nativeBuildInputs = [
          m-env-doctor
          m-check
          m-pdfa
          m-android
          m-hw-android
          m-services
          m-models
          m-train
          m-bench
          m-clean
          pkgs.jq
          pkgs.gnugrep
          pkgs.verapdf
          pkgs.poppler-utils
          pkgs.llvmPackages.bintools-unwrapped
          pkgs.cargo-deny
          pkgs.cargo-shear
          pkgs.cargo-nextest
          toolchains.diffoscopePkg
          pkgs.just
          pkgs.vale
          pkgs.shellcheck
          pkgs.shfmt
          pkgs.nixfmt
          pkgs.statix
          pkgs.deadnix
          pkgs.treefmt
          pkgs.lefthook
          pkgs.ruff
          pkgs.ty
          pkgs.ktfmt
          pkgs.detekt
          pkgs.clang-tools
          pkgs.taplo
          pkgs.biome
          pkgs.yamlfmt
          pkgs.yamllint
          pkgs.rumdl
          pkgs.lychee
          pkgs.typos
          pkgs.gitleaks
          pkgs.reuse
          pkgs.ast-grep
          pkgs.libxml2
          pkgs.uv
          pkgs.google-cloud-sdk
          pkgs.typst
        ]
        ++ lib.optionals pkgs.stdenv.hostPlatform.isDarwin [
          m-ios
          m-ios-deploy
          m-icon
          m-hw-ios
          pkgs.swiftlint
        ];
      }
      ''
        set -euo pipefail

        # 1. Verify all gate commands are installed and executable
        for cmd in m-env-doctor m-check m-pdfa m-android m-hw-android m-services m-models m-train m-bench m-clean; do
          test -x "$(command -v "$cmd")"
        done
        ${lib.optionalString pkgs.stdenv.hostPlatform.isDarwin ''
          test -x "$(command -v m-ios)"
          test -x "$(command -v m-ios-deploy)"
          test -x "$(command -v m-icon)"
          test -x "$(command -v m-hw-ios)"
          swiftlint version >/dev/null
        ''}

        # 2. Verify NDK r30 LTS ships API 37 clang + sysroot and toolchains.nix binds android37
        test -x "${toolchains.env.CC_aarch64_linux_android}"
        case "${toolchains.env.CC_aarch64_linux_android}" in
          *aarch64-linux-android37-clang) ;;
          *)
            echo "FAIL: CC_aarch64_linux_android must target android37, got ${toolchains.env.CC_aarch64_linux_android}" >&2
            exit 1
            ;;
        esac
        test -d "${toolchains.ndkRoot}/toolchains/llvm/prebuilt"
        sysroot_37="$(find "${toolchains.ndkRoot}/toolchains/llvm/prebuilt" -path '*/sysroot/usr/lib/aarch64-linux-android/37' -type d | head -n 1)"
        test -n "$sysroot_37"

        # 3. Verify pinned Vale styles and offline RustSec advisory DB exist in /nix/store
        test -d "${toolchains.valeStylesBundle}/Google"
        test -d "${toolchains.valeStylesBundle}/Modelese"
        test -d "${toolchains.valeStylesBundle}/Macrodoc"
        test -d "${toolchains.advisoryDb}/.git"
        test -f "${toolchains.advisoryDb}/README.md"

        # 4. Verify core verification and QA tools execute in Nix closure
        verapdf --version >/dev/null
        pdftoppm -v >/dev/null 2>&1
        llvm-readelf --version >/dev/null
        cargo-deny --version >/dev/null
        cargo-shear --version >/dev/null
        cargo-nextest --version >/dev/null
        diffoscope --version >/dev/null
        just --version >/dev/null
        vale --version >/dev/null
        shellcheck --version >/dev/null
        shfmt --version >/dev/null
        nixfmt --version >/dev/null
        statix --help >/dev/null
        deadnix --version >/dev/null
        treefmt --version >/dev/null
        lefthook version >/dev/null
        ruff --version >/dev/null
        ty --version >/dev/null
        ktfmt --help >/dev/null 2>&1
        detekt --version >/dev/null
        clang-format --version >/dev/null
        taplo --version >/dev/null
        biome --version >/dev/null
        yamlfmt -version >/dev/null
        yamllint --version >/dev/null
        rumdl --version >/dev/null
        lychee --version >/dev/null
        typos --version >/dev/null
        gitleaks version >/dev/null
        reuse --version >/dev/null
        ast-grep --version >/dev/null
        xmllint --version >/dev/null 2>&1
        uv --version >/dev/null
        CLOUDSDK_CONFIG="$TMPDIR/gcloud-smoke" \
          CLOUDSDK_CORE_DISABLE_USAGE_REPORTING=true \
          CLOUDSDK_COMPONENT_MANAGER_DISABLE_UPDATE_CHECK=true \
          gcloud version >/dev/null
        typst --version >/dev/null
        # Not `grep -q`: it exits on the first match, and under `pipefail` typst then
        # fails the build with SIGPIPE (exit 141) when it is still writing.
        typst fonts --ignore-system-fonts --font-path "${toolchains.notoFontsCjk}/share/fonts" | grep -i "Noto Sans CJK" >/dev/null

        # 5. Verify m-services preserves default status, exposes e2e and packs-up, and cleans up via EXIT trap
        smoke_repo="$TMPDIR/smoke-repo"
        mkdir -p "$smoke_repo"
        (
          cd "$smoke_repo"
          status_out="$(MACRODOC_REPO_ROOT="$smoke_repo" m-services)"
          echo "$status_out" | grep -q "git-http/lfs running: no"
          echo "$status_out" | grep -q "packs-server running: no"
          set +e
          usage_out="$(MACRODOC_REPO_ROOT="$smoke_repo" m-services invalid_subcommand 2>&1)"
          rc=$?
          train_out="$(MACRODOC_REPO_ROOT="$smoke_repo" m-train invalid_subcommand 2>&1)"
          train_rc=$?
          bench_out="$(MACRODOC_REPO_ROOT="$smoke_repo" m-bench invalid_subcommand 2>&1)"
          bench_rc=$?
          set -e
          test "$rc" -eq 2
          echo "$usage_out" | grep -q "e2e"
          echo "$usage_out" | grep -q "packs-up"
          test "$train_rc" -eq 2
          echo "$train_out" | grep -q "parity"
          echo "$train_out" | grep -q "cloud-auth"
          test "$bench_rc" -eq 2
          echo "$bench_out" | grep -q "bradley-terry"
        )
        grep -q "trap 'do_down || true' EXIT" "$(command -v m-services)"

        # 6. Verify m-pdfa enforces strict veraPDF 2b + multi-tile bench without --allow-missing
        grep -q "verapdf --flavour 2b" "$(command -v m-pdfa)"
        grep -q "macrodoc-pipeline-bench" "$(command -v m-pdfa)"
        if grep -q -- "--allow-missing" "$(command -v m-pdfa)"; then
          echo "FAIL: m-pdfa must not pass --allow-missing to verapdf" >&2
          exit 1
        fi

        touch "$out"
      '';

  # The mobile apps build ONNX Runtime from the nixpkgs source and from the archives in this list.
  ort-deps-version =
    pkgs.runCommand "macrodoc-ort-deps-version"
      {
        version = toolchains.onnxruntimePkg.version;
        manifest = ../packaging/fdroid/ort-deps.sha256;
      }
      ''
        if ! grep -qF " onnxruntime-v$version.tar.gz " "$manifest"; then
          echo "FAIL: nixpkgs has ONNX Runtime $version, but packaging/fdroid/ort-deps.sha256 lists another version." >&2
          echo "Update that list and the ort*Src pins in nix/toolchains.nix from cmake/deps.txt of ONNX Runtime $version, then run m-check, m-ios, and m-android." >&2
          exit 1
        fi
        touch "$out"
      '';

  repo-static-qa =
    pkgs.runCommand "macrodoc-repo-static-qa"
      {
        nativeBuildInputs = [ m-check ];
        # lychee builds its TLS client even with `offline = true`, and on Linux that
        # client refuses to start without a root store; the sandbox has none.
        SSL_CERT_FILE = "${pkgs.cacert}/etc/ssl/certs/ca-bundle.crt";
      }
      ''
        set -euo pipefail
        export HOME="$TMPDIR/home"
        export XDG_CACHE_HOME="$TMPDIR/xdg-cache"
        export XDG_CONFIG_HOME="$TMPDIR/xdg-config"
        export XDG_DATA_HOME="$TMPDIR/xdg-data"
        export RUFF_CACHE_DIR="$TMPDIR/ruff-cache"
        mkdir -p "$HOME" "$XDG_CACHE_HOME" "$XDG_CONFIG_HOME" "$XDG_DATA_HOME" "$RUFF_CACHE_DIR"

        repo="$TMPDIR/repo"
        cp -R "${../.}" "$repo"
        chmod -R u+w "$repo"

        MACRODOC_REPO_ROOT="$repo" m-check --static-only
        touch "$out"
      '';
}
