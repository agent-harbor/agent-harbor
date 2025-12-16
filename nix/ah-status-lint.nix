# Copyright 2025 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

# Standalone Nix package for ah-status-lint.
#
# This derivation is intentionally isolated from the main Rust workspace to ensure
# Nix caching works correctly across multiple git worktrees. The source input is
# limited to only the files in crates/ah-status-lint/, so the derivation hash
# remains stable regardless of changes to other parts of the repository.
#
# The crate has its own Cargo.lock (generated with `cargo generate-lockfile` in an
# isolated directory) and explicit dependency versions (no `workspace = true`),
# making it fully self-contained.
#
# Usage in flake.nix:
#   imports = [ ./nix/ah-status-lint.nix ];
#
# The package is then available as:
#   packages.ah-status-lint

{ inputs, ... }:
let
  # The crate source directory, relative to the flake root.
  # Using inputs.self ensures we get the correct store path.
  crateRoot = inputs.self + "/crates/ah-status-lint";
in
{
  perSystem =
    { pkgs, ... }:
    {
      packages.ah-status-lint = pkgs.rustPlatform.buildRustPackage {
        pname = "ah-status-lint";
        version = "0.1.0";

        # Source is limited to just this crate's directory.
        # The hash will only change when files in crates/ah-status-lint/ change,
        # not when other parts of the repository change.
        src = crateRoot;

        cargoLock = {
          # Uses the standalone Cargo.lock in the crate directory.
          # To regenerate: copy crate to /tmp, run `cargo generate-lockfile`, copy back.
          lockFile = crateRoot + "/Cargo.lock";
        };

        meta = with pkgs.lib; {
          description = "Linter for Agent Harbor status.org files";
          license = licenses.agpl3Only;
          mainProgram = "ah-status-lint";
        };
      };
    };
}
