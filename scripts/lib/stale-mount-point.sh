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

# ah_run_as_real_user: run a command as the developer when we are root on
# their behalf, else as is.
if ! declare -F ah_run_as_real_user >/dev/null 2>&1; then
  # shellcheck source=root-owned-install.sh
  source "$(dirname "${BASH_SOURCE[0]}")/root-owned-install.sh"
fi

# ah_chown_fuse_mount_root MOUNT_POINT UID GID: give the root of the
# AgentHarborFS FUSE mount at MOUNT_POINT to UID:GID, as root, without
# following anything the developer planted on the way. MOUNT_POINT and its
# parent belong to the developer, so `chown UID:GID MOUNT_POINT` by name
# follows whatever symlink sits at either by the time chown runs, and hands
# its target (a root-owned file such as /etc/shadow) to the developer.
#
# Instead a subshell changes into the directory once: chdir(2) accepts only a
# directory (a FIFO or device node planted there fails with ENOTDIR; nothing
# is opened, so nothing blocks and no device sees an open), and "." then
# names that directory for every step after, whatever happens to the path.
# Before root changes its owner, "." must be:
#   - on a FUSE file system (FUSE_SUPER_MAGIC, linux/magic.h), at its root
#     inode (FUSE_ROOT_ID, linux/fuse.h);
#   - on the device of the mount that /proc/self/mountinfo lists at exactly
#     MOUNT_POINT (the topmost one), whose type is fuse.agentharborfs (the
#     FUSE host's subtype). A parent swapped for a symlink to another FUSE
#     mount root (a system-wide mount, lxcfs, another user's allow_other
#     mount) lands on another device, or leaves nothing listed at
#     MOUNT_POINT, and is refused. Mountinfo format: proc(5).
# An AgentHarborFS-typed FUSE mount the developer made at MOUNT_POINT
# themselves passes too, which gives them nothing they did not have. Linux
# only (GNU stat). Fails, and changes nothing, otherwise; also for a
# MOUNT_POINT with white space or a backslash (mountinfo escapes those).
ah_chown_fuse_mount_root() {
  local mount_point="$1" owner="$2:$3"
  case "$mount_point" in
  /*) ;;
  *) return 1 ;;
  esac
  case "$mount_point" in
  *[[:space:]\\]*)
    echo "Not changing the owner of $mount_point: its mountinfo entry would be escaped." >&2
    return 1
    ;;
  esac
  (
    cd -P -- "$mount_point" 2>/dev/null || exit 1
    fs_magic="$(stat -f -c %t . 2>/dev/null || true)"
    inode="$(stat -c %i . 2>/dev/null || true)"
    dev="$(stat -c %d . 2>/dev/null || true)"
    case "$dev" in
    '' | *[!0-9]*) exit 1 ;;
    esac
    # dev_t to major:minor, as glibc's major()/minor() decode it.
    here="$((((dev >> 8) & 0xfff) | ((dev >> 32) & ~0xfff))):$(((dev & 0xff) | ((dev >> 12) & ~0xff)))"
    listed="$(awk -v mp="$mount_point" '
      $5 == mp {
        for (i = 7; i <= NF; i++) if ($i == "-") break
        entry = $3 " " $(i + 1)
      }
      END { print entry }
    ' /proc/self/mountinfo 2>/dev/null || true)"
    if [ "$fs_magic" != "65735546" ] || [ "$inode" != "1" ]; then
      echo "Not changing the owner of $mount_point: it is not the root of a FUSE mount (magic '$fs_magic', inode '$inode')." >&2
      exit 1
    fi
    if [ "$listed" != "$here fuse.agentharborfs" ]; then
      echo "Not changing the owner of $mount_point: the directory reached ($here) is not the AgentHarborFS mount listed there ('$listed')." >&2
      exit 1
    fi
    chown -- "$owner" .
  )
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
