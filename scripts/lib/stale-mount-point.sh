#!/usr/bin/env bash
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# Clear the way for the AgentHarborFS FUSE mount at a mount point that may hold
# leftovers from an earlier run (scripts/start-ah-fs-snapshots-daemon.sh).
#
# The mount point and its parent belong to the developer (by default
# $XDG_RUNTIME_DIR/agentharborfs-<worktree>), while the start script may run
# as root: through sudo, or as the root-owned copy the agent-iteration drop-in
# names. Anything root does there by path follows whatever the developer's
# other processes planted. Moving the leftovers one by one into a
# `<mount point>.stale.<timestamp>` directory created with `mkdir -p` let a
# symlink planted under that predictable name send them, as root, into any
# directory (an `ld.so.preload` into /etc). So the leftovers are set aside in
# one rename of the whole mount point directory, done as the developer: a
# rename within one directory needs no access to the entries (root-owned
# leftovers included), and as the developer it can only touch what the
# developer could touch anyway.
#
# Expects REAL_UID and REAL_GID (the start script's identity normalization);
# defaults to the current user. Linux only (GNU `mv -T`), like the FUSE mount
# path that calls it.

is_mount_point_mounted() {
  local mount_point="$1"
  grep -Fq " $mount_point " /proc/self/mountinfo 2>/dev/null
}

# Run a command as the developer when we are root on their behalf, else as is.
ah_run_as_real_user() {
  local uid="${REAL_UID:-$(id -u)}" gid="${REAL_GID:-$(id -g)}"
  if [ "$(id -u)" != "0" ] || [ "$uid" = "0" ]; then
    "$@"
  elif command -v setpriv >/dev/null 2>&1; then
    setpriv --reuid="$uid" --regid="$gid" --init-groups -- "$@"
  else
    sudo -n -u "#$uid" -g "#$gid" -- "$@"
  fi
}

prepare_mount_point_for_mount() {
  local mount_point="$1"

  # Every root operation below takes the path as given; a symlink would point
  # them (and the FUSE mount) somewhere else.
  if [ -L "$mount_point" ]; then
    echo "Mount point $mount_point is a symlink; refusing to use it. Remove it and rerun."
    return 1
  fi

  if is_mount_point_mounted "$mount_point"; then
    echo "Detected existing mount at $mount_point; attempting to unmount stale mount..."
    sudo fusermount -u "$mount_point" >/dev/null 2>&1 || sudo umount "$mount_point" >/dev/null 2>&1 || true
  fi

  if is_mount_point_mounted "$mount_point"; then
    echo "Mount point $mount_point is already mounted and could not be unmounted"
    return 1
  fi

  if [ -d "$mount_point" ] && find "$mount_point" -mindepth 1 -maxdepth 1 -print -quit | grep -q .; then
    # A fresh name: never one that exists in any form, symlinks included.
    local backup n=0
    backup="${mount_point}.stale.$(date +%Y%m%d-%H%M%S).$$"
    while [ -e "$backup" ] || [ -L "$backup" ]; do
      n=$((n + 1))
      backup="${mount_point}.stale.$(date +%Y%m%d-%H%M%S).$$.$n"
    done
    echo "Mount point $mount_point is non-empty; moving it aside to $backup"
    # `mv -T` renames the directory itself and never moves it *into* an
    # existing directory; onto anything that appeared at that name meanwhile it
    # fails (a symlink or file: ENOTDIR, a non-empty directory: ENOTEMPTY).
    if ! ah_run_as_real_user mv -T -- "$mount_point" "$backup"; then
      echo "Could not move $mount_point aside as uid ${REAL_UID:-$(id -u)}; move or remove it yourself and rerun."
      return 1
    fi
    if ! ah_run_as_real_user mkdir -- "$mount_point"; then
      echo "Could not recreate $mount_point as uid ${REAL_UID:-$(id -u)}."
      return 1
    fi
  fi

  return 0
}
