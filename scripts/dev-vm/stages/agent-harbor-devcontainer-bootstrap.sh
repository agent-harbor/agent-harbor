#!/usr/bin/env bash
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# SC11/SC28 in-container bootstrap for the Layer-3
# `ah-linux-agent-harbor` (a.k.a. `ah-devcontainer-agent-harbor`)
# image. Runs as the recipe-selected user (`agent` for SC28 Family
# A/B, `vscode` for the legacy hybrid), invoked by the `ah vm build`
# RecipeDriver's Docker dispatch path (see
# `crates/ah-vm-recipe/src/docker.rs`).
#
# Mirrors the substance of `scripts/dev-vm/stage2-project.sh` minus
# the macOS/FSKit-specific bits (codesign, FSKit extension build,
# pluginkit registration) and the `vm_ssh`/`vm_scp` wrappers — this
# script runs INSIDE the container, not against an SSH endpoint.
#
# Scope (intentional, SC11):
#   1. devshell warmup (`nix develop --command true`)
#   2. yarn install (test harnesses need node_modules)
#   3. build helper test binaries (subset of stage2's `just
#      build-rust-test-binaries`; the full cargo build is too heavy
#      for a single layer)
#
# Out of scope for this stage (delegated to Layer-4 starting points,
# Commit 4):
#   * full `cargo build --workspace --tests`
#   * starting-point materialization for a specific commit
#
# Expected env:
#   AH_PROJECT_ROOT — defaults to `/mnt/workspaces`. This is the
#                     read-only project source share supplied by the
#                     recipe driver.
#   AH_PROJECT_BUILD_ROOT — defaults to `/workspaces/agent-harbor`.
#                           The script copies AH_PROJECT_ROOT here
#                           before running Linux build tools, so
#                           host worktrees are never modified by
#                           devcontainer image preparation.
#   AH_SKIP_DEVSHELL_WARMUP — set to "1" to skip the nix-develop
#                             warmup (useful when the operator is
#                             iterating on the bootstrap stage
#                             itself).

set -euo pipefail

USER_NAME="$(id -un)"
USER_HOME="${HOME:-}"
if [[ -z "$USER_HOME" ]]; then
  USER_HOME="$(cd ~ && pwd)"
fi
BASE_FLAVOR="${AH_BASE_FLAVOR:-${AH_FLAVOR:-nixos}}"
NIX_REQUIRED=1
if [[ "$BASE_FLAVOR" == "ubuntu" ]]; then
  NIX_REQUIRED=0
fi

export PATH="$USER_HOME/.nix-profile/bin:$USER_HOME/.local/bin:/nix/var/nix/profiles/default/bin:/run/current-system/sw/bin:/bin:/usr/bin:/usr/local/bin:$PATH"
export NIX_CONFIG="${NIX_CONFIG:-experimental-features = nix-command flakes}"
SOURCE_ROOT="${AH_PROJECT_ROOT:-/mnt/workspaces}"
PROJECT_ROOT="${AH_PROJECT_BUILD_ROOT:-/workspaces/agent-harbor}"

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

chown_if_needed() {
  if [[ "$(id -u)" == "0" ]] || ! can_sudo; then
    return
  fi
  for path in "$@"; do
    if [[ -e "$path" ]]; then
      sudo -n chown -R "$(id -u):$(id -g)" "$path"
    fi
  done
}

echo "==> [SC28 bootstrap] starting on $(hostname) as $USER_NAME" >&2
echo "    base flavor:  $BASE_FLAVOR" >&2
echo "    source root:  $SOURCE_ROOT" >&2
echo "    project root: $PROJECT_ROOT" >&2

if [[ ! -d "$SOURCE_ROOT" ]]; then
  echo "FAIL: project source '$SOURCE_ROOT' is missing" >&2
  exit 2
fi

if [[ "$SOURCE_ROOT" != "$PROJECT_ROOT" ]]; then
  echo ">>> copying read-only project source into image-local workspace..." >&2
  mkdir -p "$PROJECT_ROOT"
  find "$PROJECT_ROOT" -mindepth 1 -maxdepth 1 -exec rm -rf -- {} +
  cp -a "$SOURCE_ROOT"/. "$PROJECT_ROOT"/
fi
cd "$PROJECT_ROOT"

# 1. Sanity-check that the agentic toolchain inherited from
# Layer-2.5 is available.
if ! command -v ah >/dev/null 2>&1; then
  echo "FAIL: 'ah' not on PATH; Layer-2.5 must ship it" >&2
  exit 3
fi
echo "    ah:     $(command -v ah || echo '(missing)')" >&2

if [[ "$NIX_REQUIRED" == "1" ]]; then
  if ! command -v nix >/dev/null 2>&1; then
    echo "FAIL: '$BASE_FLAVOR' flavor requires nix on PATH" >&2
    exit 4
  fi

  # Source whichever Nix profile exists so subsequent commands see
  # the same PATH and SSL settings as a login shell.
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

  echo "    nix:    $(command -v nix) ($(nix --version 2>&1 | head -1))" >&2
else
  echo "    nix:    intentionally absent for ubuntu flavor" >&2
fi

# 3. Substituter wiring — same as the host-side stage2-project.sh
# step that hooks the host's /nix/store as a read-only substituter.
if [[ -x "$USER_HOME/.local/bin/setup-nix-substituters" ]]; then
  "$USER_HOME/.local/bin/setup-nix-substituters"
fi

# 4. Devshell warmup — primes nix develop's closure into the
# container's nix store. Heaviest step on a cold cache.
if [[ "$NIX_REQUIRED" == "1" && "${AH_SKIP_DEVSHELL_WARMUP:-0}" != "1" ]]; then
  echo ">>> warming nix develop (heavy on cold cache)..." >&2
  if [[ -f flake.nix ]]; then
    run_nix_develop true
  else
    echo "FAIL: no flake.nix at $PROJECT_ROOT" >&2
    exit 5
  fi
fi

# 5. yarn install — same rationale as stage2-project.sh § 2.7:
# without this every ide-e2e-harness::* test fails for "Couldn't
# find the node_modules state file".
if [[ -f package.json && -f yarn.lock ]]; then
  echo ">>> running yarn install..." >&2
  if [[ "$NIX_REQUIRED" == "1" ]]; then
    run_nix_develop yarn install --immutable
  elif command -v yarn >/dev/null 2>&1; then
    yarn install --immutable
  else
    echo "FAIL: package.json/yarn.lock present but yarn is not available" >&2
    exit 6
  fi
  chown_if_needed node_modules .yarn/install-state.gz
fi

# 6. Verification probe.
echo ">>> [SC28 bootstrap] verification" >&2
if [[ "$NIX_REQUIRED" == "1" ]]; then
  # nix-develop must produce a usable bash that can run `true`.
  run_nix_develop true >/dev/null
  echo "    nix develop: usable" >&2
fi
if [[ -f package.json && -f yarn.lock ]]; then
  if [[ ! -f node_modules/.yarn-state.yml ]]; then
    echo "FAIL: node_modules/.yarn-state.yml missing after yarn install" >&2
    exit 7
  fi
  echo "    node_modules: populated" >&2
fi

echo "==> [SC28 bootstrap] done." >&2
