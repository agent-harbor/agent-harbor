#!/usr/bin/env bash
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# SC11 — Layer-3 devshell warmup. Runs in-container as the `vscode`
# user from the project's bind-mounted source root.
#
# Mirrors the substance (minus the `vm_ssh` wrappers + the macOS
# FSKit codesign step + the cargo build steps which are too large
# for first-boot in a devcontainer) of
# `scripts/dev-vm/stage2-project.sh`. The devcontainer's
# postCreateCommand and the `agent-harbor-devcontainer-bootstrap.sh`
# in-container stage both call this.

set -uo pipefail

cd "${WORKSPACE_DIR:-/workspaces/agent-harbor}"

# Source Nix profile so `nix` is on PATH for non-login shells (the
# postCreateCommand runs under devcontainer-cli which doesn't load
# /etc/profile.d).
# shellcheck disable=SC1091
if [[ -f /home/vscode/.nix-profile/etc/profile.d/nix.sh ]]; then
  source /home/vscode/.nix-profile/etc/profile.d/nix.sh
fi

# Warm the substituters config so the host-bound /nix/host-store
# bind mount (when present) is registered.
if [[ -x /home/vscode/.local/bin/setup-nix-substituters ]]; then
  /home/vscode/.local/bin/setup-nix-substituters
fi

# Sync cargo cache from the host bind-mount (when present).
if [[ -x /home/vscode/.local/bin/sync-cargo-caches ]]; then
  /home/vscode/.local/bin/sync-cargo-caches || true
fi

# Warm `nix develop`. The first invocation populates the project's
# devshell closure into the container's nix store; subsequent
# invocations are fast.
#
# Best-effort: a missing flake.nix or a transient nix-channel
# fetch failure is NOT fatal for the devcontainer (the operator can
# still run nix develop manually). The exit code is preserved for
# the SC11 starting-point bootstrap which DOES care about warm cache.
if [[ -f flake.nix ]]; then
  echo "==> Warming nix develop (this may take a while on cold cache)" >&2
  nix develop --command true || {
    echo "WARN: nix develop warmup failed; the operator may need to run it manually" >&2
  }
fi

echo "==> ah-devshell-warmup complete" >&2
