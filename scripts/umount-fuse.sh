#!/usr/bin/env bash
# Copyright 2025 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

mountpoint="$1"

is_mounted() {
  mount | grep -F " on $mountpoint " >/dev/null 2>&1
}

if [ ! -d "$mountpoint" ]; then
  if is_mounted; then
    echo "⚠️  Mount point $mountpoint is unreachable but still mounted; attempting forced unmount..."
  else
    echo "Error: Mount point $mountpoint does not exist"
    echo "Hint: Mount the filesystem first with: just mount-fuse $mountpoint"
    exit 1
  fi
fi

echo "🔌 Unmounting FUSE filesystem from $mountpoint..."

kill_fuse_host() {
  if pgrep -f agentfs-fuse-host >/dev/null 2>&1; then
    echo "⚠️  Killing lingering agentfs-fuse-host processes"
    pkill -f agentfs-fuse-host >/dev/null 2>&1 || sudo pkill -f agentfs-fuse-host >/dev/null 2>&1 || true
    sleep 1
  fi
}

attempt_unmount() {
  local did_something=false
  if command -v fusermount >/dev/null 2>&1; then
    did_something=true
    fusermount -u "$mountpoint" 2>/dev/null && return 0
    sudo fusermount -u "$mountpoint" 2>/dev/null && return 0
  fi
  if command -v umount >/dev/null 2>&1; then
    did_something=true
    umount "$mountpoint" 2>/dev/null && return 0
    sudo umount "$mountpoint" 2>/dev/null && return 0
  fi
  if [[ "$did_something" == "false" ]]; then
    echo "⚠️  Neither fusermount nor umount found, manual unmounting may be required"
  fi
  return 1
}

attempt_unmount || true
if is_mounted; then
  kill_fuse_host
  attempt_unmount || true
fi

if is_mounted; then
  echo "⚠️  FUSE filesystem still appears mounted at $mountpoint; manual cleanup may be required"
  exit 1
fi

echo "✅ FUSE filesystem unmounted from $mountpoint"
