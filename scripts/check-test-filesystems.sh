#!/usr/bin/env bash
# Copyright 2025 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

set -euo pipefail

# Source shared configuration
SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
source "$SCRIPT_DIR/test-filesystems-config.sh"

ZFS_DELEGATION_READY=false

echo "Checking test filesystems status..."
echo "Cache directory: $CACHE_DIR"
echo ""

# Check if cache directory exists
if [ -d "$CACHE_DIR" ]; then
  echo "✅ Cache directory exists"
  BACKING_FILE_LIST=$(find "$CACHE_DIR" ! -path "$CACHE_DIR" -prune \
    \( -name 'zfs_backing*' -o -name 'btrfs_backing*' -o \
    -name 'apfs_backing*' -o -name 'fskit_backing*' -o \
    -name '*.img' -o -name '*.sparseimage' -o -name '*.dmg' \) \
    -exec ls -la {} +)
  if [ -n "$BACKING_FILE_LIST" ]; then
    printf '%s\n' "$BACKING_FILE_LIST"
  else
    echo "   No backing files found"
  fi
else
  echo "❌ Cache directory does not exist"
  echo "   Run 'just create-test-filesystems' to set up test filesystems"
  exit 1
fi

echo ""

# Check ZFS status
echo "ZFS Status:"
if command -v zfs >/dev/null 2>&1; then
  echo "  ✅ ZFS tools available"

  # Determine which dataset to check.
  if [ -n "${AH_ZFS_NATIVE_PARENT:-}" ]; then
    ZFS_TEST_DATASET="$AH_ZFS_NATIVE_PARENT/$ZFS_POOL/test_dataset"
    echo "  ℹ️  Mode: native dataset (under $AH_ZFS_NATIVE_PARENT)"
  else
    ZFS_TEST_DATASET="$ZFS_POOL/test_dataset"
    echo "  ℹ️  Mode: file-backed pool"
    if [ -f "$ZFS_FILE" ]; then
      echo "  ✅ ZFS backing file exists ($(du -h "$ZFS_FILE" | cut -f1))"
    else
      echo "  ❌ ZFS backing file missing"
    fi
  fi

  if zfs list "$ZFS_TEST_DATASET" >/dev/null 2>&1; then
    echo "  ✅ ZFS dataset '$ZFS_TEST_DATASET' exists"

    if ! MOUNTPOINT=$(zfs get -H -o value mountpoint "$ZFS_TEST_DATASET"); then
      echo "  ❌ Failed to inspect the dataset mountpoint"
      MOUNTPOINT="<unknown>"
      ZFS_MOUNTED="<unknown>"
    elif ! ZFS_MOUNTED=$(zfs get -H -o value mounted "$ZFS_TEST_DATASET"); then
      echo "  ❌ Failed to inspect whether the dataset is mounted"
      ZFS_MOUNTED="<unknown>"
    fi
    if [ "$ZFS_MOUNTED" = "yes" ] && [ -d "$MOUNTPOINT" ]; then
      echo "  ✅ Dataset mounted at $MOUNTPOINT"
      ZFS_USED=$(zfs get -H -o value used "$ZFS_TEST_DATASET" 2>/dev/null || echo "?")
      ZFS_AVAIL=$(zfs get -H -o value available "$ZFS_TEST_DATASET" 2>/dev/null || echo "?")
      ZFS_REFER=$(zfs get -H -o value referenced "$ZFS_TEST_DATASET" 2>/dev/null || echo "?")
      ZFS_QUOTA=$(zfs get -H -o value quota "${ZFS_TEST_DATASET%/*}" 2>/dev/null || echo "none")
      echo "  📊 Capacity: used=$ZFS_USED  available=$ZFS_AVAIL  referenced=$ZFS_REFER  quota=$ZFS_QUOTA"
      if bash "$SCRIPT_DIR/check-zfs-test-delegation.sh" "$ZFS_TEST_DATASET"; then
        ZFS_DELEGATION_READY=true
      fi
    else
      echo "  ❌ Dataset not mounted (expected at $MOUNTPOINT, mounted=$ZFS_MOUNTED)"
    fi
  else
    echo "  ❌ ZFS dataset '$ZFS_TEST_DATASET' missing"
    if [ -z "${AH_ZFS_NATIVE_PARENT:-}" ] && ! zpool list "$ZFS_POOL" >/dev/null 2>&1; then
      echo "  ❌ ZFS pool '$ZFS_POOL' does not exist"
    fi
  fi
