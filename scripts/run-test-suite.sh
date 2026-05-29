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
#   2. Optionally wraps execution in a systemd cgroup scope (Linux) to cap
#      memory and prevent the test suite from OOM-killing the host.
#      When enabled, compilation runs outside the cgroup to avoid throttling.
#
# Usage:
#   ./scripts/run-test-suite.sh <command> [args...]
#   ./scripts/run-test-suite.sh ./scripts/xvfb-run-test.sh cargo nextest run ...
#   ./scripts/run-test-suite.sh ./scripts/wayland-run-test.sh just test-live-all
#
# Environment variables:
#   AH_TEST_MEMORY_LIMIT    Cgroup memory cap (default: none).
#                           Set to a value like "16G" to enable cgroup limits.
#                           Set to "none" (or leave unset) to disable cgroup limits.
#   TMUX_TEST_SOCKET        Override worktree-specific tmux test socket name
#   AGENTFS_BUMP_BACKING_DIR
#                           Set by this wrapper to a worktree-local scratch
#                           directory for FSKit capacity-mode BumpAllocator
#                           sparse files.
#   AH_TEST_TEMP_CLEANUP_MINUTES
#                           Minimum age, in minutes, for Agent Harbor-owned
#                           stale temp directories removed during startup
#                           cleanup (default: 120).

set -euo pipefail

