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
  claude-code = [ "2.1.143" ];

  # keep in sync with DIY_CODEX_VERSIONS in toolchain-versions.env
  codex = [ "0.131.0" ];
}