else
  echo "  ❌ ZFS tools not available"
fi

echo ""

# Check Btrfs status
echo "Btrfs Status:"
if command -v mkfs.btrfs >/dev/null 2>&1; then
  echo "  ✅ Btrfs tools available"

  if [ -f "$BTRFS_FILE" ]; then
    echo "  ✅ Btrfs backing file exists ($(du -h "$BTRFS_FILE" | cut -f1))"
  else
    echo "  ❌ Btrfs backing file missing"
  fi

  if [ -b "$BTRFS_LOOP" ]; then
    echo "  ✅ Btrfs loop device $BTRFS_LOOP exists"

    # Check if mounted by checking if the expected mount point is a mount point
    if mountpoint -q "$CACHE_DIR/btrfs_mount"; then
      echo "  ✅ Btrfs filesystem mounted at $CACHE_DIR/btrfs_mount"

      if [ -d "$CACHE_DIR/btrfs_mount/test_subvol" ]; then
        echo "  ✅ Test subvolume exists at $CACHE_DIR/btrfs_mount/test_subvol"
        # Report capacity
        BTRFS_DF=$(df -h "$CACHE_DIR/btrfs_mount/test_subvol" 2>/dev/null | tail -1 || true)
        if [ -n "$BTRFS_DF" ]; then
          BTRFS_SIZE=$(echo "$BTRFS_DF" | awk '{print $2}')
          BTRFS_USED=$(echo "$BTRFS_DF" | awk '{print $3}')
          BTRFS_AVAIL=$(echo "$BTRFS_DF" | awk '{print $4}')
          BTRFS_PCT=$(echo "$BTRFS_DF" | awk '{print $5}')
          echo "  📊 Capacity: size=$BTRFS_SIZE  used=$BTRFS_USED  available=$BTRFS_AVAIL  ($BTRFS_PCT)"
        fi
      else
        echo "  ❌ Test subvolume missing"
      fi
    else
      echo "  ❌ Btrfs filesystem not mounted"
    fi
  else
    echo "  ❌ Btrfs loop device $BTRFS_LOOP does not exist"
  fi
else
  echo "  ❌ Btrfs tools not available"
fi

echo ""

# Check APFS status (macOS only)
echo "APFS Status:"
if [[ "$(uname -s)" == "Darwin" ]]; then
  echo "  ✅ Running on macOS"

  if [ -f "$APFS_FILE" ]; then
    echo "  ✅ APFS backing file exists ($(du -h "$APFS_FILE" | cut -f1))"
  else
    echo "  ❌ APFS backing file missing"
  fi

  # Check if volume is attached
  if hdiutil info | grep -q "$APFS_VOLNAME"; then
    echo "  ✅ APFS volume '$APFS_VOLNAME' is attached"

    # Check if mounted
    if [ -d "/Volumes/$APFS_VOLNAME" ]; then
      echo "  ✅ APFS volume mounted at /Volumes/$APFS_VOLNAME"

      # Check filesystem type
      if command -v diskutil >/dev/null 2>&1; then
        FS_TYPE=$(diskutil info "/Volumes/$APFS_VOLNAME" 2>/dev/null | grep "File System Personality:" | sed 's/.*: //' | tr -d '\n' | xargs)
        if [[ "$FS_TYPE" == "APFS" ]]; then
          echo "  ✅ Filesystem type: $FS_TYPE"
        else
          echo "  ⚠️  Unexpected filesystem type: $FS_TYPE"
        fi
      fi

      # Check if writable
      if [ -w "/Volumes/$APFS_VOLNAME" ]; then
        echo "  ✅ Mount point is writable"
      else
        echo "  ❌ Mount point is not writable"
      fi
      # Report capacity
      APFS_DF=$(df -h "/Volumes/$APFS_VOLNAME" 2>/dev/null | tail -1 || true)
      if [ -n "$APFS_DF" ]; then
        APFS_SIZE=$(echo "$APFS_DF" | awk '{print $2}')
        APFS_USED=$(echo "$APFS_DF" | awk '{print $3}')
        APFS_AVAIL=$(echo "$APFS_DF" | awk '{print $4}')
        echo "  📊 Capacity: size=$APFS_SIZE  used=$APFS_USED  available=$APFS_AVAIL"
      fi
    else
      echo "  ❌ APFS volume not mounted at expected location /Volumes/$APFS_VOLNAME"
    fi
  else
    echo "  ❌ APFS volume '$APFS_VOLNAME' not attached"
  fi
