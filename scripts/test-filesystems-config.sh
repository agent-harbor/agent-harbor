#!/usr/bin/env bash
# Copyright 2025 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

# Shared configuration for test filesystem scripts
# This file defines constants used across create-test-filesystems.sh,
# check-test-filesystems.sh, and cleanup-test-filesystems.sh

# Cache directory for test filesystem backing files
CACHE_DIR="$HOME/.cache/agent-harbor"

# Backing file size for test filesystems (default: 8GB).
# Increase if benchmarking large projects (CPython, rustc).
AH_TEST_FS_SIZE="${AH_TEST_FS_SIZE:-8G}"

# ZFS configuration
ZFS_FILE="$CACHE_DIR/zfs_backing.img"
ZFS_POOL="AH_test_zfs"

# Btrfs configuration
BTRFS_FILE="$CACHE_DIR/btrfs_backing.img"
BTRFS_LOOP="/dev/loop99" # Use a high number to avoid conflicts

# APFS configuration (macOS only)
APFS_FILE="$CACHE_DIR/apfs_backing.sparseimage"
APFS_VOLNAME="AH_test_apfs"

# FSKit/AgentFS configuration (macOS only) — InMemory backstore
FSKIT_FILE="$CACHE_DIR/fskit_backing.dmg"
FSKIT_DEVICE_FILE="$CACHE_DIR/fskit_device.txt" # Stores the disk device path
FSKIT_MOUNT_POINT="$CACHE_DIR/fskit_mount"
FSKIT_FS_TYPE="AgentHarborFS" # Must match FSShortName in Info.plist

# FUSE/AgentFS mount (persistent agentfs-fuse-host process)
FUSE_MOUNT_POINT="$CACHE_DIR/fuse_mount"
FUSE_PID_FILE="$CACHE_DIR/fuse_host.pid"
FUSE_CONFIG_FILE="$CACHE_DIR/fuse_config.json"

# FSKit/AgentFS BumpAllocator mount (kernel-assisted I/O)
# Larger backing image since BumpAllocator stores file content on the device.
FSKIT_BUMP_FILE="$CACHE_DIR/fskit_bump_backing.dmg"
FSKIT_BUMP_DEVICE_FILE="$CACHE_DIR/fskit_bump_device.txt"
FSKIT_BUMP_MOUNT_POINT="$CACHE_DIR/fskit_bump_mount"

# WinFsp/AgentFS configuration (Windows only)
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
  socket_base="$runtime_base/agentfsd"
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
  if [ -n "${AGENTFS_FUSE_MOUNT_POINT:-}" ]; then
    echo "$AGENTFS_FUSE_MOUNT_POINT"
    return
  fi

  local os_name runtime_base suffix mount_prefix
  os_name="$(uname -s)"
  suffix="$(ah_get_worktree_suffix)"

  if [ "$os_name" = "Darwin" ]; then
    mount_prefix="/tmp/agentfs-fuse"
  else
    runtime_base="$(ah_get_runtime_base)"
    mount_prefix="$runtime_base/agentfs"
  fi

  if [ -n "$suffix" ]; then
    echo "${mount_prefix}-${suffix}"
  else
    echo "$mount_prefix"
  fi
}
