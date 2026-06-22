#!/usr/bin/env bash
# Copyright 2025 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

set -euo pipefail

# Make every recipe (and the scripts it invokes) point the `platform` flake
# input at the on-disk checked-out submodule for nix build/bundle. M0d's
# ah-rest-server -> ah-platform-api path dep lives in the platform submodule,
# which the flake source excludes; see scripts/nix-override-shim.sh. BASH_ENV is
# sourced by every non-interactive bash, so the `nix` wrapper applies to recipes
# and the scripts they call without per-site edits.
_nix_env_script_dir="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
_nix_env_repo_root="$(cd "${_nix_env_script_dir}/.." && pwd)"
if [ -d "${_nix_env_repo_root}/platform/crates" ]; then
  export AH_PLATFORM_DIR="${_nix_env_repo_root}/platform"
  export BASH_ENV="${_nix_env_script_dir}/nix-override-shim.sh"
fi

# If direnv or an existing dev-shell already exported the marker, skip re-entering.
# Ensure AH_DEV_MODE is set for worktree-isolated daemon paths (may not be set if
# the direnv cache predates the shellHook that exports it).
# Flags you want to keep in one place
flags=(
  --accept-flake-config
)

[[ "${NIX_IMPURE:-}" == 1 ]] && flags+=(--impure)

if [[ -n "${IN_NIX_SHELL:-}" ]]; then
  export AH_DEV_MODE=1
  if [[ "${AH_NIX_ENV_REENTERED:-}" != 1 ]] &&
    [[ "$(uname -s)" == "Linux" ]] &&
    ! pkg-config --exists fontconfig freetype2 2>/dev/null; then
    exec env AH_NIX_ENV_REENTERED=1 IN_NIX_SHELL= \
      nix --extra-experimental-features 'nix-command flakes' develop . "${flags[@]}" \
      --command bash -euo pipefail "$@"
  fi
  exec bash -euo pipefail "$@"
fi

# Jump into the flake’s dev-shell, then run the script handed over by `just`
exec nix --extra-experimental-features 'nix-command flakes' develop . "${flags[@]}" --command bash -euo pipefail "$@"
