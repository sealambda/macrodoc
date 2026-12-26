# SPDX-License-Identifier: MPL-2.0
{
  pkgs,
  lib,
  toolchains,
}:

let
  # What `m-check.sh --rust-only` runs, beside the Rust toolchain.
  rustPackages =
    with pkgs;
    [
      cargo-nextest
      cargo-deny
      cargo-shear
      llvmPackages.bintools-unwrapped
      git
      jq
      verapdf
    ]
    ++ lib.optionals stdenv.hostPlatform.isLinux [
      clang
      pkg-config
    ];

  corePackages = with pkgs; [
    toolchains.rustDevToolchain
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
    cmake
    ninja
    toolchains.jdk
    gradle_9
    toolchains.diffoscopePkg
    poppler-utils
    vale
    just
    zstd
    minisign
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

in
{
  rustShellPackages = [ toolchains.rustToolchain ] ++ rustPackages;
  appleShellPackages = [
    toolchains.rustToolchain
    pkgs.cargo-nextest
    pkgs.git
    pkgs.swiftlint
  ];
  allPackages = corePackages ++ rustPackages ++ darwinPackages;
}