else
  echo "  ℹ️  APFS check skipped (not on macOS)"
fi

echo ""

# Check FUSE/AgentHarborFS status
echo "FUSE/AgentHarborFS Status:"
if [ -f "$FUSE_PID_FILE" ]; then
  FUSE_PID=$(cat "$FUSE_PID_FILE" 2>/dev/null || echo "")
  if [ -n "$FUSE_PID" ] && kill -0 "$FUSE_PID" 2>/dev/null; then
    echo "  ✅ FUSE host process running (PID $FUSE_PID)"
  else
    echo "  ❌ FUSE host process not running (stale PID file)"
  fi
else
  echo "  ❌ FUSE host PID file missing"
fi

if mount | grep -q "$FUSE_MOUNT_POINT"; then
  echo "  ✅ FUSE filesystem mounted at $FUSE_MOUNT_POINT"
  if [ -w "$FUSE_MOUNT_POINT" ]; then
    echo "  ✅ Mount point is writable"
  else
    echo "  ❌ Mount point is not writable"
  fi
  if [ -f "$FUSE_MOUNT_POINT/.agentharborfs/control" ]; then
    echo "  ✅ Control file accessible"
  else
    echo "  ❌ Control file not accessible"
  fi
  # Report capacity (FUSE uses tmpfs backstore by default)
  FUSE_DF=$(df -h "$FUSE_MOUNT_POINT" 2>/dev/null | tail -1 || true)
  if [ -n "$FUSE_DF" ]; then
    FUSE_SIZE=$(echo "$FUSE_DF" | awk '{print $2}')
    FUSE_USED=$(echo "$FUSE_DF" | awk '{print $3}')
    FUSE_AVAIL=$(echo "$FUSE_DF" | awk '{print $4}')
    echo "  📊 Capacity: size=$FUSE_SIZE  used=$FUSE_USED  available=$FUSE_AVAIL"
  fi
else
  echo "  ❌ FUSE filesystem not mounted"
fi

echo ""

