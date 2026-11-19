#!/usr/bin/env bash
# Copyright 2025 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

# Shared configuration for test filesystem scripts
# This file defines constants used across create-test-filesystems.sh,
# check-test-filesystems.sh, and cleanup-test-filesystems.sh

if [ -z "${REPO_ROOT:-}" ]; then
  SCRIPT_DIR_FOR_CONFIG="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
  REPO_ROOT="$(cd "$SCRIPT_DIR_FOR_CONFIG/.." && pwd)"
  unset SCRIPT_DIR_FOR_CONFIG
fi

# Every script that sources this file works on the test filesystems and the
# test snapshots daemon, so it selects this checkout's per-worktree daemon
# paths below: a test selects the test daemon itself, the dev shell does not
# (specs/FS-Snapshots/FS-Snapshots-Overview.md § "Development Mode").
export AH_DEV_MODE=1

# Cache directory for test filesystem backing files
CACHE_DIR="$HOME/.cache/agent-harbor"

# --- Shared-cache ownership -------------------------------------------------
#
# $CACHE_DIR is shared by every git worktree on the host, so a directory one
# worktree creates is a directory the NEXT worktree's cleanup has to be able to
# remove. Unlinking an entry needs write permission on its PARENT, so a single
# root-owned $CACHE_DIR makes a plain `rm -rf "$CACHE_DIR"` fail for the
# invoking user even when everything inside it is empty:
#
#   rm: cannot remove '~/.cache/agent-harbor/btrfs_mount': Permission denied
#
# That is how `just clean-restart-ah-fs-snapshots-daemon` came to succeed only
# in the FIRST worktree on a host: the Btrfs mountpoint was created with
# `sudo mkdir -p`, which also creates a missing $CACHE_DIR as root, and every
# later worktree's cleanup then dead-ended on it. Create these directories as
# the invoking user instead, and repair a root-owned leftover in passing.

# The uid/gid that should own the shared cache: the real user, even when these
# scripts are themselves invoked through sudo by an automation wrapper. This is
# the same identity normalization start-ah-fs-snapshots-daemon.sh applies to
# the runtime directory, and it matters here for the same reason -- under sudo,
# `id -u` is 0 and every directory we create would be root's.
ah_invoking_uid() {
  if [ "$(id -u)" = "0" ] && [ -n "${SUDO_UID:-}" ]; then
    printf '%s' "$SUDO_UID"
  else
    id -u
  fi
}

ah_invoking_gid() {
  if [ "$(id -u)" = "0" ] && [ -n "${SUDO_GID:-}" ]; then
    printf '%s' "$SUDO_GID"
  else
    id -g
  fi
}

# Owner uid of a path. GNU stat spelling first, BSD/macOS second; empty when
# the path cannot be stat'ed.
ah_path_owner_uid() {
  stat -c '%u' "$1" 2>/dev/null || stat -f '%u' "$1" 2>/dev/null || true
}

# `mkdir -p` a directory that has to stay removable by the invoking user.
# Escalates only when the parent is not writable by us, and hands ownership
# back afterwards. A live mountpoint is left untouched: stat there reports the
# mounted filesystem's root, not the directory underneath it, and chowning a
# mounted test filesystem's root is not what any caller means. Mounting over a
# user-owned mountpoint is fine -- the mount hides the directory's ownership
# while it lasts and restores it on unmount.
ah_mkdir_user_owned() {
  local dir="$1" uid gid owner
  uid="$(ah_invoking_uid)"
  gid="$(ah_invoking_gid)"

  if [ ! -d "$dir" ]; then
    mkdir -p "$dir" 2>/dev/null || sudo mkdir -p "$dir"
  fi

  if mountpoint -q "$dir" 2>/dev/null; then
    return 0
  fi

  owner="$(ah_path_owner_uid "$dir")"
  if [ -n "$owner" ] && [ "$owner" != "$uid" ]; then
    sudo chown "$uid:$gid" "$dir"
  fi
}

# Worktree-local scratch directory for capacity-mode FSKit BumpAllocator
# backing files. The FSKit extension may create these through the Rust core
# without an explicit device path; keeping them under target/ makes crashed
# test runs cheap to clean and isolates parallel worktrees.
AGENTHARBORFS_BUMP_BACKING_DIR="${AGENTHARBORFS_BUMP_BACKING_DIR:-$REPO_ROOT/target/agentharborfs-bump-backstores}"
export AGENTHARBORFS_BUMP_BACKING_DIR

# Backing file size for test filesystems (default: 8GB).
# Increase if benchmarking large projects (CPython, rustc).
AH_TEST_FS_SIZE="${AH_TEST_FS_SIZE:-8G}"

