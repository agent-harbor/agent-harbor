#!/usr/bin/env bash
# Copyright 2025 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
# Unmounting needs the setuid fusermount3 for the same reason mounting does: on
# NixOS the plain store binary is 0555 and cannot escalate, so a PATH without
# /run/wrappers/bin first fails with EPERM.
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

# Print the PIDs of the agentharborfs-fuse-host processes serving exactly
# $mountpoint.
#
# The host takes its mount point as its LAST argument (scripts/mount-fuse.sh),
# so that, not the image name, identifies the host this unmount is about. A
# by-name `pkill -f agentharborfs-fuse-host` here used to kill every FUSE host
# on the machine — other test runs', other checkouts', other agents' — every
# time one test unmounted its own mount. Linux only, like the fusermount path
# that calls it: /proc/<pid>/cmdline is the NUL-separated argv and
# /proc/<pid>/cwd resolves a relative mount point the way the host saw it
# (https://man7.org/linux/man-pages/man5/proc_pid_cmdline.5.html).
fuse_host_pids_for_mountpoint() {
  local want pid_dir argv0 last host_cwd
  local -a argv
  want="$(realpath -m -- "$mountpoint")"
  for pid_dir in /proc/[0-9]*; do
    argv=()
    mapfile -d '' -t argv <"$pid_dir/cmdline" 2>/dev/null || continue
    [ "${#argv[@]}" -ge 2 ] || continue
    argv0="${argv[0]}"
    [ "${argv0##*/}" = "agentharborfs-fuse-host" ] || continue
    last="${argv[${#argv[@]} - 1]}"
    if [ "${last#/}" = "$last" ]; then
      host_cwd="$(readlink -- "$pid_dir/cwd" 2>/dev/null)" || continue
      last="$host_cwd/$last"
    fi
    [ "$(realpath -m -- "$last")" = "$want" ] || continue
    echo "${pid_dir##*/}"
  done
}

kill_fuse_host() {
  local -a pids
  mapfile -t pids < <(fuse_host_pids_for_mountpoint)
  if [ "${#pids[@]}" -gt 0 ]; then
    echo "⚠️  Killing the lingering agentharborfs-fuse-host for $mountpoint (PID ${pids[*]})"
    kill "${pids[@]}" >/dev/null 2>&1 || true
    sleep 1
  fi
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
