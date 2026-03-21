#!/usr/bin/env bash
# Copyright 2025 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

set -euo pipefail

# If direnv or an existing dev-shell already exported the marker, skip re-entering.
# Ensure AH_DEV_MODE is set for worktree-isolated daemon paths (may not be set if
# the direnv cache predates the shellHook that exports it).
if [[ -n "${IN_NIX_SHELL:-}" ]]; then
  export AH_DEV_MODE=1
  exec bash -euo pipefail "$@"
fi

# Flags you want to keep in one place
flags=(
  --accept-flake-config
)

[[ "${NIX_IMPURE:-}" == 1 ]] && flags+=(--impure)

# Jump into the flake’s dev-shell, then run the script handed over by `just`
exec nix --extra-experimental-features 'nix-command flakes' develop . "${flags[@]}" --command bash -euo pipefail "$@"
