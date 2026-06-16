# Copyright 2025 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

# Rust toolchain configuration via rust-overlay.
#
# This module configures pkgs with rust-overlay and defines the Rust toolchain
# with all required extensions and cross-compilation targets.

{ inputs, ... }:
{
  perSystem =
    { pkgs, system, ... }:
    {
      # Configure pkgs with rust-overlay and unfree packages
      _module.args.pkgs = import inputs.nixpkgs {
        inherit system;
        overlays = [ inputs.rust-overlay.overlays.default ];
        config.allowUnfree = true; # Allow unfree packages like claude-code
      };

      legacyPackages =
        let
          rustToolchain = pkgs.rust-bin.stable.latest.minimal.override {
            extensions = [
              "rust-analyzer"
              "rustfmt"
              "clippy"
              "rust-src"
            ];
            targets =
              pkgs.lib.optionals (pkgs.stdenv.isDarwin && pkgs.stdenv.isAarch64) [
                "x86_64-apple-darwin"
              ]
              # aarch64-linux Rust std target kept for ad-hoc
              # cross-compilation via scripts/cross-compile/aarch64-linux.sh.
              # NOTE: SC27 superseded the SC15 use case for this lane —
              # the SC15 harness now boots flake-built NixOS base
              # images (Family A) so the cross-compile workaround is
              # no longer required there. Keeping the target available
              # for opportunistic developer use.
              ++ pkgs.lib.optional pkgs.stdenv.isDarwin "aarch64-unknown-linux-gnu"
              ++ pkgs.lib.optional pkgs.stdenv.isLinux "aarch64-unknown-linux-gnu";
          };

          # Nightly toolchain for rustdoc JSON generation (used by cargo-test-catalog)
          # The rustdoc --output-format json flag requires nightly Rust.
          rustToolchainNightly = pkgs.rust-bin.nightly.latest.minimal.override {
            extensions = [
              "rustfmt"
              "clippy"
              "rust-src"
            ];
          };
        in
        {
          inherit rustToolchain rustToolchainNightly;
        };
    };
}