# Check FSKit/AgentHarborFS status (macOS only)
echo "FSKit/AgentHarborFS InMemory Status:"
if [[ "$(uname -s)" == "Darwin" ]]; then
  echo "  ✅ Running on macOS"

  # Check if extension is activated
  if pluginkit -m -p com.apple.fskit.fsmodule 2>/dev/null | grep -q "com.agentharbor.AgentHarbor.AgentHarborFS"; then
    echo "  ✅ AgentHarborFS FSKit extension is activated"
  else
    echo "  ❌ AgentHarborFS FSKit extension is not activated"
    echo "     Activate in System Settings → General → Login Items & Extensions"
  fi

  if [ -f "$FSKIT_FILE" ]; then
    echo "  ✅ FSKit backing file exists ($(du -h "$FSKIT_FILE" | cut -f1))"
  else
    echo "  ❌ FSKit backing file missing"
  fi

  # Check if disk device is attached
  if [ -f "$FSKIT_DEVICE_FILE" ]; then
    DISK_DEVICE=$(cat "$FSKIT_DEVICE_FILE" 2>/dev/null || echo "")
    if [ -n "$DISK_DEVICE" ] && diskutil info "$DISK_DEVICE" >/dev/null 2>&1; then
      echo "  ✅ Disk device $DISK_DEVICE is attached"
    else
      echo "  ❌ Disk device not attached (device file exists but device missing)"
    fi
  else
    echo "  ❌ Disk device file missing"
  fi

  # Check if mounted
  if mount | grep -q "$FSKIT_MOUNT_POINT"; then
    echo "  ✅ FSKit filesystem mounted at $FSKIT_MOUNT_POINT"

    # Check if writable
    if [ -w "$FSKIT_MOUNT_POINT" ]; then
      echo "  ✅ Mount point is writable"
    else
      echo "  ❌ Mount point is not writable"
    fi

    # Check filesystem type
    if mount | grep "$FSKIT_MOUNT_POINT" | grep -q "$FSKIT_FS_TYPE"; then
      echo "  ✅ Filesystem type: $FSKIT_FS_TYPE"
    else
      echo "  ⚠️  Unexpected filesystem type"
    fi
    # Report capacity
    FSKIT_DF=$(df -h "$FSKIT_MOUNT_POINT" 2>/dev/null | tail -1 || true)
    if [ -n "$FSKIT_DF" ]; then
      FSKIT_SIZE=$(echo "$FSKIT_DF" | awk '{print $2}')
      FSKIT_USED=$(echo "$FSKIT_DF" | awk '{print $3}')
      FSKIT_AVAIL=$(echo "$FSKIT_DF" | awk '{print $4}')
      echo "  📊 Capacity: size=$FSKIT_SIZE  used=$FSKIT_USED  available=$FSKIT_AVAIL"
    fi
  else
    echo "  ❌ FSKit filesystem not mounted"
  fi
else
  echo "  ℹ️  FSKit check skipped (not on macOS)"
fi

echo ""

# Check FSKit/AgentHarborFS BumpAllocator status (macOS only)
echo "FSKit/AgentHarborFS BumpAllocator Status:"
if [[ "$(uname -s)" == "Darwin" ]]; then
  if [ -f "$FSKIT_BUMP_FILE" ]; then
    echo "  ✅ BumpAllocator backing file exists ($(du -h "$FSKIT_BUMP_FILE" | cut -f1))"
  else
    echo "  ❌ BumpAllocator backing file missing"
  fi

  if [ -f "$FSKIT_BUMP_DEVICE_FILE" ]; then
    BUMP_DEVICE=$(cat "$FSKIT_BUMP_DEVICE_FILE" 2>/dev/null || echo "")
    if [ -n "$BUMP_DEVICE" ] && diskutil info "$BUMP_DEVICE" >/dev/null 2>&1; then
      echo "  ✅ BumpAllocator disk device $BUMP_DEVICE is attached"
    else
      echo "  ❌ BumpAllocator disk device not attached"
    fi
  else
    echo "  ❌ BumpAllocator disk device file missing"
  fi

  if mount | grep -q "$FSKIT_BUMP_MOUNT_POINT"; then
    echo "  ✅ BumpAllocator filesystem mounted at $FSKIT_BUMP_MOUNT_POINT"

    if [ -w "$FSKIT_BUMP_MOUNT_POINT" ]; then
      echo "  ✅ BumpAllocator mount point is writable"
    else
      echo "  ❌ BumpAllocator mount point is not writable"
    fi
    # Report capacity
    BUMP_DF=$(df -h "$FSKIT_BUMP_MOUNT_POINT" 2>/dev/null | tail -1 || true)
    if [ -n "$BUMP_DF" ]; then
      BUMP_SIZE=$(echo "$BUMP_DF" | awk '{print $2}')
      BUMP_USED=$(echo "$BUMP_DF" | awk '{print $3}')
      BUMP_AVAIL=$(echo "$BUMP_DF" | awk '{print $4}')
      echo "  📊 Capacity: size=$BUMP_SIZE  used=$BUMP_USED  available=$BUMP_AVAIL"
    fi
  else
    echo "  ❌ BumpAllocator filesystem not mounted"
  fi
else
  echo "  ℹ️  FSKit BumpAllocator check skipped (not on macOS)"
fi

echo ""

