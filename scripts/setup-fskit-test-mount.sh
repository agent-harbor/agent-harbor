#!/usr/bin/env bash
# Copyright 2025 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

# Set up a persistent FSKit/AgentFS test mount.
#
# This creates a long-lived FSKit mount at ~/.cache/agent-harbor/fskit_mount
# that test processes can reuse, avoiding the ~12s mount/teardown overhead
# per test. No sudo required.
#
# Usage:
#   scripts/setup-fskit-test-mount.sh   # set up the mount
#   scripts/setup-fskit-test-mount.sh --teardown  # tear it down
#
# The shared_fs_tests detect this mount automatically via try_preexisting_fskit_mount().

set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
source "$SCRIPT_DIR/test-filesystems-config.sh"

teardown() {
  echo "Tearing down FSKit test mount..."
  if mount | grep -q "$FSKIT_MOUNT_POINT"; then
    umount "$FSKIT_MOUNT_POINT" 2>/dev/null || diskutil unmount "$FSKIT_MOUNT_POINT" 2>/dev/null || true
  fi
  if [ -f "$FSKIT_DEVICE_FILE" ]; then
    local dev
    dev=$(cat "$FSKIT_DEVICE_FILE")
    if [ -n "$dev" ]; then
      hdiutil detach "$dev" -force 2>/dev/null || true
    fi
    rm -f "$FSKIT_DEVICE_FILE"
  fi
  echo "Done."
}

if [[ "${1:-}" == "--teardown" ]]; then
  teardown
  exit 0
fi

# Sanity checks
if [[ "$(uname -s)" != "Darwin" ]]; then
  echo "FSKit is macOS-only. Skipping."
  exit 0
fi

if ! pluginkit -m -p com.apple.fskit.fsmodule 2>/dev/null | grep -q "com.agentharbor.AgentHarbor.AgentHarborFS"; then
  echo "⚠️  AgentFS FSKit extension is not activated."
  echo "   Activate in System Settings → General → Login Items & Extensions"
  exit 1
fi

# Already mounted?
if mount | grep -q "$FSKIT_MOUNT_POINT"; then
  echo "FSKit test mount already active at $FSKIT_MOUNT_POINT"
  exit 0
fi

# Clean up any stale state
teardown 2>/dev/null || true

mkdir -p "$CACHE_DIR"

# Create backing disk image
if [ ! -f "$FSKIT_FILE" ]; then
  echo "Creating 100MB FSKit backing image..."
  mkfile -n 100m "$FSKIT_FILE"
else
  echo "FSKit backing image already exists."
fi

# Attach as raw disk
echo "Attaching disk image..."
DISK_DEVICE=$(hdiutil attach -imagekey diskimage-class=CRawDiskImage -nomount "$FSKIT_FILE" 2>/dev/null | awk '/\/dev\/disk[0-9]+/ {print $1}')

if [ -z "$DISK_DEVICE" ]; then
  echo "❌ Failed to attach disk image"
  exit 1
fi
echo "✅ Disk attached as: $DISK_DEVICE"
echo "$DISK_DEVICE" >"$FSKIT_DEVICE_FILE"

mkdir -p "$FSKIT_MOUNT_POINT"

# Mount with FSKit
FSKIT_MOUNTED=false
if timeout 15 mount -F -t "$FSKIT_FS_TYPE" "$DISK_DEVICE" "$FSKIT_MOUNT_POINT" 2>/dev/null; then
  FSKIT_MOUNTED=true
else
  # Refresh fskit_agent on first-attempt failure
  echo "⚠️  First mount attempt failed, refreshing fskit_agent..."
  FSKIT_AGENT_PID=$(pgrep fskit_agent 2>/dev/null || true)
  if [ -n "$FSKIT_AGENT_PID" ]; then
    kill -HUP "$FSKIT_AGENT_PID"
    sleep 2
    if timeout 15 mount -F -t "$FSKIT_FS_TYPE" "$DISK_DEVICE" "$FSKIT_MOUNT_POINT" 2>/dev/null; then
      FSKIT_MOUNTED=true
    fi
  fi
fi

if $FSKIT_MOUNTED; then
  echo "✅ FSKit test mount ready at $FSKIT_MOUNT_POINT"
  echo ""
  echo "Tests will automatically use this mount (~0ms setup vs ~12s per test)."
  echo "To tear down: $0 --teardown"
else
  echo "❌ Failed to mount FSKit filesystem"
  echo "   Check: log show --predicate 'subsystem == \"com.agentharbor.AgentHarborFS\"' --last 1m"
  hdiutil detach "$DISK_DEVICE" 2>/dev/null || true
  rm -f "$FSKIT_DEVICE_FILE"
  exit 1
fi
