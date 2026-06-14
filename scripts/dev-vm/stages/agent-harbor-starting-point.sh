#!/usr/bin/env bash
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# SC11 Layer-4 starting-point materialization stage. Runs INSIDE a
# devcontainer (or VM) that was already built from the Layer-3
# project image and produces a per-commit / per-dirty-state image
# snapshot.
#
# Mirrors the substance of `scripts/dev-vm/stage3-starting-point.sh`
# minus the `vm_ssh`/`vm_scp` wrappers and the macOS-specific
# `nixpkgs#macfuse-stubs` build (FSKit is macOS-only).
#
# Modes (driven by AH_STARTING_POINT_MODE):
#   clean (default) — check out HEAD, drop uncommitted changes
#   dirty           — rsync the host's uncommitted changes from the
#                     mount point and skip the checkout
#
# Expected env:
#   AH_PROJECT_ROOT       — defaults to `/workspaces/agent-harbor`.
#   AH_HOST_SHARE_ROOT    — defaults to `/workspaces`. The bind-mount
#                            root where the host's worktree surfaces.
#   AH_STARTING_POINT_MODE — `clean` (default) or `dirty`.
#   AH_STARTING_POINT_REF  — the commit ref to materialise in clean
#                            mode. Defaults to `HEAD`.

set -euo pipefail

export PATH="/home/vscode/.nix-profile/bin:/home/vscode/.local/bin:$PATH"
PROJECT_ROOT="${AH_PROJECT_ROOT:-/workspaces/agent-harbor}"
SHARE_ROOT="${AH_HOST_SHARE_ROOT:-/workspaces}"
MODE="${AH_STARTING_POINT_MODE:-clean}"
TARGET_REF="${AH_STARTING_POINT_REF:-HEAD}"

echo "==> [SC11 starting-point] mode=$MODE ref=$TARGET_REF" >&2
echo "    project root: $PROJECT_ROOT" >&2
echo "    share root:   $SHARE_ROOT" >&2

if [[ ! -d "$PROJECT_ROOT" ]]; then
  echo "FAIL: project root '$PROJECT_ROOT' missing" >&2
  exit 2
fi
cd "$PROJECT_ROOT"

# 1. Update the in-container worktree per the mode.
case "$MODE" in
clean)
  if [[ -d .git ]]; then
    echo ">>> clean mode: checking out $TARGET_REF" >&2
    git fetch --all 2>&1 | tail -3 || true
    git reset --hard "$TARGET_REF" 2>&1 | tail -3
    git clean -fdx -e target/ -e node_modules/ -e .direnv/ 2>&1 | tail -3 || true
  else
    echo "WARN: no .git at $PROJECT_ROOT; clean mode is a no-op" >&2
  fi
  ;;
dirty)
  echo ">>> dirty mode: rsyncing host worktree" >&2
  if [[ -d "$SHARE_ROOT" ]]; then
    rsync -a --delete \
      --exclude '/target/' \
      --exclude '/.git/' \
      --exclude '/node_modules/' \
      --exclude '/.direnv/' \
      --exclude '/result' \
      --exclude '/result-*' \
      "${SHARE_ROOT}/" "${PROJECT_ROOT}/" 2>&1 | tail -3
  else
    echo "WARN: $SHARE_ROOT not mounted; dirty rsync skipped" >&2
  fi
  ;;
*)
  echo "FAIL: unknown mode '$MODE' (expected: clean|dirty)" >&2
  exit 3
  ;;
esac

# 2. Source the Nix profile.
# shellcheck disable=SC1091
source /home/vscode/.nix-profile/etc/profile.d/nix.sh

# 3. Build workspace. Cheap thanks to the warm Layer-3 cargo cache.
echo ">>> building workspace (cargo build --workspace --tests)" >&2
if [[ -f flake.nix ]]; then
  nix develop --command bash -c \
    'export CARGO_INCREMENTAL=0; cargo build --workspace --tests --jobs 4' \
    2>&1 | tail -10 || {
    echo "WARN: cargo build failed; the starting point will still be tagged" >&2
  }
else
  echo "    no flake.nix at $PROJECT_ROOT; skipping cargo build" >&2
fi

# 4. Verification.
echo ">>> [SC11 starting-point] verification" >&2
if [[ -f flake.nix ]]; then
  nix develop --command cargo check --workspace --quiet >/dev/null 2>&1 &&
    echo "    cargo check: PASS" ||
    echo "    cargo check: FAIL (proceeding with snapshot anyway)"
fi

CURRENT_SHA="$(git -C "$PROJECT_ROOT" rev-parse --short HEAD 2>/dev/null || echo unknown)"
echo "==> [SC11 starting-point] ready at $CURRENT_SHA (mode=$MODE)" >&2