# ZFS configuration
#
# Two modes:
#   1. Native dataset: When the host filesystem is ZFS, create a child dataset
#      under the host pool (fast, real disk performance, no file backing).
#      Set AH_ZFS_NATIVE_PARENT to the parent dataset (e.g., "rpool").
#
#   2. File-backed pool: Create a separate ZFS pool backed by an image file
#      (works on any filesystem, but slower due to file-backed I/O).
#
# The native mode is preferred and auto-detected when /home is on ZFS.
ZFS_FILE="$CACHE_DIR/zfs_backing.img"
ZFS_POOL="AH_test_zfs"
# Auto-detect native ZFS: check if /home is on a ZFS pool.
if [ -z "${AH_ZFS_NATIVE_PARENT:-}" ]; then
  # `|| true`: this file is sourced by `set -euo pipefail` scripts, so a df
  # failure (no /home, or a BSD df without --output) would otherwise abort the
  # caller instead of falling through to the file-backed pool.
  _host_zfs_dataset=$(df --output=source /home 2>/dev/null | tail -1) || true
  if command -v zfs >/dev/null 2>&1 && zfs list "$_host_zfs_dataset" >/dev/null 2>&1; then
    # Extract the pool name (first path component of the dataset).
    AH_ZFS_NATIVE_PARENT="${_host_zfs_dataset%%/*}"
  fi
  unset _host_zfs_dataset
fi

# Btrfs configuration
BTRFS_FILE="$CACHE_DIR/btrfs_backing.img"
BTRFS_LOOP="/dev/loop99" # Use a high number to avoid conflicts

# APFS configuration (macOS only)
APFS_FILE="$CACHE_DIR/apfs_backing.sparseimage"
APFS_VOLNAME="AH_test_apfs"

# FSKit/AgentHarborFS configuration (macOS only) — InMemory backstore
FSKIT_FILE="$CACHE_DIR/fskit_backing.dmg"
FSKIT_DEVICE_FILE="$CACHE_DIR/fskit_device.txt" # Stores the disk device path
FSKIT_FS_TYPE="AgentHarborFS"                   # Must match FSShortName in Info.plist

# FUSE/AgentHarborFS mount (persistent agentharborfs-fuse-host process)
FUSE_MOUNT_POINT="$CACHE_DIR/fuse_mount"
FUSE_PID_FILE="$CACHE_DIR/fuse_host.pid"
FUSE_CONFIG_FILE="$CACHE_DIR/fuse_config.json"

# FSKit/AgentHarborFS BumpAllocator mount (kernel-assisted I/O)
# Larger backing image since BumpAllocator stores file content on the device.
FSKIT_BUMP_FILE="$CACHE_DIR/fskit_bump_backing.dmg"
FSKIT_BUMP_DEVICE_FILE="$CACHE_DIR/fskit_bump_device.txt"

# --- FSKit reusable-mount dynamic-path resolution (M6) ----------------------
#
# The `livefsd` registry is keyed by the `mountedOn` PATH, so a phantom
# registration left at a FIXED path blocks any future mount there (LiveFS 516;
# see specs/AgentHarborFS/FsKit-Resource-Management.md §3.2). The reusable
# test/dev mounts historically lived at the fixed `fskit_mount` /
# `fskit_bump_mount` paths and so were the usual victims.
#
# M6 gives each provisioning a UNIQUE per-mount path under a base dir and records
# it in a small "current mount pointer" file. Consumers resolve the CURRENT mount
# through the pointer instead of a hard-coded path; a stale or missing pointer
# falls back to the legacy fixed path, so pre-M6 consumers keep working. This
# mirrors the canonical, unit-tested resolver in
# `crates/ah-fs-snapshots/src/fskit_mount_paths.rs`.
FSKIT_MOUNT_BASE="$CACHE_DIR/fskit_mounts"
FSKIT_BUMP_MOUNT_BASE="$CACHE_DIR/fskit_bump_mounts"
FSKIT_MOUNT_POINTER="$CACHE_DIR/fskit_mount.current"
FSKIT_BUMP_MOUNT_POINTER="$CACHE_DIR/fskit_bump_mount.current"
# Legacy fixed paths: backward-compat fallback and what pre-M6 tooling used.
FSKIT_MOUNT_POINT_LEGACY="$CACHE_DIR/fskit_mount"
FSKIT_BUMP_MOUNT_POINT_LEGACY="$CACHE_DIR/fskit_bump_mount"

# Allocate a fresh, unique per-mount path under a base dir. Prints the path; does
# not create it (the caller mounts onto it, then records it via the pointer).
allocate_fskit_mount_point() {
  local base="$1"
  printf '%s/mount-%s' "$base" "$(date +%s)-$$-${RANDOM}${RANDOM}"
}

# Atomically record the current mount path in a pointer file.
write_fskit_mount_pointer() {
  local pointer="$1" path="$2"
  mkdir -p "$(dirname "$pointer")"
  printf '%s\n' "$path" >"$pointer.tmp"
  mv -f "$pointer.tmp" "$pointer"
}

