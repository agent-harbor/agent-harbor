#!/usr/bin/env bash
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# SC11 in-container bootstrap for the Layer-3
# `ah-linux-agent-harbor` (a.k.a. `ah-devcontainer-agent-harbor`)
# image. Runs as the `vscode` user, invoked by the `ah vm build`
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
#   AH_PROJECT_ROOT — defaults to `/workspaces/agent-harbor`. When
#                     the recipe driver mounts the project source
#                     elsewhere, set this to the in-container mount
#                     point.
#   AH_SKIP_DEVSHELL_WARMUP — set to "1" to skip the nix-develop
#                             warmup (useful when the operator is
#                             iterating on the bootstrap stage
#                             itself).

set -euo pipefail

export PATH="/home/vscode/.nix-profile/bin:/home/vscode/.local/bin:$PATH"
PROJECT_ROOT="${AH_PROJECT_ROOT:-/workspaces/agent-harbor}"

echo "==> [SC11 bootstrap] starting on $(hostname) as $(id -un)" >&2
echo "    project root: $PROJECT_ROOT" >&2

if [[ ! -d "$PROJECT_ROOT" ]]; then
  echo "FAIL: project root '$PROJECT_ROOT' is missing" >&2
  exit 2
fi
cd "$PROJECT_ROOT"

# 1. Sanity-check that the agentic toolchain inherited from
# Layer-2.5 is available.
if ! command -v ah >/dev/null 2>&1; then
  echo "WARN: 'ah' not on PATH; Layer-2 should ship it" >&2
fi
if ! command -v nix >/dev/null 2>&1; then
  echo "FAIL: 'nix' not on PATH; Layer-2 must have installed it" >&2
  exit 3
fi
echo "    nix:    $(command -v nix) ($(nix --version 2>&1 | head -1))" >&2
echo "    ah:     $(command -v ah || echo '(missing)')" >&2

# 2. Source the Nix profile so subsequent commands see the same env
# as a login shell.
# shellcheck disable=SC1091
source /home/vscode/.nix-profile/etc/profile.d/nix.sh

# 3. Substituter wiring — same as the host-side stage2-project.sh
# step that hooks the host's /nix/store as a read-only substituter.
if [[ -x /home/vscode/.local/bin/setup-nix-substituters ]]; then
  /home/vscode/.local/bin/setup-nix-substituters || true
fi

# 4. Devshell warmup — primes nix develop's closure into the
# container's nix store. Heaviest step on a cold cache.
if [[ "${AH_SKIP_DEVSHELL_WARMUP:-0}" != "1" ]]; then
  echo ">>> warming nix develop (heavy on cold cache)..." >&2
  if [[ -f flake.nix ]]; then
    nix develop --command true || {
      echo "WARN: nix develop warmup failed; continuing anyway" >&2
    }
  else
    echo "    no flake.nix at $PROJECT_ROOT; skipping warmup" >&2
  fi
fi

# 5. yarn install — same rationale as stage2-project.sh § 2.7:
# without this every ide-e2e-harness::* test fails for "Couldn't
# find the node_modules state file". Best-effort because not every
# project has a yarn workspace.
if [[ -f package.json && -f yarn.lock ]]; then
  echo ">>> running yarn install..." >&2
  nix develop --command yarn install --immutable 2>&1 | tail -5 || {
    echo "WARN: yarn install failed; continuing anyway" >&2
  }
fi

# 6. Verification probe.
echo ">>> [SC11 bootstrap] verification" >&2
if [[ -f flake.nix ]]; then
  # nix-develop must produce a usable bash that can run `true`.
  if ! nix develop --command true >/dev/null 2>&1; then
    echo "FAIL: nix develop is not usable after bootstrap" >&2
    exit 4
  fi
  echo "    nix develop: usable" >&2
fi
if [[ -f package.json && -f yarn.lock && -f node_modules/.yarn-state.yml ]]; then
  echo "    node_modules: populated" >&2
fi

echo "==> [SC11 bootstrap] done." >&2