if [[ $# -eq 0 ]]; then
  echo "Usage: $0 <command> [args...]" >&2
  exit 1
fi

_wt_root=$(git rev-parse --show-toplevel 2>/dev/null || true)
if [[ -n "$_wt_root" ]]; then
  _wt_hash=$(printf '%s' "$_wt_root" | md5sum | cut -c1-8)
  _wt_name=$(basename "$_wt_root")
fi

# ── Worktree-specific tmux test socket ────────────────────────────────────
# Derive a unique TMUX_TEST_SOCKET per git worktree to prevent cross-fire
# between parallel test runs.  The Rust code in ah-mux/src/tmux.rs already
# respects TMUX_TEST_SOCKET as highest-priority socket override.
#
# Mirrors the workspace_identifier() pattern from ah-domain-types: {dirname}-{hash}
if [[ -z "${TMUX_TEST_SOCKET:-}" ]]; then
  if [[ -n "$_wt_root" ]]; then
    export TMUX_TEST_SOCKET="ah-test-${_wt_name}-${_wt_hash}"
  else
    export TMUX_TEST_SOCKET="ah-test-guard"
  fi
fi
echo "TMUX_TEST_SOCKET=$TMUX_TEST_SOCKET"

if [[ -n "${_wt_root:-}" ]]; then
  export AH_TEST_WORKTREE_ROOT="$_wt_root"
fi

cleanup_test_processes() {
  local phase="${1:-cleanup}"
  if [[ -n "${_wt_root:-}" ]]; then
    AH_TEST_WORKTREE_ROOT="$_wt_root" bash "$(dirname "$0")/cleanup-test-processes.sh" "$phase" || true
  fi
}

cleanup_test_processes startup
"$(dirname "$0")/cleanup-agent-harbor-test-tempdirs.sh" || true
trap 'status=$?; cleanup_test_processes exit; exit "$status"' EXIT

# ── Worktree-local AgentFS scratch files ──────────────────────────────────
# Capacity-mode FSKit BumpAllocator mounts create sparse `.raw` files via
# agentfs-core. When the FSKit extension creates them with the platform temp
# default, macOS places them under the app-extension container's Data/tmp.
# Crashed or interrupted test runs can leave many large files there, eventually
# exhausting the host filesystem. Keep new files under the current worktree and
# delete stale worktree-local plus legacy container files at the start of each
# test run. Startup cleanup is intentional: it also handles SIGKILL/crash cases
# where exit traps cannot run.
cleanup_agentfs_bump_backing_files() {
  if [[ -n "${AGENTFS_BUMP_BACKING_DIR:-}" ]]; then
    case "$AGENTFS_BUMP_BACKING_DIR" in
    "$_wt_root"/target/*)
      rm -rf "$AGENTFS_BUMP_BACKING_DIR"
      mkdir -p "$AGENTFS_BUMP_BACKING_DIR"
      ;;
    *)
      echo "WARNING: refusing to clean non-worktree AGENTFS_BUMP_BACKING_DIR=$AGENTFS_BUMP_BACKING_DIR" >&2
      ;;
    esac
  fi

  if [[ "$(uname -s)" == "Darwin" ]]; then
    local legacy_tmp="$HOME/Library/Containers/com.agentharbor.AgentHarbor.AgentHarborFS/Data/tmp"
    if [[ -d "$legacy_tmp" ]]; then
      find "$legacy_tmp" -maxdepth 1 -name 'agentfs-bump-*.raw' -type f -delete 2>/dev/null || true
    fi
  fi
}

if [[ -n "${_wt_root:-}" ]]; then
  export AGENTFS_BUMP_BACKING_DIR="$_wt_root/target/agentfs-bump-backstores"
  cleanup_agentfs_bump_backing_files
  echo "AGENTFS_BUMP_BACKING_DIR=$AGENTFS_BUMP_BACKING_DIR"
fi

# ── Worktree-local test temp files ────────────────────────────────────────
# Several e2e suites create large recordings, imported snapshots, databases,
# and dev-server state through tempfile APIs. On Linux, the default /tmp is
# often rootfs-sized and can fill during a full nextest run even when the
# worktree filesystem has ample space. Keep test temp files outside the
# repository and short enough for Unix-domain socket tests by default;
# repository discovery tests intentionally assert that temp dirs are not inside
# the current repo.
if [[ -n "${_wt_root:-}" ]]; then
  _default_test_tmpdir=""
  if [[ -z "${AH_TEST_TMPDIR:-}" ]]; then
    _test_tmp_base="${AH_TEST_TMPDIR_BASE:-${HOME:-$(dirname "$_wt_root")}}"
    _test_tmp_base="${_test_tmp_base%/}"
    _test_tmp_root="$_test_tmp_base/.aht-${_wt_hash}"
    mkdir -p "$_test_tmp_root"
    find "$_test_tmp_root" -mindepth 1 -maxdepth 1 -type d -mmin +240 -exec rm -rf {} + \
      2>/dev/null || true
    _default_test_tmpdir="$_test_tmp_root/run-$$"
    export AH_TEST_TMPDIR="$_default_test_tmpdir"
  fi

  if [[ -n "$_default_test_tmpdir" ]]; then
    rm -rf "$AH_TEST_TMPDIR" 2>/dev/null || true
  fi
  mkdir -p "$AH_TEST_TMPDIR"

  export TMPDIR="$AH_TEST_TMPDIR"
  echo "TMPDIR=$TMPDIR"
fi

# ── Guard env var ─────────────────────────────────────────────────────────
# Signals to the nextest setup script that resource limits are in place.
# Bare `cargo nextest run` without this wrapper will fail early with a
# helpful error message (see .config/nextest.toml [script.resource-guard]).
export AH_TEST_RESOURCE_GUARD=1

# Enable verbose logging in interpose shims so test failures capture full
# traces. These are only read at runtime by loaded shims — inert otherwise.
export AGENTFS_INTERPOSE_LOG=1
export STACKABLE_HOOKS_LOG=1

# ── Resource limits via cgroups ───────────────────────────────────────────
# Wrap execution in a systemd transient scope to cap memory.  Gracefully
# falls back to running without limits when systemd-run is not available
# (macOS, containers without systemd, etc.).
#
# To avoid throttling cargo compilation, we first run a build-only step
# *outside* the cgroup, then run the actual test command inside the cgroup
# where binaries are already cached.
mem_limit="${AH_TEST_MEMORY_LIMIT:-none}"

if [[ "$mem_limit" != "none" ]] &&
  command -v systemd-run &>/dev/null &&
  [[ -d /sys/fs/cgroup/user.slice ]]; then

  # ── Pre-build outside the cgroup ──────────────────────────────────
  # Build all test binaries so the cgroup-wrapped run only executes tests.
  # We look through the arguments for `cargo nextest run` (possibly inside
  # a `bash -c '...'` wrapper) and run the same command with --no-run.
  _prebuild_cmd=""
  _prev_arg=""
  _in_bash_c=false
  for _arg in "$@"; do
    if [[ "$_in_bash_c" == true ]]; then
      # Inside bash -c '...': extract the cargo nextest portion
      # Strip trailing commands after the semicolon (status collection, etc.)
      _cargo_cmd="${_arg%%;*}"
      _prebuild_cmd="$_cargo_cmd --no-run"
      break
    elif [[ "$_arg" == "-c" && "$_prev_arg" == "bash" ]]; then
      _in_bash_c=true
    fi
    _prev_arg="$_arg"
  done

  if [[ -n "$_prebuild_cmd" ]]; then
    echo "Pre-building test binaries outside cgroup..."
    eval "$_prebuild_cmd" || true
  fi

  mem_limit_num="${mem_limit%[gGmM]}"
  mem_limit_unit="${mem_limit##*[0-9]}"
  mem_high=$((mem_limit_num * 3 / 4))${mem_limit_unit}
  echo "Applying cgroup memory limits: MemoryHigh=$mem_high, MemoryMax=$mem_limit"
  systemd-run --user --scope \
    -p MemoryMax="$mem_limit" \
    -p MemoryHigh="$mem_high" \
    -- "$@"
else
  if [[ "$mem_limit" == "none" ]]; then
    echo "Cgroup memory limits disabled (AH_TEST_MEMORY_LIMIT=none)"
  fi
  "$@"
fi
