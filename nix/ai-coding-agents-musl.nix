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
  codexSrc = codexInput.packages.${pkgs.system}.codex-rs.src;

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
        "rmcp-0.9.0" = "sha256-0iPrpf0Ha/facO3p5e0hUKHBqGp/iS+C+OdS+pRKMOU=";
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
    ];

    buildInputs = with staticPkgs; [
      openssl.dev
    ];

    # Static linking for OpenSSL
    OPENSSL_STATIC = "1";
    OPENSSL_NO_VENDOR = "0";
    PKG_CONFIG_ALL_STATIC = "1";

    # Environment for pkg-config to find static OpenSSL
    env = {
      PKG_CONFIG_PATH = "${staticPkgs.openssl.dev}/lib/pkgconfig";
    };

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
  # ==========================================================================
  codex-acp-musl = staticPkgs.rustPlatform.buildRustPackage rec {
    pname = "codex-acp-musl";
    version = "0.9.2";

    src = pkgs.fetchFromGitHub {
      owner = "zed-industries";
      repo = "codex-acp";
      rev = "v${version}";
      hash = "sha256-UtfvuejBnciksytIkTE2yFLTTy5gIB/kbOg7abTBGqQ=";
    };

    cargoHash = "sha256-pCHmYa+5xkON2BoAh7RRe5lQeUqSNgqemt0stHQly6c=";

    # Skip tests for packaging
    doCheck = false;

    # Musl static build configuration
    CARGO_BUILD_TARGET = muslTarget;
    CARGO_BUILD_RUSTFLAGS = muslRustFlags;

    nativeBuildInputs = with staticPkgs; [
      pkg-config
    ];

    buildInputs = with staticPkgs; [
      openssl.dev
    ];

    # Static linking for OpenSSL
    OPENSSL_STATIC = "1";
    OPENSSL_NO_VENDOR = "0";
    PKG_CONFIG_ALL_STATIC = "1";

    # Environment for pkg-config to find static OpenSSL
    env = {
      PKG_CONFIG_PATH = "${staticPkgs.openssl.dev}/lib/pkgconfig";
    };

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
