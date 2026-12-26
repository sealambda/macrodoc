# SPDX-License-Identifier: MPL-2.0
{
  description = "Hermetic, zero-host-pollution Nix Flake environment for Macrodoc";

  inputs = {
    nixpkgs.url = "github:NixOS/nixpkgs/nixpkgs-unstable";
    rust-overlay = {
      url = "github:oxalica/rust-overlay";
      inputs.nixpkgs.follows = "nixpkgs";
    };
    vale-std = {
      url = "github:vale-cli/Std";
      flake = false;
    };
    vale-modelese = {
      url = "github:jdkato/Modelese";
      flake = false;
    };
    vale-global-english = {
      url = "github:jdkato/global-english";
      flake = false;
    };
    vale-a11y = {
      url = "github:jdkato/a11y";
      flake = false;
    };
    rustsec-advisory-db = {
      url = "github:RustSec/advisory-db";
      flake = false;
    };
  };

  outputs =
    {
      self,
      nixpkgs,
      rust-overlay,
      vale-std,
      vale-modelese,
      vale-global-english,
      vale-a11y,
      rustsec-advisory-db,
    }:
    let
      systems = [
        "aarch64-darwin"
        "x86_64-linux"
      ];

      # Scope unfree allowances strictly to Android SDK/NDK components so no
      # proprietary CLI or linter can enter packages.nix silently.
      allowedUnfreeAndroidPackages = [
        "android-sdk-build-tools"
        "android-sdk-cmdline-tools"
        "android-sdk-ndk"
        "android-sdk-platform-tools"
        "android-sdk-platforms"
        "android-sdk-tools"
        "build-tools"
        "cmake"
        "cmdline-tools"
        "ndk"
        "platform-tools"
        "platforms"
        "tools"
      ];

      extraSources = {
        inherit
          vale-std
          vale-modelese
          vale-global-english
          vale-a11y
          rustsec-advisory-db
          ;
      };

      forAllSystems =
        f:
        nixpkgs.lib.genAttrs systems (
          system:
          let
            pkgs = import nixpkgs {
              inherit system;
              overlays = [ rust-overlay.overlays.default ];
              config = {
                android_sdk.accept_license = true;
                allowUnfreePredicate = pkg: builtins.elem (nixpkgs.lib.getName pkg) allowedUnfreeAndroidPackages;
              };
            };
          in
          f system pkgs
        );

      cargoHomeHook = ''
        CARGO_HOME="$(source ${./scripts/m-common.sh} && macrodoc_default_cargo_home "$PWD")"
        export CARGO_HOME
      '';

      shellIsolationHook =
        pkgs: toolchains:
        ''
          REPO_ROOT="$(git rev-parse --show-toplevel 2>/dev/null || pwd)"
          export MACRODOC_REPO_ROOT="$REPO_ROOT"
          export SOURCE_DATE_EPOCH="1765411200"

          ${cargoHomeHook}
          export CARGO_NET_OFFLINE="true"
          export GRADLE_USER_HOME="$REPO_ROOT/.direnv/cache/gradle"
          export ANDROID_USER_HOME="$REPO_ROOT/.direnv/cache/android"
          unset ANDROID_PREFS_ROOT
          export ANDROID_EMULATOR_HOME="$REPO_ROOT/.direnv/cache/android/emulator"
          export UV_CACHE_DIR="$REPO_ROOT/.direnv/cache/uv"
          export UV_PROJECT_ENVIRONMENT="$REPO_ROOT/.direnv/ml-venv"
          export RUFF_CACHE_DIR="$REPO_ROOT/.direnv/cache/ruff"
          export UV_TOOL_DIR="$REPO_ROOT/.direnv/tools/uv-tools"
          export UV_TOOL_BIN_DIR="$REPO_ROOT/.direnv/tools/uv-tools/bin"
          export PIP_CACHE_DIR="$REPO_ROOT/.direnv/cache/pip"
          export MPLCONFIGDIR="$REPO_ROOT/.direnv/cache/matplotlib"
          if [ -z "''${GIT_CONFIG_GLOBAL:-}" ]; then
            if [ -f "''${XDG_CONFIG_HOME:-$HOME/.config}/git/config" ]; then
              export GIT_CONFIG_GLOBAL="''${XDG_CONFIG_HOME:-$HOME/.config}/git/config"
            elif [ -f "$HOME/.gitconfig" ]; then
              export GIT_CONFIG_GLOBAL="$HOME/.gitconfig"
            fi
          fi
          export XDG_CACHE_HOME="$REPO_ROOT/.direnv/cache/xdg"
          export XDG_DATA_HOME="$REPO_ROOT/.direnv/cache/xdg-data"
          export XDG_CONFIG_HOME="$REPO_ROOT/.direnv/cache/xdg-config"
          export XCODE_DERIVED_DATA_PATH="$REPO_ROOT/.direnv/cache/xcode/DerivedData"
          export XCODE_SOURCE_PACKAGES_PATH="$REPO_ROOT/.direnv/cache/xcode/SourcePackages"
          export BLENDER_USER_CONFIG="$REPO_ROOT/.direnv/cache/blender/config"
          export BLENDER_USER_SCRIPTS="$REPO_ROOT/.direnv/cache/blender/scripts"
          export BLENDER_USER_DATAFILES="$REPO_ROOT/.direnv/cache/blender/datafiles"
          export BLENDER_USER_EXTENSIONS="$REPO_ROOT/.direnv/cache/blender/extensions"
          export BLENDER_USER_RESOURCES="$REPO_ROOT/.direnv/cache/blender/resources"
          export CLOUDSDK_CONFIG="$REPO_ROOT/.direnv/cache/gcloud"
          export CLOUDSDK_CORE_DISABLE_USAGE_REPORTING="true"
          export CLOUDSDK_COMPONENT_MANAGER_DISABLE_UPDATE_CHECK="true"

          if [ -n "''${SSL_CERT_FILE:-}" ] && [ -z "''${CARGO_HTTP_CAINFO:-}" ]; then
            export CARGO_HTTP_CAINFO="$SSL_CERT_FILE"
          fi

          mkdir -p \
            "$CARGO_HOME" \
            "$REPO_ROOT/.direnv/cache/advisory-db" \
            "$GRADLE_USER_HOME" \
            "$ANDROID_USER_HOME" \
            "$UV_CACHE_DIR" \
            "$RUFF_CACHE_DIR" \
            "$UV_TOOL_DIR" \
            "$UV_TOOL_BIN_DIR" \
            "$PIP_CACHE_DIR" \
            "$MPLCONFIGDIR" \
            "$XDG_CACHE_HOME" \
            "$XDG_DATA_HOME" \
            "$XDG_CONFIG_HOME" \
            "$XCODE_DERIVED_DATA_PATH" \
            "$XCODE_SOURCE_PACKAGES_PATH" \
            "$BLENDER_USER_CONFIG" \
            "$BLENDER_USER_SCRIPTS" \
            "$BLENDER_USER_DATAFILES" \
            "$BLENDER_USER_EXTENSIONS" \
            "$BLENDER_USER_RESOURCES" \
            "$CLOUDSDK_CONFIG" \
            "$REPO_ROOT/.direnv/services"
          chmod 700 "$CLOUDSDK_CONFIG"
          ln -sfn "${toolchains.advisoryDb}" "$REPO_ROOT/.direnv/cache/advisory-db/advisory-db-3157b0e258782691"

          if [ -d "$REPO_ROOT/.git" ] && [ -w "$REPO_ROOT/.git/hooks" ] && [ -f "$REPO_ROOT/lefthook.yml" ] && command -v lefthook >/dev/null 2>&1; then
            (cd "$REPO_ROOT" && lefthook install >/dev/null 2>&1) || true
          fi
        ''
        + hostToolsHook pkgs;

      # Builds on a Mac use the Xcode toolchain of the host.
      hostToolsHook =
        pkgs:
        pkgs.lib.optionalString pkgs.stdenv.hostPlatform.isDarwin ''
          unset CC CXX LD AR NM RANLIB STRIP SDKROOT NIX_CFLAGS_COMPILE NIX_LDFLAGS DEVELOPER_DIR
          case ":$PATH:" in
            *:/usr/bin:*) ;;
            *) export PATH="$PATH:/usr/bin:/bin" ;;
          esac
        '';
    in
    {
      devShells = forAllSystems (
        _system: pkgs:
        let
          inherit (pkgs) lib;
          toolchains = import ./nix/toolchains.nix { inherit pkgs lib extraSources; };
          pkgSets = import ./nix/packages.nix { inherit pkgs lib toolchains; };
          scripts = import ./nix/scripts.nix { inherit pkgs lib toolchains; };
          hook = shellIsolationHook pkgs toolchains;
        in
        {
          default = pkgs.mkShellNoCC (
            toolchains.env
            // {
              name = "macrodoc-dev";
              packages = pkgSets.allPackages ++ scripts.allScripts;
              shellHook = hook;
            }
          );

          # Small enough for CI: only what `scripts/m-check.sh --rust-only` needs.
          rust = pkgs.mkShellNoCC (
            toolchains.rustEnv
            // {
              name = "macrodoc-rust";
              packages = pkgSets.rustShellPackages;
              shellHook = cargoHomeHook + hostToolsHook pkgs;
            }
          );
        }
        // lib.optionalAttrs pkgs.stdenv.hostPlatform.isDarwin {
          # The same for `scripts/m-check.sh --apple-only`.
          apple = pkgs.mkShellNoCC {
            name = "macrodoc-apple";
            packages = pkgSets.appleShellPackages;
            shellHook = cargoHomeHook + hostToolsHook pkgs;
          };
        }
      );

      packages = forAllSystems (
        _system: pkgs:
        let
          inherit (pkgs) lib;
          toolchains = import ./nix/toolchains.nix { inherit pkgs lib extraSources; };
          scripts = import ./nix/scripts.nix { inherit pkgs lib toolchains; };
        in
        {
          inherit (scripts)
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
            ;
        }
        // lib.optionalAttrs pkgs.stdenv.hostPlatform.isDarwin {
          inherit (scripts)
            m-ios
            m-ios-deploy
            m-icon
            m-hw-ios
            ;
        }
      );

      checks = forAllSystems (
        system: pkgs:
        import ./nix/checks.nix {
          inherit pkgs extraSources;
          inherit (pkgs) lib;
          packages = self.packages.${system};
        }
      );
    };
}
