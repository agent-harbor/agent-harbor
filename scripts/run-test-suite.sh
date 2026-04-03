#!/usr/bin/env bash
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

# run-test-suite.sh - Shared test-suite wrapper for resource isolation
#
# Sets up concerns common to ALL test modes (Xvfb, Wayland, direct) before
# delegating to the actual command.  Keeps display-server scripts focused on
# their own job.
#
# What this script does:
#   1. Derives a worktree-specific TMUX_TEST_SOCKET to prevent cross-fire
#      between parallel test runs in different git worktrees.
#   2. Wraps execution in a systemd cgroup scope (Linux) to cap memory and
#      prevent the test suite from OOM-killing the host.
#
# Usage:
#   ./scripts/run-test-suite.sh <command> [args...]
#   ./scripts/run-test-suite.sh ./scripts/xvfb-run-test.sh cargo nextest run ...
#   ./scripts/run-test-suite.sh ./scripts/wayland-run-test.sh just test-live-all
#
# Environment variables:
#   AH_TEST_MEMORY_LIMIT    Cgroup memory cap (default: 16G, requires systemd)
#   TMUX_TEST_SOCKET        Override worktree-specific tmux test socket name

set -euo pipefail

if [[ $# -eq 0 ]]; then
  echo "Usage: $0 <command> [args...]" >&2
  exit 1
fi

# ── Worktree-specific tmux test socket ────────────────────────────────────
# Derive a unique TMUX_TEST_SOCKET per git worktree to prevent cross-fire
# between parallel test runs.  The Rust code in ah-mux/src/tmux.rs already
# respects TMUX_TEST_SOCKET as highest-priority socket override.
#
# Mirrors the workspace_identifier() pattern from ah-domain-types: {dirname}-{hash}
if [[ -z "${TMUX_TEST_SOCKET:-}" ]]; then
  _wt_root=$(git rev-parse --show-toplevel 2>/dev/null || true)
  if [[ -n "$_wt_root" ]]; then
    _wt_hash=$(printf '%s' "$_wt_root" | md5sum | cut -c1-8)
    _wt_name=$(basename "$_wt_root")
    export TMUX_TEST_SOCKET="ah-test-${_wt_name}-${_wt_hash}"
  else
    export TMUX_TEST_SOCKET="ah-test-guard"
  fi
fi
echo "TMUX_TEST_SOCKET=$TMUX_TEST_SOCKET"

# ── Guard env var ─────────────────────────────────────────────────────────
# Signals to the nextest setup script that resource limits are in place.
# Bare `cargo nextest run` without this wrapper will fail early with a
# helpful error message (see .config/nextest.toml [script.resource-guard]).
export AH_TEST_RESOURCE_GUARD=1

# ── Resource limits via cgroups ───────────────────────────────────────────
# Wrap execution in a systemd transient scope to cap memory.  Gracefully
# falls back to running without limits when systemd-run is not available
# (macOS, containers without systemd, etc.).
if command -v systemd-run &>/dev/null && [[ -d /sys/fs/cgroup/user.slice ]]; then
  mem_limit="${AH_TEST_MEMORY_LIMIT:-16G}"
  mem_limit_num="${mem_limit%[gGmM]}"
  mem_limit_unit="${mem_limit##*[0-9]}"
  mem_high=$(( mem_limit_num * 3 / 4 ))${mem_limit_unit}
  echo "Applying cgroup memory limits: MemoryHigh=$mem_high, MemoryMax=$mem_limit"
  exec systemd-run --user --scope \
    -p MemoryMax="$mem_limit" \
    -p MemoryHigh="$mem_high" \
    -- "$@"
else
  exec "$@"
fi
