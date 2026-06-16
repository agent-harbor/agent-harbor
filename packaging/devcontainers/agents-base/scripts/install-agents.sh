#!/usr/bin/env bash
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# SC11 — install the agentic CLIs into the Layer-2.5
# `agent-harbor-agents-base` image.
#
# Source of truth: `nix/package-sets/tools.nix`'s `aiCodingAgents`
# attribute. This script lists the same packages and installs each
# one individually so a missing package on a particular arch (e.g.
# `windsurf` on aarch64-linux, `crush` on darwin) doesn't take down
# the whole install — same disposition as the Nix attribute's
# `lib.optional` gating.
#
# We use `nix profile install` (single-user store) which lands
# binaries on /home/vscode/.nix-profile/bin (already on PATH from
# the Layer-2 nix.sh wiring).

set -uo pipefail

# Source the Nix profile so `nix` is on PATH for this script (Docker
# layers don't run /etc/profile.d).
# shellcheck disable=SC1091
source /home/vscode/.nix-profile/etc/profile.d/nix.sh

# Use the nixpkgs flake input pinned in the repo's flake.lock — but
# during devcontainer build we don't have access to the source repo,
# so fall back to a recent nixos-unstable revision. The downstream
# project image (Layer-3) will re-install against the project's
# flake.lock if alignment matters.
NIXPKGS_REF="${AH_AGENTS_NIXPKGS_REF:-github:NixOS/nixpkgs/nixos-unstable}"

# Canonical agent list (mirrors aiCodingAgents in nix/package-sets/tools.nix).
# Per-package gating mirrors the Nix attribute's optional() blocks: each
# package install is independent; failures are recorded but don't abort.
AGENTS=(
  "claude-code"
  "gemini-cli"
  "opencode"
  "qwen-code"
  "cursor-cli"
  "codex"
  "github-copilot-cli"
  "amp"
  "claude-code-acp"
  "codex-acp"
  "goose-cli"
)

# Linux-only agents (matches `lib.optional (!isDarwin) pkgs.crush` and
# `lib.optionals (system != "aarch64-linux") [ pkgs.windsurf ]` in the
# Nix definition). The devcontainer is always linux/* so the !isDarwin
# branch is satisfied.
case "$(uname -m)" in
x86_64 | amd64)
  AGENTS+=("crush" "windsurf")
  ;;
aarch64 | arm64)
  AGENTS+=("crush") # windsurf excluded on aarch64
  ;;
esac

OK_COUNT=0
FAIL_COUNT=0
FAILED=()

for agent in "${AGENTS[@]}"; do
  echo "==> installing $agent" >&2
  if nix profile install "${NIXPKGS_REF}#${agent}" 2>&1 | tail -3; then
    OK_COUNT=$((OK_COUNT + 1))
    echo "    ok: $agent" >&2
  else
    FAIL_COUNT=$((FAIL_COUNT + 1))
    FAILED+=("$agent")
    echo "    WARN: $agent install failed (continuing)" >&2
  fi
done

echo "==> install-agents: $OK_COUNT installed, $FAIL_COUNT failed" >&2
if ((FAIL_COUNT > 0)); then
  echo "    failed: ${FAILED[*]}" >&2
fi

# Exit success even when some failed — the layer is usable for the
# agents that did install; the consumer is supposed to verify via
# `.devcontainer/ah-healthcheck`.
exit 0
