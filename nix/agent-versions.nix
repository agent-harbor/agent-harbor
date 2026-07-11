# Copyright 2025 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

# Nix-side mirror of the plural version lists from
# scripts/windows-devenv/toolchain-versions.env, added under M1/M3 of the
# Multi-Version Agent Compatibility milestone. See
# specs/Public/Multi-Version-Agent-Compatibility.milestones.org (M1 for the
# plural-key schema, M3 for the Nix packaging side).
#
# ┌──────────────────────────────────────────────────────────────────────┐
# │  KEEP IN SYNC WITH toolchain-versions.env:                           │
# │    claude-code  ⇄  DIY_CLAUDE_CODE_VERSIONS                          │
# │    codex        ⇄  DIY_CODEX_VERSIONS                                │
# └──────────────────────────────────────────────────────────────────────┘
#
# The singular DIY_CLAUDE_CODE_VERSION / DIY_CODEX_VERSION pins are the
# "default" versions that the interactive `claude` / `codex` shims point to;
# the plural lists mirrored here are supersets that always contain the
# singular value plus every additional release still inside the rolling
# two-month compatibility window.
#
# Contract for adding a new version to either list:
#   1. Add the version to the matching DIY_*_VERSIONS list in
#      scripts/windows-devenv/toolchain-versions.env (with the corresponding
#      CLAUDE_CODE_SHA256_<VER>_* / CODEX_SHA256_<VER>_* entries).
#   2. Add the version here.  If the new version differs from the version
#      the pinned nixpkgs input provides, extend the packaging in
#      nix/package-sets/tools.nix with the per-version fetchurl hash — the
#      helper there currently rejects any version not covered by the pinned
#      pkgs.claude-code / pkgs.codex, precisely so this contract is loud.
#   3. Land a matching `agent-requests/<tool>/<version>/` archive directory
#      (M5) so the M4 per-version test matrix does not fail the M6 archive
#      gate.
#
# The M4 test matrix iterates whatever the dev shell publishes at run time
# via AH_INSTALLED_CLAUDE_CODE_VERSIONS / AH_INSTALLED_CODEX_VERSIONS.  On
# Nix hosts that comes from the lists below; on Windows DIY hosts it comes
# from the plural env keys.  Drift between the two files therefore shows up
# only as a different set of per-version sub-tests per host — the M6 CI
# gate enforces the "every installed version has an archive" invariant on
# both sides.
#
# A symmetric loader that reads the plural keys from toolchain-versions.env
# directly (so this file becomes derived rather than authoritative) is
# possible but intentionally left as a follow-up: it would require the Nix
# eval to read from a path outside the flake sources or a build-time codegen
# step, both of which complicate the packaging graph enough that keeping
# the mirror short and hand-maintained is preferable while the lists
# contain only a handful of versions each.
{
  # keep in sync with DIY_CLAUDE_CODE_VERSIONS in toolchain-versions.env
  claude-code-default = "2.1.143";
  claude-code = [ "2.1.143" ];

  # Checksums from the vendor-published manifest at
  # https://downloads.claude.ai/claude-code-releases/2.1.143/manifest.json.
  # Nix packages the native binary directly on all supported host systems.
  claude-code-sha256."2.1.143" = {
    "darwin-arm64" = "2701c6cfd68483f8faf0316a1ba6481a1455a90645ada179f0c48d8c36d722ef";
    "darwin-x64" = "bc8ff4ce02b765a033808fb596f9522306cbe5c50d21344ed8752c08966f362c";
    "linux-arm64" = "32e8edc4a5c3c41d18607c75d1b8e7bec643330c03e266be46ac3b41a446c4eb";
    "linux-x64" = "f75fdc3ff9d9cd494b86192f9e349b5c5c6d3970ed4d5cd5c7b330c5a2b1dcc4";
  };

  # keep in sync with DIY_CODEX_VERSIONS in toolchain-versions.env
  codex-default = "0.131.0";
  codex = [ "0.131.0" ];

  # Official release tarball targets and digests from
  # https://github.com/openai/codex/releases/tag/rust-v0.131.0.
  codex-sources."0.131.0" = {
    "darwin-arm64" = {
      target = "aarch64-apple-darwin";
      sha256 = "5997e22af1a05ec303be6e06a9f8cd950da38da4b909b6819747f1782e66825c";
    };
    "darwin-x64" = {
      target = "x86_64-apple-darwin";
      sha256 = "7359093511b8b99c8ed06f4500d2148515a719e4c256d5d115e960d4b8a9630b";
    };
    "linux-arm64" = {
      target = "aarch64-unknown-linux-musl";
      sha256 = "dfef7c98b67bd1cc857ef5c505b6eee78872610e6bcdc19dc174d695a56082b6";
    };
    "linux-x64" = {
      target = "x86_64-unknown-linux-musl";
      sha256 = "f5b26732b76c9543742f7937a7c88f879e00c0a73b673008043a5cee63e8361d";
    };
  };
}
