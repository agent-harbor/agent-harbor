#!/usr/bin/env bash
# Copyright 2025 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
# shellcheck source=scripts/lib/fuse-host-processes.sh
source "$SCRIPT_DIR/lib/fuse-host-processes.sh"
# Unmounting needs the setuid fusermount3 for the same reason mounting does.
# shellcheck source=scripts/lib/suid-wrappers-path.sh
source "$SCRIPT_DIR/lib/suid-wrappers-path.sh"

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
  # Was `pkill -f agentharborfs-fuse-host`, which matches the string anywhere in
  # a command line. On a host that also runs a GitHub Actions runner that
  # pattern matches `cargo nextest run ... --exclude agentharborfs-fuse-host`,
  # so this function could kill an unrelated CI job and the runner's own shell
  # wrappers. Kill only processes whose argv[0] is the binary.
  agentharborfs_kill_hosts
}

# Try fusermount first (Linux), then umount
if command -v fusermount >/dev/null 2>&1; then
  if ! fusermount -u "$mountpoint" 2>/dev/null; then
    kill_fuse_host
    fusermount -u "$mountpoint" 2>/dev/null || true
  fi
elif command -v umount >/dev/null 2>&1; then
  umount "$mountpoint" 2>/dev/null || true
else
  echo "⚠️  Neither fusermount nor umount found, manual unmounting may be required"
fi

if is_mounted; then
  echo "⚠️  FUSE filesystem still appears mounted at $mountpoint; manual cleanup may be required"
  exit 1
fi

echo "✅ FUSE filesystem unmounted from $mountpoint"