# Resolve the current mount path: the pointer target if it exists and is a live
# directory, else the legacy fixed path, else empty. Mirrors
# `fskit_mount_paths::resolve_current_mount_point`.
resolve_fskit_mount_point() {
  local pointer="$1" legacy="$2" line
  if [ -f "$pointer" ]; then
    line="$(head -n1 "$pointer" 2>/dev/null || true)"
    if [ -n "$line" ] && [ -d "$line" ]; then
      printf '%s' "$line"
      return 0
    fi
  fi
  printf '%s' "$legacy"
}

# Backward-compatible variables: existing consumers that read FSKIT_MOUNT_POINT /
# FSKIT_BUMP_MOUNT_POINT keep working; they now resolve through the pointer.
FSKIT_MOUNT_POINT="$(resolve_fskit_mount_point "$FSKIT_MOUNT_POINTER" "$FSKIT_MOUNT_POINT_LEGACY")"
FSKIT_BUMP_MOUNT_POINT="$(resolve_fskit_mount_point "$FSKIT_BUMP_MOUNT_POINTER" "$FSKIT_BUMP_MOUNT_POINT_LEGACY")"

# WinFsp/AgentHarborFS configuration (Windows only)
WIN_TEST_DRIVE="${AH_WIN_TEST_DRIVE:-T:}"
WIN_WINFSP_PID_FILE="$CACHE_DIR/winfsp-host.pid"

# =============================================================================
# Daemon Path Configuration
# =============================================================================
# These functions mirror the logic in ah-domain-types::workspace for consistency.
# In production, a single daemon handles all workspaces.
# In dev mode (AH_DEV_MODE=1), paths are isolated per worktree to avoid conflicts
# when different worktrees contain incompatible daemon modifications.

# Detect the current git worktree root
ah_detect_workspace_root() {
  git rev-parse --show-toplevel 2>/dev/null
}

# Generate a short hash from a path (mirrors Rust's path_hash)
ah_path_hash() {
  local path="$1"
  # Use cksum for a simple portable hash, take first 8 hex chars
  printf '%s' "$path" | cksum | awk '{printf "%08x", $1}'
}

# Generate a workspace identifier from a path
# Format: {dirname}-{hash} (e.g., release-management-583df8bb)
ah_workspace_identifier() {
  local path="$1"
  local dirname hash
  dirname="$(basename "$path")"
  hash="$(ah_path_hash "$path")"
  echo "${dirname}-${hash}"
}

# Get the worktree-specific suffix for path isolation (empty in production)
ah_get_worktree_suffix() {
  if [ "${AH_DEV_MODE:-}" != "1" ] && [ "${AH_DEV_MODE:-}" != "true" ]; then
    return
  fi
  local root
  root="$(ah_detect_workspace_root)"
  if [ -n "$root" ]; then
    ah_workspace_identifier "$root"
  fi
}

# Get the runtime base directory for the current platform
ah_get_runtime_base() {
  local os_name
  os_name="$(uname -s)"
  if [ "$os_name" = "Darwin" ]; then
    echo "${XDG_RUNTIME_DIR:-$HOME/Library/Caches/agent-harbor/run}"
  else
    echo "${XDG_RUNTIME_DIR:-/run/user/$(id -u)}"
  fi
}

# Get the daemon socket path (respects AH_DEV_MODE and env overrides)
ah_get_daemon_socket_path() {
  # Check for explicit override first
  if [ -n "${AH_FS_SNAPSHOTS_DAEMON_SOCKET:-}" ]; then
    echo "$AH_FS_SNAPSHOTS_DAEMON_SOCKET"
    return
  fi

  local runtime_base suffix socket_base
  runtime_base="$(ah_get_runtime_base)"
  socket_base="$runtime_base/agentharborfsd"
  suffix="$(ah_get_worktree_suffix)"

  if [ -n "$suffix" ]; then
    echo "$socket_base/$suffix/ah-fs-snapshots-daemon"
  else
    echo "$socket_base/ah-fs-snapshots-daemon"
  fi
}

# Get the FUSE mount point (respects AH_DEV_MODE and env overrides)
ah_get_fuse_mount_point() {
  # Check for explicit override first
  if [ -n "${AGENTHARBORFS_FUSE_MOUNT_POINT:-}" ]; then
    echo "$AGENTHARBORFS_FUSE_MOUNT_POINT"
    return
  fi

  local os_name runtime_base suffix mount_prefix
  os_name="$(uname -s)"
  suffix="$(ah_get_worktree_suffix)"

  if [ "$os_name" = "Darwin" ]; then
    mount_prefix="/tmp/agentharborfs-fuse"
  else
    runtime_base="$(ah_get_runtime_base)"
    mount_prefix="$runtime_base/agentharborfs"
  fi

  if [ -n "$suffix" ]; then
    echo "${mount_prefix}-${suffix}"
  else
    echo "$mount_prefix"
  fi
}
