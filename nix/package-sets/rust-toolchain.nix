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
        overlays = [
          inputs.rust-overlay.overlays.default
          # Targeted agent bump: source the third-party ACP agents from a newer
          # nixpkgs-unstable (inputs.nixpkgs-agents) instead of the stale rev
          # nixos-modules pins. This is surgical — only these attrs change;
          # every other package still comes from the nixos-modules-pinned
          # nixpkgs, so the devshell / VM images / rust toolchain don't rebuild.
          # `git-from-nixpkgs-agents` (below) is an addition, not a change.
          # Version delta (old nixos-modules pin -> nixpkgs-agents HEAD):
          #   claude-agent-acp 0.32.0 -> 0.52.0
          #   codex-acp        0.12.0 -> 0.13.0
          #   opencode         1.14.31 -> 1.17.9
          #   goose-cli        1.28.0 -> 1.28.0 (unchanged upstream in nixpkgs)
          #   amp-cli          (absent in pin) -> 0.0.1782120930 (Sourcegraph agent)
          #   minimax-code     (absent in pin) -> llm-agents.nix's 0.7.6 (below)
          #
          # `amp-cli` is the REAL Sourcegraph coding agent (`bin/amp`, a Bun
          # single-executable). It is NOT present in the nixos-modules-pinned
          # nixpkgs at all, so it must be sourced from the newer nixpkgs-agents.
          # The pinned nixpkgs's `pkgs.amp` is a DIFFERENT package — Jordan
          # MacDonald's modal text editor — which used to shadow the agent in the
          # devshell; tools.nix now ships `pkgs.amp-cli` instead of `pkgs.amp`.
          (
            final: prev:
            let
              agentsPkgs = import inputs.nixpkgs-agents {
                inherit system;
                config.allowUnfree = true;
              };
            in
            {
              inherit (agentsPkgs)
                codex-acp
                claude-agent-acp
                goose-cli
                opencode
                amp-cli
                ;

              # Git for the development shells (nix/devshell.nix,
              # `versionControlSystems` in nix/package-sets/tools.nix) and the
              # git-hook check: 2.54.0, where the pinned nixpkgs has 2.53.0.
              # It has a name of its own because overriding `git` would rebuild
              # every package that depends on it. (`git-recent` is a different
              # package in nixpkgs.)
              git-from-nixpkgs-agents = agentsPkgs.git;

              # MiniMax Code (`mcode`, specs/3rd-Party-Agents/MiniMax-Code.md),
              # built from llm-agents.nix's expression (flake.nix
              # `llm-agents-minimax-code`) with nixpkgs-agents, which carries the
              # npm fetcher it needs. The expression takes three llm-agents-only
              # arguments: `versionCheckHomeHook` (a writable HOME for its
              # `mcode --version` install check), taken from the same source,
              # and `flake` (its maintainer list) and `mkUpdater` (its update
              # script), which do not affect the build and are stubbed.
              minimax-code =
                agentsPkgs.callPackage "${inputs.llm-agents-minimax-code}/packages/minimax-code/package.nix"
                  {
                    versionCheckHomeHook =
                      agentsPkgs.callPackage "${inputs.llm-agents-minimax-code}/packages/versionCheckHomeHook/package.nix"
                        { };
                    flake.lib.maintainers._74k1 = { };
                    mkUpdater = _: { };
                  };

              # One version of MiniMax Code's rolling window (nix/agent-versions.nix
              # `minimax-code`, MiniMax Code campaign M21): `minimax-code` with that
              # version's npm tarball, its lock file (nix/npm/minimax-code/) and
              # the fetched dependencies that lock pins. The build itself (the
              # `better-sqlite3` rebuild and the `mcode --version` install check)
              # is the expression's.
              minimax-code-version =
                {
                  version,
                  sourceHash,
                  npmDepsHash,
                  lockFile,
                }:
                let
                  src = agentsPkgs.runCommand "minimax-code-src-with-lock-${version}" { } ''
                    mkdir -p $out
                    tar -xzf ${
                      agentsPkgs.fetchurl {
                        url = "https://registry.npmjs.org/@minimax-ai/code/-/code-${version}.tgz";
                        hash = sourceHash;
                      }
                    } -C $out --strip-components=1
                    cp ${lockFile} $out/package-lock.json
                  '';
                in
                final.minimax-code.overrideAttrs (_: {
                  inherit version src;
                  name = "minimax-code-${version}";
                  npmDeps = agentsPkgs.fetchNpmDeps {
                    name = "minimax-code-${version}-npm-deps";
                    inherit src;
                    hash = npmDepsHash;
                    fetcherVersion = 2;
                  };
                  passthru = (final.minimax-code.passthru or { }) // {
                    agentHarborVersionOverride = true;
                  };
                });
            }
          )
        ];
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
