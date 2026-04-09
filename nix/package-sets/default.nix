# Copyright 2025 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

# Package sets module aggregator.
#
# This module imports all package set definitions from the package-sets directory.
# Each sub-module contributes to legacyPackages, which can be consumed by other
# flake-parts modules (packages.nix, devshell.nix).
#
# Sub-modules:
# - rust-toolchain.nix: Rust toolchain with extensions and cross-compilation targets
# - python-env.nix: Python environment and related packages
# - tools.nix: Development tools, AI agents, terminal tools, and other package sets

{ ... }:
{
  imports = [
    ./rust-toolchain.nix
    ./python-env.nix
    ./tools.nix
    ./computer-use.nix
  ];
}
