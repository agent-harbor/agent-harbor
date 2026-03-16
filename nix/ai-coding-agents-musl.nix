# Copyright 2025 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# Musl static builds for AI coding agents (codex, codex-acp)
#
# These builds produce fully static binaries that work on any Linux distribution
# without glibc version dependencies. This is critical for cross-distro compatibility
# in lightweight deb/rpm packages.
#
# Source repositories:
#   - codex: github:blocksense-network/codex (our fork of OpenAI's codex)
#   - codex-acp: github:zed-industries/codex-acp (ACP-compatible codex wrapper)
#
# Usage in packages.nix:
#   aiMuslBuilds = import ./ai-coding-agents-musl.nix {
#     inherit pkgs;
#     codexInput = inputs'.codex;
#   };
#
{ pkgs, codexInput }:

let
  # Use pkgsStatic for musl-based static builds
  staticPkgs = pkgs.pkgsStatic;

  # Common Rust build settings for musl static linking
  muslRustFlags = "-C target-feature=+crt-static -C link-arg=-static";
  muslTarget = "x86_64-unknown-linux-musl";

  # Codex source from our fork - use the input's source
  # Note: codexInput is inputs'.codex from flake-parts, which already has the
  # per-system packages resolved (inputs'.codex.packages.codex-rs)
  codexSrc = codexInput.packages.codex-rs.src;

  # ==========================================================================
  # Codex Musl Static Build
  # ==========================================================================
  # Builds the codex CLI as a fully static musl binary.
  # This is our fork of OpenAI's codex with AH-specific patches.
  # ==========================================================================
  codex-musl = staticPkgs.rustPlatform.buildRustPackage {
    pname = "codex-musl";
    version = "0.1.0";

    src = codexSrc;

    cargoLock = {
      lockFile = "${codexSrc}/Cargo.lock";
      outputHashes = {
        "ratatui-0.29.0" = "sha256-HBvT5c8GsiCxMffNjJGLmHnvG77A6cqEL+1ARurBXho=";
        "crossterm-0.28.1" = "sha256-6qCtfSMuXACKFb9ATID39XyFDIEMFDmbx6SSmNe+728=";
        "nucleo-0.5.0" = "sha256-Hm4SxtTSBrcWpXrtSqeO0TACbUxq3gizg1zD/6Yw/sI=";
        "nucleo-matcher-0.3.1" = "sha256-Hm4SxtTSBrcWpXrtSqeO0TACbUxq3gizg1zD/6Yw/sI=";
        "runfiles-0.1.0" = "sha256-uJpVLcQh8wWZA3GPv9D8Nt43EOirajfDJ7eq/FB+tek=";
        "tokio-tungstenite-0.28.0" = "sha256-hJAkvWxDjB9A9GqansahWhTmj/ekcelslLUTtwqI7lw=";
        "tungstenite-0.27.0" = "sha256-AN5wql2X2yJnQ7lnDxpljNw0Jua40GtmT+w3wjER010=";
      };
    };

    # Build only the codex CLI binary
    cargoBuildFlags = [
      "-p"
      "codex-cli"
    ];

    # Skip tests for packaging (they require network access)
    doCheck = false;

    # Musl static build configuration
    CARGO_BUILD_TARGET = muslTarget;
    CARGO_BUILD_RUSTFLAGS = muslRustFlags;

    nativeBuildInputs = with staticPkgs; [
      pkg-config
      perl # Required by openssl-sys to build OpenSSL from source
    ];

    buildInputs = with staticPkgs; [
      openssl.dev
      openssl.out
      libcap.dev
      libcap.lib
    ];

    # Static linking for OpenSSL - use Nix-provided OpenSSL, not vendor
    OPENSSL_STATIC = "1";
    OPENSSL_NO_VENDOR = "1"; # Don't build OpenSSL from source, use Nix's
    PKG_CONFIG_ALL_STATIC = "1";
    OPENSSL_LIB_DIR = "${staticPkgs.openssl.out}/lib";
    OPENSSL_INCLUDE_DIR = "${staticPkgs.openssl.dev}/include";

    meta = with pkgs.lib; {
      description = "Codex CLI (musl static build)";
      homepage = "https://github.com/blocksense-network/codex";
      license = licenses.asl20;
      platforms = [ "x86_64-linux" ];
    };
  };

  # ==========================================================================
  # Codex-ACP Musl Static Build
  # ==========================================================================
  # Builds codex-acp as a fully static musl binary.
  # This is the ACP (Agent Communication Protocol) compatible wrapper for Codex.
  #
  # v0.10.0+ requires two extra build inputs that Cargo vendoring loses:
  #   1. node-version.txt — codex-core's js_repl/mod.rs uses include_str!
  #   2. bubblewrap sources — codex-linux-sandbox's build.rs compiles a vendored bwrap
  # ==========================================================================
  codexAcpVersion = "0.10.0";
  codexRev = "ab7a5b87a9e455235f65637f1675c03051481c87";

  codexAcpNodeVersionFile = pkgs.fetchurl {
    url = "https://raw.githubusercontent.com/zed-industries/codex/${codexRev}/codex-rs/node-version.txt";
    hash = "sha256-QTcJTneSy0n+Gv3cP4cgjw70rf7306zR3vAZh4bTk8I=";
  };

  codexUpstreamSrc = pkgs.fetchFromGitHub {
    owner = "zed-industries";
    repo = "codex";
    rev = codexRev;
    hash = "sha256-uhT2jQUKuefLjGl39E2YZ9fRPL/f/TvVldvv/9EKQK8=";
  };

  codex-acp-musl = staticPkgs.rustPlatform.buildRustPackage rec {
    pname = "codex-acp-musl";
    version = codexAcpVersion;

    src = pkgs.fetchFromGitHub {
      owner = "zed-industries";
      repo = "codex-acp";
      rev = "v${version}";
      hash = "sha256-pFlQ1ETjSfZ9oDhJ3J6AWgTyfLSPWf6oFJ/UiOTqVU8=";
    };

    cargoHash = "sha256-70CHZYLRRQJE42ZqARVl4gUryuUGFwhKBHGCALWdCJ4=";

    # Place node-version.txt where codex-core's include_str! expects it.
    # The vendor dir is named "${pname}-${version}-vendor" by buildRustPackage.
    preBuild = ''
      cp ${codexAcpNodeVersionFile} "$NIX_BUILD_TOP/${pname}-${version}-vendor/node-version.txt"
    '';

    # Point codex-linux-sandbox build.rs at the vendored bubblewrap source
    CODEX_BWRAP_SOURCE_DIR = "${codexUpstreamSrc}/codex-rs/vendor/bubblewrap";

    # Skip tests for packaging
    doCheck = false;

    # Musl static build configuration
    CARGO_BUILD_TARGET = muslTarget;
    CARGO_BUILD_RUSTFLAGS = muslRustFlags;

    nativeBuildInputs = with staticPkgs; [
      pkg-config
      perl # Required by openssl-sys to build OpenSSL from source
    ];

    buildInputs = with staticPkgs; [
      openssl.dev
      openssl.out
      libcap
    ];

    # Static linking for OpenSSL - use Nix-provided OpenSSL, not vendor
    OPENSSL_STATIC = "1";
    OPENSSL_NO_VENDOR = "1"; # Don't build OpenSSL from source, use Nix's
    PKG_CONFIG_ALL_STATIC = "1";
    OPENSSL_LIB_DIR = "${staticPkgs.openssl.out}/lib";
    OPENSSL_INCLUDE_DIR = "${staticPkgs.openssl.dev}/include";

    meta = with pkgs.lib; {
      description = "Codex-ACP - ACP-compatible coding agent (musl static build)";
      homepage = "https://github.com/zed-industries/codex-acp";
      license = licenses.asl20;
      platforms = [ "x86_64-linux" ];
    };
  };

in
{
  # Export the musl builds
  inherit codex-musl codex-acp-musl;

  # ==========================================================================
  # Portable wrappers for packaging
  # ==========================================================================
  # These are simple wrappers that copy the musl binaries to a clean output.
  # Used by ai-coding-agents-portable in packages.nix.
  # ==========================================================================

  codex-portable-musl = pkgs.runCommand "codex-portable-musl" { } ''
    mkdir -p $out/bin
    cp ${codex-musl}/bin/codex $out/bin/codex
  '';

  codex-acp-portable-musl = pkgs.runCommand "codex-acp-portable-musl" { } ''
    mkdir -p $out/bin
    cp ${codex-acp-musl}/bin/codex-acp $out/bin/codex-acp
  '';
}
