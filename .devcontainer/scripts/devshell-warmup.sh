#!/usr/bin/env bash
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# SC11/SC28 — Layer-3 devshell warmup. Runs in-container as the
# recipe-selected remote user (`agent` for SC28 Family A/B, `vscode`
# for the legacy hybrid) from the project's bind-mounted source root.
#
# Mirrors the substance (minus the `vm_ssh` wrappers + the macOS
# FSKit codesign step + the cargo build steps which are too large
# for first-boot in a devcontainer) of
# `scripts/dev-vm/stage2-project.sh`. The devcontainer's
# postCreateCommand and the `agent-harbor-devcontainer-bootstrap.sh`
# in-container stage both call this.

set -euo pipefail

if [[ -n "${WORKSPACE_DIR:-}" ]]; then
  cd "$WORKSPACE_DIR"
elif [[ -f flake.nix ]]; then
  :
else
  cd /workspaces/agent-harbor
fi

USER_HOME="${HOME:-}"
if [[ -z "$USER_HOME" ]]; then
  USER_HOME="$(cd ~ && pwd)"
fi
export PATH="$USER_HOME/.nix-profile/bin:$USER_HOME/.local/bin:/nix/var/nix/profiles/default/bin:/run/current-system/sw/bin:/bin:/usr/bin:/usr/local/bin:$PATH"
export NIX_CONFIG="${NIX_CONFIG:-experimental-features = nix-command flakes}"

can_sudo() {
  command -v sudo >/dev/null 2>&1 && sudo -n true >/dev/null 2>&1
}

run_nix() {
  if [[ "$(id -u)" == "0" ]]; then
    env "NIX_CONFIG=$NIX_CONFIG" nix "$@"
  elif can_sudo; then
    sudo -n env "PATH=$PATH" "HOME=/root" "NIX_CONFIG=$NIX_CONFIG" nix "$@"
  else
    env "NIX_CONFIG=$NIX_CONFIG" nix "$@"
  fi
}

run_nix_develop() {
  run_nix develop . --accept-flake-config --command "$@" ||
    run_nix develop path:. --accept-flake-config --command "$@"
}

for nix_profile in \
  "$USER_HOME/.nix-profile/etc/profile.d/nix.sh" \
  /nix/var/nix/profiles/default/etc/profile.d/nix-daemon.sh \
  /etc/profile.d/nix.sh; do
  if [[ -r "$nix_profile" ]]; then
    # shellcheck disable=SC1090
    source "$nix_profile"
    break
  fi
done

# Warm the substituters config so the host-bound /nix/host-store
# bind mount (when present) is registered.
if [[ -x "$USER_HOME/.local/bin/setup-nix-substituters" ]]; then
  "$USER_HOME/.local/bin/setup-nix-substituters"
fi

# Sync cargo cache from the host bind-mount (when present).
if [[ -x "$USER_HOME/.local/bin/sync-cargo-caches" ]]; then
  "$USER_HOME/.local/bin/sync-cargo-caches"
fi

# Warm `nix develop`. The first invocation populates the project's
# devshell closure into the container's nix store; subsequent
# invocations are fast.
if [[ ! -f flake.nix ]]; then
  echo "FAIL: no flake.nix in $(pwd)" >&2
  exit 2
fi
if ! command -v nix >/dev/null 2>&1; then
  echo "FAIL: nix is not available in this devcontainer" >&2
  exit 3
fi

echo "==> Warming nix develop (this may take a while on cold cache)" >&2
run_nix_develop true

echo "==> ah-devshell-warmup complete" >&2
