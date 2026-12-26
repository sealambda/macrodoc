# SPDX-License-Identifier: MPL-2.0
{
  pkgs,
  lib,
  extraSources,
}:

let
  rustupToolchain = (lib.importTOML ../rust-toolchain.toml).toolchain;
  rustToolchainWith =
    extraComponents:
    pkgs.rust-bin.fromRustupToolchain (
      rustupToolchain
      // {
        components = rustupToolchain.components ++ extraComponents;
        # Only a Mac can compile for Apple platforms.
        targets = [
          pkgs.stdenv.hostPlatform.rust.rustcTarget
        ]
        ++ lib.filter (
          target: pkgs.stdenv.hostPlatform.isDarwin || !lib.hasInfix "apple" target
        ) rustupToolchain.targets;
      }
    );
  rustToolchain = rustToolchainWith [ ];
  rustDevToolchain = rustToolchainWith [
    "rust-src"
    "rust-analyzer"
  ];

  # `build.gradle.kts` owns the Android versions, because F-Droid builds without Nix.
  androidVersion =
    name:
    builtins.head (
      builtins.match ".*${name} = \"([0-9.]+)\".*" (
        builtins.readFile ../apps/android/app/build.gradle.kts
      )
    );
  ndkVersion = androidVersion "ndkVersion";
  buildToolsVersion = androidVersion "buildToolsVersion";
  prebuiltTag = if pkgs.stdenv.hostPlatform.isDarwin then "darwin-x86_64" else "linux-x86_64";

  androidComposition = pkgs.androidenv.composeAndroidPackages {
    includeNDK = true;
    ndkVersions = [ ndkVersion ];
    platformVersions = [ "37" ];
    buildToolsVersions = [ buildToolsVersion ];
    includeCmake = false;
    includeEmulator = false;
    includeSystemImages = false;
    toolsVersion = null;
  };

  androidSdk = androidComposition.androidsdk;
  androidHome = "${androidSdk}/libexec/android-sdk";
  ndkRoot = "${androidHome}/ndk/${ndkVersion}";
  # Not from `ndkRoot`, so that the `rust` shell needs the NDK but not the whole SDK.
  ndkToolchainBin = "${androidComposition.ndk-bundle}/libexec/android-sdk/ndk/${ndkVersion}/toolchains/llvm/prebuilt/${prebuiltTag}/bin";
  diffoscopePkg = pkgs.diffoscopeMinimal.overridePythonAttrs (_: {
    doCheck = false;
  });

  # renovate: datasource=custom.endoflife-lts depName=oracle-jdk versioning=docker
  jdkVersion = "21";
  jdk = pkgs."jdk${jdkVersion}";

  shlibExt = if pkgs.stdenv.hostPlatform.isDarwin then ".dylib" else ".so";

  onnxruntimePkg = pkgs.onnxruntime;

  ortMp11Src = pkgs.fetchFromGitHub {
    name = "mp11-src";
    owner = "boostorg";
    repo = "mp11";
    tag = "boost-1.82.0";
    hash = "sha256-cLPvjkf2Au+B19PJNrUkTW/VPxybi1MpPxnIl4oo4/o=";
  };

  ortOnnxSrc = pkgs.fetchFromGitHub {
    name = "onnx-src";
    owner = "onnx";
    repo = "onnx";
    tag = "v1.21.0";
    hash = "sha256-eF6BdTwTuHh6ckuLGN1d6z2GLU47lPqtzu4zIv8+cTs=";
  };

  ortDlpackSrc = pkgs.fetchFromGitHub {
    name = "dlpack-src";
    owner = "dmlc";
    repo = "dlpack";
    rev = "5c210da409e7f1e51ddf445134a4376fdbd70d7d";
    hash = "sha256-YqgzCyNywixebpHGx16tUuczmFS5pjCz5WjR89mv9eI=";
  };

  # On Linux, Cargo links SQLCipher from this library, in the version that Cargo.lock fixes.
  libsqlite3Sys = lib.findFirst (
    p: p.name == "libsqlite3-sys"
  ) (throw "Cargo.lock lists no libsqlite3-sys") (lib.importTOML ../Cargo.lock).package;
  hostSqlcipher = pkgs.runCommandCC "macrodoc-host-sqlcipher-${libsqlite3Sys.version}" { } ''
    tar -xzf ${
      pkgs.fetchurl {
        name = "libsqlite3-sys-${libsqlite3Sys.version}.tar.gz";
        url = "https://static.crates.io/crates/libsqlite3-sys/libsqlite3-sys-${libsqlite3Sys.version}.crate";
        sha256 = libsqlite3Sys.checksum;
      }
    }
    source ${../scripts/m-common.sh}
    macrodoc_build_sqlcipher libsqlite3-sys-${libsqlite3Sys.version}/sqlcipher "$out" "$CC" "$AR" "$PWD"
  '';

  valeBundle = import ./vale.nix {
    inherit pkgs;
    inherit (extraSources)
      vale-std
      vale-modelese
      vale-global-english
      vale-a11y
      ;
  };
  valeStylesBundle = valeBundle.styles;
  valeConfigFile = valeBundle.config;

  # Deterministic offline git snapshot of RustSec/advisory-db for cargo-deny.
  advisoryDb =
    pkgs.runCommand "macrodoc-rustsec-advisory-db"
      {
        nativeBuildInputs = [ pkgs.git ];
      }
      ''
        mkdir -p "$out"
        cp -R "${extraSources.rustsec-advisory-db}/." "$out/"
        chmod -R u+w "$out"
        cd "$out"
        git init -q
        git config user.name "Macrodoc Nix Snapshot"
        git config user.email "noreply@macrodoc.local"
        GIT_AUTHOR_DATE="2026-12-15T00:00:00Z" \
          GIT_COMMITTER_DATE="2026-12-15T00:00:00Z" \
          git add -A
        GIT_AUTHOR_DATE="2026-12-15T00:00:00Z" \
          GIT_COMMITTER_DATE="2026-12-15T00:00:00Z" \
          git commit -q -m "RustSec advisory-db snapshot"
      '';

  pythonMl = pkgs.python3.withPackages (
    ps: with ps; [
      numpy
      onnx
      pillow
      pytest
      pyyaml
      setuptools
      zxing-cpp
    ]
  );

  notoFontsCjk = pkgs.noto-fonts-cjk-sans;

  # What Cargo needs to build and test the workspace.
  rustEnv = {
    CARGO_TARGET_AARCH64_LINUX_ANDROID_LINKER = "${ndkToolchainBin}/aarch64-linux-android37-clang";
    CC_aarch64_linux_android = "${ndkToolchainBin}/aarch64-linux-android37-clang";
    AR_aarch64_linux_android = "${ndkToolchainBin}/llvm-ar";
    ORT_DYLIB_PATH = "${onnxruntimePkg}/lib/libonnxruntime${shlibExt}";
    MACRODOC_ADVISORY_DB_SRC = "${advisoryDb}";
  }
  // lib.optionalAttrs pkgs.stdenv.hostPlatform.isLinux {
    SQLCIPHER_STATIC = "1";
    SQLCIPHER_LIB_DIR = "${hostSqlcipher}";
    SQLCIPHER_INCLUDE_DIR = "${hostSqlcipher}/include";
  };
