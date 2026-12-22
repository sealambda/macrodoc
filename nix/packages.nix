# SPDX-License-Identifier: MPL-2.0
{
  pkgs,
  lib,
  toolchains,
}:

let
  corePackages = with pkgs; [
    toolchains.rustToolchain
    toolchains.androidSdk
    toolchains.onnxruntimePkg
    toolchains.pythonMl
    toolchains.notoFontsCjk
    typst
    uv
    google-cloud-sdk
    shellcheck
    shfmt
    nixfmt
    statix
    deadnix
    treefmt
    lefthook
    cargo-nextest
    cargo-deny
    cargo-shear
    ruff
    ty
    ktfmt
    detekt
    clang-tools
    taplo
    biome
    yamlfmt
    yamllint
    rumdl
    lychee
    typos
    gitleaks
    reuse
    ast-grep
    llvmPackages.bintools-unwrapped
    cmake
    ninja
    toolchains.jdk
    gradle_9
    toolchains.diffoscopePkg
    verapdf
    poppler-utils
    vale
    just
    jq
    zstd
    minisign
    git
    git-lfs
    curl
    libxml2
    ripgrep
    coreutils
    findutils
    gnugrep
    gawk
    gnutar
    gzip
    gnused
    which
    unzip
  ];

  darwinPackages = lib.optionals pkgs.stdenv.hostPlatform.isDarwin (
    with pkgs;
    [
      xcodegen
      container
      swiftlint
    ]
  );

  linuxPackages = lib.optionals pkgs.stdenv.hostPlatform.isLinux (
    with pkgs;
    [
      clang
      pkg-config
    ]
  );
in
{
  inherit corePackages darwinPackages linuxPackages;
  allPackages = corePackages ++ darwinPackages ++ linuxPackages;
}
