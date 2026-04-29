#!/usr/bin/env bash
# Copyright 2025 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

set -euo pipefail

# Source shared configuration
SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
source "$SCRIPT_DIR/test-filesystems-config.sh"

echo "Cleaning up test filesystems..."

# Clean up ZFS — handle both native and file-backed modes.
if command -v zfs >/dev/null 2>&1; then
  # Clean up native dataset if it exists.
  if [ -n "${AH_ZFS_NATIVE_PARENT:-}" ]; then
    NATIVE_DATASET="$AH_ZFS_NATIVE_PARENT/$ZFS_POOL"
    if zfs list "$NATIVE_DATASET" >/dev/null 2>&1; then
      echo "Destroying native ZFS dataset $NATIVE_DATASET..."
      sudo zfs destroy -r "$NATIVE_DATASET" 2>/dev/null || true
    fi
  fi

  # Also clean up file-backed pool if it exists (leftover from old setup).
  if zpool list "$ZFS_POOL" >/dev/null 2>&1; then
    echo "Destroying file-backed ZFS pool $ZFS_POOL..."
    sudo zfs destroy -r "$ZFS_POOL" 2>/dev/null || true
    sudo zpool destroy "$ZFS_POOL" 2>/dev/null || true
  fi

  # Remove backing file if present.
  if [ -f "$ZFS_FILE" ]; then
    echo "Removing ZFS backing file..."
    rm -f "$ZFS_FILE"
  fi
fi

# Clean up Btrfs
if [ -b "$BTRFS_LOOP" ]; then
  echo "Unmounting and cleaning up Btrfs..."
  sudo umount "$CACHE_DIR/btrfs_mount" 2>/dev/null || true
  sudo losetup -d "$BTRFS_LOOP" 2>/dev/null || true
fi

# Clean up FUSE/AgentFS
echo "Cleaning up FUSE/AgentFS test filesystem..."
if [ -f "$FUSE_PID_FILE" ]; then
  FUSE_PID=$(cat "$FUSE_PID_FILE" 2>/dev/null || echo "")
  if [ -n "$FUSE_PID" ] && kill -0 "$FUSE_PID" 2>/dev/null; then
    echo "Stopping FUSE host (PID $FUSE_PID)..."
    kill "$FUSE_PID" 2>/dev/null || true
    sleep 1
    # Force kill if still running
    if kill -0 "$FUSE_PID" 2>/dev/null; then
      kill -9 "$FUSE_PID" 2>/dev/null || true
    fi
  fi
  rm -f "$FUSE_PID_FILE"
fi

if mount | grep -q "$FUSE_MOUNT_POINT"; then
  echo "Unmounting FUSE filesystem..."
  fusermount -u "$FUSE_MOUNT_POINT" 2>/dev/null ||
    fusermount3 -u "$FUSE_MOUNT_POINT" 2>/dev/null ||
    umount "$FUSE_MOUNT_POINT" 2>/dev/null ||
    umount -f "$FUSE_MOUNT_POINT" 2>/dev/null ||
    diskutil unmount force "$FUSE_MOUNT_POINT" 2>/dev/null ||
    true
fi

if [ -d "$FUSE_MOUNT_POINT" ]; then
  rmdir "$FUSE_MOUNT_POINT" 2>/dev/null || true
fi
rm -f "$FUSE_CONFIG_FILE"

# Clean up APFS (macOS only)
if [[ "$(uname -s)" == "Darwin" ]]; then
  echo "Cleaning up APFS test filesystem..."
  # Detach the APFS volume if mounted
  hdiutil detach "/Volumes/$APFS_VOLNAME" 2>/dev/null || true
  # Remove the sparse image file
  rm -f "$APFS_FILE"
fi