# Summary
ZFS_READY=false
BTRFS_READY=false
FUSE_READY=false
APFS_READY=false
FSKIT_READY=false
FSKIT_BUMP_READY=false

if command -v zfs >/dev/null 2>&1; then
  if [ -n "${AH_ZFS_NATIVE_PARENT:-}" ]; then
    if $ZFS_DELEGATION_READY &&
      zfs list "$AH_ZFS_NATIVE_PARENT/$ZFS_POOL/test_dataset" >/dev/null 2>&1; then
      ZFS_READY=true
    fi
  elif zpool list "$ZFS_POOL" >/dev/null 2>&1 && zfs list "$ZFS_POOL/test_dataset" >/dev/null 2>&1; then
    if $ZFS_DELEGATION_READY; then
      ZFS_READY=true
    fi
  fi
fi

if command -v mkfs.btrfs >/dev/null 2>&1 && [ -b "$BTRFS_LOOP" ] && mountpoint -q "$CACHE_DIR/btrfs_mount"; then
  BTRFS_READY=true
fi

if [ -f "$FUSE_PID_FILE" ] && mount | grep -q "$FUSE_MOUNT_POINT" && [ -f "$FUSE_MOUNT_POINT/.agentharborfs/control" ]; then
  FUSE_READY=true
fi

if [[ "$(uname -s)" == "Darwin" ]] && [ -f "$APFS_FILE" ] && hdiutil info | grep -q "$APFS_VOLNAME" && [ -d "/Volumes/$APFS_VOLNAME" ] && [ -w "/Volumes/$APFS_VOLNAME" ]; then
  APFS_READY=true
fi

if [[ "$(uname -s)" == "Darwin" ]] && [ -f "$FSKIT_FILE" ] && [ -f "$FSKIT_DEVICE_FILE" ] && mount | grep -q "$FSKIT_MOUNT_POINT" && [ -w "$FSKIT_MOUNT_POINT" ]; then
  FSKIT_READY=true
fi

if [[ "$(uname -s)" == "Darwin" ]] && [ -f "$FSKIT_BUMP_FILE" ] && [ -f "$FSKIT_BUMP_DEVICE_FILE" ] && mount | grep -q "$FSKIT_BUMP_MOUNT_POINT" && [ -w "$FSKIT_BUMP_MOUNT_POINT" ]; then
  FSKIT_BUMP_READY=true
fi

echo "Summary:"
if $ZFS_READY; then
  echo "  ✅ ZFS test filesystem ready"
else
  echo "  ❌ ZFS test filesystem not ready"
fi

if $BTRFS_READY; then
  echo "  ✅ Btrfs test filesystem ready"
else
  echo "  ❌ Btrfs test filesystem not ready"
fi

if $FUSE_READY; then
  echo "  ✅ FUSE/AgentHarborFS test filesystem ready"
else
  echo "  ❌ FUSE/AgentHarborFS test filesystem not ready"
fi

if [[ "$(uname -s)" == "Darwin" ]]; then
  if $APFS_READY; then
    echo "  ✅ APFS test filesystem ready"
  else
    echo "  ❌ APFS test filesystem not ready"
  fi

  if $FSKIT_READY; then
    echo "  ✅ FSKit/AgentHarborFS InMemory test filesystem ready"
  else
    echo "  ❌ FSKit/AgentHarborFS InMemory test filesystem not ready"
  fi

  if $FSKIT_BUMP_READY; then
    echo "  ✅ FSKit/AgentHarborFS BumpAllocator test filesystem ready"
  else
    echo "  ❌ FSKit/AgentHarborFS BumpAllocator test filesystem not ready"
  fi
fi

if $ZFS_READY || $BTRFS_READY || $FUSE_READY || $APFS_READY || $FSKIT_READY || $FSKIT_BUMP_READY; then
  echo ""
  echo "Test filesystems are ready! You can run ZFS/Btrfs/APFS/FSKit provider tests."
  exit 0
else
  echo ""
  echo "No test filesystems are ready."
  echo "Run 'just create-test-filesystems' to set up test filesystems."
  exit 1
fi
