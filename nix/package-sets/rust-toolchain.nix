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
            targets = pkgs.lib.optionals (pkgs.stdenv.isDarwin && pkgs.stdenv.isAarch64) [
              "x86_64-apple-darwin"
            ];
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