# Clean up FSKit/AgentFS (macOS only)
if [[ "$(uname -s)" == "Darwin" ]]; then
  echo "Cleaning up FSKit/AgentFS test filesystems..."

  # --- Clean up InMemory mount ---
  if mount | grep -q "$FSKIT_MOUNT_POINT"; then
    echo "Unmounting FSKit InMemory filesystem..."
    if ! umount "$FSKIT_MOUNT_POINT" 2>/dev/null; then
      echo "Normal unmount failed, trying force unmount..."
      if ! umount -f "$FSKIT_MOUNT_POINT" 2>/dev/null; then
        echo "ERROR: Failed to unmount $FSKIT_MOUNT_POINT — skipping directory cleanup" >&2
      fi
    fi
  fi

  if [ -f "$FSKIT_DEVICE_FILE" ]; then
    DISK_DEVICE=$(cat "$FSKIT_DEVICE_FILE" 2>/dev/null || echo "")
    if [ -n "$DISK_DEVICE" ] && diskutil info "$DISK_DEVICE" >/dev/null 2>&1; then
      echo "Detaching InMemory disk device $DISK_DEVICE..."
      hdiutil detach "$DISK_DEVICE" 2>/dev/null || true
    fi
    rm -f "$FSKIT_DEVICE_FILE"
  fi

  if [ -d "$FSKIT_MOUNT_POINT" ]; then
    rmdir "$FSKIT_MOUNT_POINT" 2>/dev/null || true
  fi
  rm -f "$FSKIT_FILE"

  # --- Clean up BumpAllocator mount ---
  if mount | grep -q "$FSKIT_BUMP_MOUNT_POINT"; then
    echo "Unmounting FSKit BumpAllocator filesystem..."
    if ! umount "$FSKIT_BUMP_MOUNT_POINT" 2>/dev/null; then
      echo "Normal unmount failed, trying force unmount..."
      if ! umount -f "$FSKIT_BUMP_MOUNT_POINT" 2>/dev/null; then
        echo "ERROR: Failed to unmount $FSKIT_BUMP_MOUNT_POINT — skipping directory cleanup" >&2
      fi
    fi
  fi

  if [ -f "$FSKIT_BUMP_DEVICE_FILE" ]; then
    BUMP_DEVICE=$(cat "$FSKIT_BUMP_DEVICE_FILE" 2>/dev/null || echo "")
    if [ -n "$BUMP_DEVICE" ] && diskutil info "$BUMP_DEVICE" >/dev/null 2>&1; then
      echo "Detaching BumpAllocator disk device $BUMP_DEVICE..."
      hdiutil detach "$BUMP_DEVICE" 2>/dev/null || true
    fi
    rm -f "$FSKIT_BUMP_DEVICE_FILE"
  fi

  if [ -d "$FSKIT_BUMP_MOUNT_POINT" ]; then
    rmdir "$FSKIT_BUMP_MOUNT_POINT" 2>/dev/null || true
  fi
  rm -f "$FSKIT_BUMP_FILE"

  # --- Clean up orphaned agentfs-fskit-* temp mounts ---
  # These are created by the Rust FSKitMode::setup() via tempfile and may
  # be leaked when tests panic or processes are killed before teardown runs.
  ORPHAN_MOUNTS=$(mount | grep 'agentfs-fskit-' | awk '{print $1 " " $3}' || true)
  if [ -n "$ORPHAN_MOUNTS" ]; then
    ORPHAN_COUNT=$(echo "$ORPHAN_MOUNTS" | wc -l | tr -d ' ')
    echo "Found $ORPHAN_COUNT orphaned agentfs-fskit temp mount(s), cleaning up..."
    echo "$ORPHAN_MOUNTS" | while read -r device mountpoint; do
      echo "  Unmounting $mountpoint (device $device)..."
      if ! umount "$mountpoint" 2>/dev/null; then
        umount -f "$mountpoint" 2>/dev/null || echo "  WARNING: Failed to unmount $mountpoint" >&2
      fi
      hdiutil detach "$device" 2>/dev/null || hdiutil detach -force "$device" 2>/dev/null || echo "  WARNING: Failed to detach $device" >&2
    done
    # Clean up leftover temp directories
    find "${TMPDIR:-/tmp}" -maxdepth 1 -name 'agentfs-fskit-*' -type d -exec rm -rf {} + 2>/dev/null || true
  fi
fi

# Clean up WinFsp/AgentFS (Windows/MSYS only)
if [[ "$(uname -s)" == MSYS_NT* ]] || [[ "$(uname -s)" == MINGW* ]]; then
  echo "Cleaning up WinFsp/AgentFS test filesystem..."
  if [ -f "$WIN_WINFSP_PID_FILE" ]; then
    WINFSP_PID=$(cat "$WIN_WINFSP_PID_FILE" 2>/dev/null || echo "")
    if [ -n "$WINFSP_PID" ]; then
      # Use taskkill to terminate the process tree (cmd.exe + WinFsp host)
      taskkill //f //t //pid "$WINFSP_PID" >/dev/null 2>&1 || true
      echo "Stopped WinFsp host (PID $WINFSP_PID)"
    fi
    rm -f "$WIN_WINFSP_PID_FILE"
  fi
fi

# Remove files (only if no filesystems are still mounted under it)
if mount | grep -q "$CACHE_DIR"; then
  echo "WARNING: Filesystems still mounted under $CACHE_DIR — skipping removal" >&2
  echo "Run 'mount | grep $CACHE_DIR' to see what's still mounted." >&2
  exit 1
else
  rm -rf "$CACHE_DIR"
fi

echo "Cleanup complete."