in
{
  inherit
    rustToolchain
    rustDevToolchain
    rustEnv
    androidComposition
    androidSdk
    androidHome
    ndkVersion
    ndkRoot
    ndkToolchainBin
    diffoscopePkg
    jdk
    onnxruntimePkg
    pythonMl
    notoFontsCjk
    valeStylesBundle
    valeConfigFile
    advisoryDb
    ;

  env = rustEnv // {
    TYPST_FONT_PATHS = "${notoFontsCjk}/share/fonts";
    ANDROID_HOME = androidHome;
    ANDROID_SDK_ROOT = androidHome;
    ANDROID_NDK_HOME = ndkRoot;
    ANDROID_NDK_ROOT = ndkRoot;
    MACRODOC_ANDROID_BUILD_TOOLS = "${androidHome}/build-tools/${buildToolsVersion}";
    JAVA_HOME = "${jdk}";
    MACRODOC_ORT_SRC = "${onnxruntimePkg.src}";
    MACRODOC_ORT_SRC_ONNX = "${ortOnnxSrc}";
    MACRODOC_ORT_SRC_DLPACK = "${ortDlpackSrc}";
    MACRODOC_ORT_SRC_DATE = "${pkgs.howard-hinnant-date.src}";
    MACRODOC_ORT_SRC_MICROSOFT_GSL = "${pkgs.microsoft-gsl.src}";
    MACRODOC_ORT_SRC_MP11 = "${ortMp11Src}";
    VALE_STYLES_PATH = "${valeStylesBundle}";
    VALE_CONFIG_PATH = "${valeConfigFile}";
  };
}
