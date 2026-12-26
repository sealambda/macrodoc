# SPDX-License-Identifier: MPL-2.0
{
  pkgs,
  lib,
  toolchains,
}:

let
  commonRuntimeInputs = [
    toolchains.rustToolchain
    toolchains.androidSdk
    pkgs.cargo-nextest
    pkgs.cargo-deny
    pkgs.cargo-shear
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
    pkgs.shfmt
    pkgs.nixfmt
    pkgs.statix
    pkgs.deadnix
    pkgs.llvmPackages.bintools-unwrapped
    pkgs.cmake
    pkgs.ninja
    toolchains.jdk
    pkgs.gradle_9
    toolchains.diffoscopePkg
    pkgs.verapdf
    pkgs.poppler-utils
    pkgs.vale
    pkgs.just
    pkgs.jq
    pkgs.zstd
    pkgs.minisign
    pkgs.git
    pkgs.git-lfs
    pkgs.curl
    toolchains.pythonMl
    pkgs.typst
    pkgs.uv
    pkgs.google-cloud-sdk
    pkgs.shellcheck
    pkgs.libxml2
    pkgs.ripgrep
    pkgs.coreutils
    pkgs.findutils
    pkgs.gnugrep
    pkgs.gawk
    pkgs.gnutar
    pkgs.gzip
    pkgs.gnused
    pkgs.which
    pkgs.unzip
    pkgs.ncurses
  ]
  ++ lib.optionals pkgs.stdenv.hostPlatform.isDarwin [
    pkgs.xcodegen
    pkgs.container
    pkgs.swiftlint
  ];

  nixEnvExports = ''
    export TYPST_FONT_PATHS="''${TYPST_FONT_PATHS:-${toolchains.env.TYPST_FONT_PATHS}}"
    export ANDROID_HOME="${toolchains.env.ANDROID_HOME}"
    export ANDROID_SDK_ROOT="${toolchains.env.ANDROID_SDK_ROOT}"
    export ANDROID_NDK_HOME="${toolchains.env.ANDROID_NDK_HOME}"
    export ANDROID_NDK_ROOT="${toolchains.env.ANDROID_NDK_ROOT}"
    export MACRODOC_ANDROID_BUILD_TOOLS="${toolchains.env.MACRODOC_ANDROID_BUILD_TOOLS}"
    export JAVA_HOME="${toolchains.env.JAVA_HOME}"
    export CARGO_TARGET_AARCH64_LINUX_ANDROID_LINKER="${toolchains.env.CARGO_TARGET_AARCH64_LINUX_ANDROID_LINKER}"
    export CC_aarch64_linux_android="${toolchains.env.CC_aarch64_linux_android}"
    export AR_aarch64_linux_android="${toolchains.env.AR_aarch64_linux_android}"
    export ORT_DYLIB_PATH="''${ORT_DYLIB_PATH:-${toolchains.env.ORT_DYLIB_PATH}}"
    export MACRODOC_ORT_SRC="''${MACRODOC_ORT_SRC:-${toolchains.env.MACRODOC_ORT_SRC}}"
    export MACRODOC_ORT_SRC_ONNX="''${MACRODOC_ORT_SRC_ONNX:-${toolchains.env.MACRODOC_ORT_SRC_ONNX}}"
    export MACRODOC_ORT_SRC_DLPACK="''${MACRODOC_ORT_SRC_DLPACK:-${toolchains.env.MACRODOC_ORT_SRC_DLPACK}}"
    export MACRODOC_ORT_SRC_DATE="''${MACRODOC_ORT_SRC_DATE:-${toolchains.env.MACRODOC_ORT_SRC_DATE}}"
    export MACRODOC_ORT_SRC_MICROSOFT_GSL="''${MACRODOC_ORT_SRC_MICROSOFT_GSL:-${toolchains.env.MACRODOC_ORT_SRC_MICROSOFT_GSL}}"
    export MACRODOC_ORT_SRC_MP11="''${MACRODOC_ORT_SRC_MP11:-${toolchains.env.MACRODOC_ORT_SRC_MP11}}"
    export VALE_STYLES_PATH="''${VALE_STYLES_PATH:-${toolchains.env.VALE_STYLES_PATH}}"
    export VALE_CONFIG_PATH="''${VALE_CONFIG_PATH:-${toolchains.env.VALE_CONFIG_PATH}}"
    export MACRODOC_ADVISORY_DB_SRC="''${MACRODOC_ADVISORY_DB_SRC:-${toolchains.env.MACRODOC_ADVISORY_DB_SRC}}"
    export MACRODOC_NIX_TERMINFO_DIRS="${pkgs.ncurses}/share/terminfo:/usr/share/terminfo"
    export MACRODOC_PYTHON_SRC="${../python/src}"
    export MACRODOC_NIX_CONTAINER_BIN="${lib.optionalString pkgs.stdenv.hostPlatform.isDarwin "${pkgs.container}/bin/container"}"
  ''
  + lib.optionalString pkgs.stdenv.hostPlatform.isLinux ''
    export SQLCIPHER_STATIC="${toolchains.env.SQLCIPHER_STATIC}"
    export SQLCIPHER_LIB_DIR="${toolchains.env.SQLCIPHER_LIB_DIR}"
    export SQLCIPHER_INCLUDE_DIR="${toolchains.env.SQLCIPHER_INCLUDE_DIR}"
  '';

  commonScript = builtins.readFile ../scripts/m-common.sh;
  commonSourceDir = pkgs.linkFarm "macrodoc-shellcheck-sources" [
    {
      name = "scripts/m-common.sh";
      path = ../scripts/m-common.sh;
    }
  ];

  mkScript =
    {
      name,
      file,
      extraInputs ? [ ],
    }:
    pkgs.writeShellApplication {
      inherit name;
      runtimeInputs = commonRuntimeInputs ++ extraInputs;
      checkPhase = ''
        runHook preCheck
        ${pkgs.stdenv.shellDryRun} "$target"
        ${pkgs.shellcheck}/bin/shellcheck -x -P "${commonSourceDir}" "$target"
        runHook postCheck
      '';
      text = ''
        ${nixEnvExports}
        ${commonScript}
        ${builtins.readFile file}
      '';
    };

  m-env-doctor = mkScript {
    name = "m-env-doctor";
    file = ../scripts/m-env-doctor.sh;
  };
  m-check = mkScript {
    name = "m-check";
    file = ../scripts/m-check.sh;
  };
  m-pdfa = mkScript {
    name = "m-pdfa";
    file = ../scripts/m-pdfa.sh;
  };
  m-ios = mkScript {
    name = "m-ios";
    file = ../scripts/m-ios.sh;
  };
  m-ios-deploy = mkScript {
    name = "m-ios-deploy";
    file = ../scripts/m-ios-deploy.sh;
  };
  m-icon = mkScript {
    name = "m-icon";
    file = ../scripts/m-icon.sh;
  };
  m-android = mkScript {
    name = "m-android";
    file = ../scripts/m-android.sh;
  };
  m-hw-ios = mkScript {
    name = "m-hw-ios";
    file = ../scripts/m-hw-ios.sh;
  };
  m-hw-android = mkScript {
    name = "m-hw-android";
    file = ../scripts/m-hw-android.sh;
  };
  m-models = mkScript {
    name = "m-models";
    file = ../scripts/m-models.sh;
  };
  m-services = mkScript {
    name = "m-services";
    file = ../scripts/m-services.sh;
    extraInputs = [ m-models ];
  };
  m-train = mkScript {
    name = "m-train";
    file = ../scripts/m-train.sh;
  };
  m-bench = mkScript {
    name = "m-bench";
    file = ../scripts/m-bench.sh;
  };
  m-clean = mkScript {
    name = "m-clean";
    file = ../scripts/m-clean.sh;
    extraInputs = [ m-services ];
  };
in
{
  inherit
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
  allScripts = [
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
  ]
  ++ lib.optionals pkgs.stdenv.hostPlatform.isDarwin [
    m-ios
    m-ios-deploy
    m-icon
    m-hw-ios
  ];
}
