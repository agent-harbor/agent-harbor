#!/usr/bin/env bash
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

# prepare_mount_point_for_mount (scripts/lib/stale-mount-point.sh), which
# start-ah-fs-snapshots-daemon.sh runs before the FUSE mount, possibly as
# root, must not follow anything planted around the developer's mount point.
#
# 1. Symlinks to a "victim" directory are planted under every
#    `<mount point>.stale.<timestamp>` name of the next few seconds (the name
#    the old code created with `mkdir -p` and then moved the leftovers into
#    with `mv`/`sudo mv`), and under the `.<pid>` and `.<pid>.1` names the
#    current code would try first. The leftovers (an `ld.so.preload` among
#    them) must end up set aside in a real directory, and the victim must stay
#    empty.
# 2. A mount point that is itself a symlink is refused and left alone.
# 3. Run as root for a developer (REAL_UID=65534 here), the set-aside rename
#    and the recreated mount point must be the developer's, not root's, even
#    with root-owned leftovers inside. Needs root and setpriv; skipped
#    otherwise, which the log says.
# 4. (F3) ah_chown_fuse_mount_root, which gives the FUSE mount root to the
#    developer after the mount, run as root on a mount point that is a
#    developer's symlink to a root-owned directory, and on a plain directory:
#    both are refused (neither is the AgentHarborFS mount listed at that
#    path) and keep their owner. Needs root; skipped otherwise. (Case 6
#    makes the FUSE mount it accepts.)
# 5. (delta review D4) A FIFO at the mount point: ah_chown_fuse_mount_root
#    returns at once with a failure instead of blocking in an open. Any user.
# 6. ah_chown_fuse_mount_root across a swap after its checks. On a real
#    AgentHarborFS-typed FUSE mount root (bindfs over a fresh tmpfs, whose
#    root is inode 1) it gives the root to the developer. Then a `chown` hook
#    first on PATH replaces the mount point with a symlink to a root-owned
#    directory (lazy unmount, rmdir, ln -s) just before the real chown runs:
#    the owner still goes to the mount root the checks passed, and the
#    directory keeps root's. Needs root, /dev/fuse and bindfs (on PATH, or
#    named by AH_TEST_BINDFS); skipped otherwise, which the log says.
#
# Restore the old per-entry `mkdir -p "$backup"` / `mv "$entry" "$backup/"`
# and case 1 fails. Replace ah_chown_fuse_mount_root's body with the old
# `chown "$2:$3" "$1"` and case 4 fails; open the path with
# `exec {fd}<"$1"` instead of the `cd` and case 5 fails (it blocks until the
# timeout); chown by name after the checks (`chown -- "$owner"
# "$mount_point"` for `chown -- "$owner" .`) and case 6 fails. Linux only;
# everything happens in a temporary directory.

set -euo pipefail

# Select this checkout's test snapshots daemon (and the worktree-isolated state
# paths): a test selects it itself, the dev shell does not
# (specs/FS-Snapshots/FS-Snapshots-Overview.md § "Development Mode").
export AH_DEV_MODE=1

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd "$SCRIPT_DIR/../.." && pwd)"
LOG_DIR="$REPO_ROOT/target/test-logs"
LOG_FILE="$LOG_DIR/stale-mount-point-$$-$(date +%s%N).log"
mkdir -p "$LOG_DIR"
: >"$LOG_FILE"

fail() {
  echo "FAIL: $*" >>"$LOG_FILE"
  echo "FAIL: $* (log: $LOG_FILE, $(wc -c <"$LOG_FILE") bytes)" >&2
  exit 1
}

if [ "$(uname -s)" != "Linux" ]; then
  echo "skip: the FUSE mount path is Linux-only" >>"$LOG_FILE"
  exit 0
fi

TMP_ROOT="$(mktemp -d)"
# Case 6's mounts (in mount order) and FUSE server, undone however the test
# ends: a mount left behind would keep its directory from being removed.
RACE_MOUNTS=()
BINDFS_PID=""
undo_race_mounts() {
  local i
  for ((i = ${#RACE_MOUNTS[@]} - 1; i >= 0; i--)); do
    if grep -Fq " ${RACE_MOUNTS[i]} " /proc/self/mountinfo 2>/dev/null; then
      umount -l -- "${RACE_MOUNTS[i]}" 2>/dev/null || true
    fi
  done
  RACE_MOUNTS=()
  if [ -n "$BINDFS_PID" ]; then
    kill "$BINDFS_PID" 2>/dev/null || true
    wait "$BINDFS_PID" 2>/dev/null || true
    BINDFS_PID=""
  fi
}
trap 'undo_race_mounts; rm -rf "$TMP_ROOT"' EXIT

# A sudo that records and refuses, so nothing here can escalate.
mkdir -p "$TMP_ROOT/stubs"
cat >"$TMP_ROOT/stubs/sudo" <<EOF
#!/bin/sh
echo "sudo \$*" >>"$TMP_ROOT/sudo.log"
exit 1
EOF
chmod 0755 "$TMP_ROOT/stubs/sudo"
export PATH="$TMP_ROOT/stubs:$PATH"

# shellcheck source=../lib/stale-mount-point.sh
source "$REPO_ROOT/scripts/lib/stale-mount-point.sh"
REAL_UID="$(id -u)"
REAL_GID="$(id -g)"

# ── 1. planted symlinks under the backup names ───────────────────────────────
mp="$TMP_ROOT/run/agentharborfs-test"
victim="$TMP_ROOT/victim"
mkdir -p "$mp/subdir" "$victim"
echo "/home/dev/evil.so" >"$mp/ld.so.preload"
now="$(date +%s)"
for offset in $(seq -2 20); do
  stamp="$(date -d "@$((now + offset))" +%Y%m%d-%H%M%S)"
  # $$ is this shell's PID, which the sourced function's $$ is too.
  for name in "${mp}.stale.$stamp" "${mp}.stale.$stamp.$$" "${mp}.stale.$stamp.$$.1"; do
    ln -s "$victim" "$name"
  done
done
prepare_mount_point_for_mount "$mp" >>"$LOG_FILE" 2>&1 || fail "refused an ordinary non-empty mount point"
[ -z "$(ls -A "$victim")" ] || fail "leftovers were moved through a planted symlink into $victim: $(find "$victim" -mindepth 1 -maxdepth 1 -printf '%f ')"
[ -d "$mp" ] && [ ! -L "$mp" ] || fail "the mount point was not recreated as a directory"
[ -z "$(ls -A "$mp")" ] || fail "the recreated mount point is not empty"
set_aside=()
for candidate in "$mp".stale.*; do
  [ -L "$candidate" ] || set_aside+=("$candidate")
done
[ "${#set_aside[@]}" -eq 1 ] || fail "expected one set-aside directory, found ${#set_aside[@]}"
[ -f "${set_aside[0]}/ld.so.preload" ] && [ -d "${set_aside[0]}/subdir" ] ||
  fail "the leftovers are not in ${set_aside[0]}"
echo "case 1 ok: set aside in ${set_aside[0]}" >>"$LOG_FILE"

# ── 2. a symlinked mount point ───────────────────────────────────────────────
link="$TMP_ROOT/run/agentharborfs-link"
target="$TMP_ROOT/victim2"
mkdir -p "$target"
echo keep >"$target/file"
ln -s "$target" "$link"
if prepare_mount_point_for_mount "$link" >>"$LOG_FILE" 2>&1; then
  fail "accepted a mount point that is a symlink"
fi
[ -L "$link" ] && [ "$(cat "$target/file")" = keep ] && [ "$(ls -A "$target")" = file ] ||
  fail "touched a symlinked mount point or its target"
echo "case 2 ok" >>"$LOG_FILE"

# ── 3. run as root for a developer: the rename is the developer's ────────────
if [ "$(id -u)" = "0" ] && command -v setpriv >/dev/null 2>&1 && setpriv --reuid=65534 --regid=65534 --clear-groups true 2>/dev/null; then
  chmod 0755 "$TMP_ROOT"
  parent="$TMP_ROOT/dev-run"
  mkdir -p "$parent/agentharborfs-dev/root-owned-dir"
  echo secret >"$parent/agentharborfs-dev/root-owned-file"
  chmod 0600 "$parent/agentharborfs-dev/root-owned-file"
  chown 65534:65534 "$parent" "$parent/agentharborfs-dev"
  # Root-owned leftovers stay root's; the directories around them are the
  # developer's, as under $XDG_RUNTIME_DIR. Both are read by
  # prepare_mount_point_for_mount (ah_run_as_real_user).
  # shellcheck disable=SC2034
  REAL_UID=65534
  # shellcheck disable=SC2034
  REAL_GID=65534
  # 65534 is nobody; keep the case to hosts that know it.
  if getent passwd 65534 >/dev/null 2>&1; then
    prepare_mount_point_for_mount "$parent/agentharborfs-dev" >>"$LOG_FILE" 2>&1 ||
      fail "refused to set aside a mount point holding root-owned leftovers"
    [ "$(stat -c %u "$parent/agentharborfs-dev")" = 65534 ] ||
      fail "the recreated mount point is owned by uid $(stat -c %u "$parent/agentharborfs-dev"), not the developer's"
    [ -f "$(echo "$parent"/agentharborfs-dev.stale.*)/root-owned-file" ] ||
      fail "the root-owned leftovers were not set aside"
    echo "case 3 ok" >>"$LOG_FILE"
  else
    echo "case 3 skipped: no passwd entry for uid 65534" >>"$LOG_FILE"
  fi
else
  echo "case 3 skipped: needs root and setpriv" >>"$LOG_FILE"
fi

# ── 4. the mount root's owner, through the open directory only ───────────────
if [ "$(id -u)" = "0" ]; then
  chmod 0755 "$TMP_ROOT"
  victim_dir="$TMP_ROOT/root-owned-dir"
  plain_dir="$TMP_ROOT/plain-mount-point"
  dev_parent="$TMP_ROOT/dev-run-4"
  mkdir -p "$victim_dir" "$plain_dir" "$dev_parent"
  ln -s "$victim_dir" "$dev_parent/agentharborfs-dev"
  chown -h 65534:65534 "$dev_parent" "$dev_parent/agentharborfs-dev"
  if ah_chown_fuse_mount_root "$dev_parent/agentharborfs-dev" 65534 65534 >>"$LOG_FILE" 2>&1; then
    fail "case 4: accepted a mount point that is a symlink to a root-owned directory"
  fi
  [ "$(stat -c %u "$victim_dir")" = 0 ] ||
    fail "case 4: root gave $victim_dir, named by the developer's symlink, to uid $(stat -c %u "$victim_dir")"
  if ah_chown_fuse_mount_root "$plain_dir" 65534 65534 >>"$LOG_FILE" 2>&1; then
    fail "case 4: accepted a directory that is not a FUSE mount root"
  fi
  [ "$(stat -c %u "$plain_dir")" = 0 ] || fail "case 4: root changed the owner of the plain directory $plain_dir"
  echo "case 4 ok" >>"$LOG_FILE"
else
  echo "case 4 skipped: needs root" >>"$LOG_FILE"
fi

# ── 5. a FIFO at the mount point ────────────────────────────────────────────
mkfifo "$TMP_ROOT/fifo-mount-point"
set +e
# shellcheck disable=SC2016 # expanded by that bash
timeout 10 bash -c 'source "$1/scripts/lib/stale-mount-point.sh" && ah_chown_fuse_mount_root "$2" 65534 65534' \
  bash "$REPO_ROOT" "$TMP_ROOT/fifo-mount-point" >>"$LOG_FILE" 2>&1
fifo_rc=$?
set -e
[ "$fifo_rc" -ne 124 ] || fail "case 5: ah_chown_fuse_mount_root blocked on a FIFO at the mount point"
[ "$fifo_rc" -ne 0 ] || fail "case 5: ah_chown_fuse_mount_root accepted a FIFO as the mount point"
echo "case 5 ok" >>"$LOG_FILE"

# ── 6. the mount root's owner when the path changes after the checks ────────
BINDFS="${AH_TEST_BINDFS:-$(command -v bindfs || true)}"
race="$TMP_ROOT/race"
race_src="$race/src"
race_mp="$race/run/agentharborfs-dev"
race_victim="$race/root-owned-dir"
race_skip=""
if [ "$(id -u)" != "0" ]; then
  race_skip="needs root"
elif [ ! -c /dev/fuse ] || [ -z "$BINDFS" ]; then
  race_skip="needs /dev/fuse and bindfs (on PATH, or named by AH_TEST_BINDFS)"
else
  mkdir -p "$race_src" "$race_mp" "$race_victim" "$race/hook"
  # A fresh tmpfs's root is inode 1 (per-superblock inode numbers, Linux
  # 5.9 and later), and bindfs reports the source's inode numbers: its mount
  # root then passes the FUSE_ROOT_ID check, as the FUSE host's does.
  if ! mount -t tmpfs -o size=1m,mode=0755 ah-test-race "$race_src" >>"$LOG_FILE" 2>&1; then
    race_skip="cannot mount a tmpfs"
  else
    RACE_MOUNTS+=("$race_src")
    "$BINDFS" -f -o subtype=agentharborfs "$race_src" "$race_mp" >>"$LOG_FILE" 2>&1 &
    BINDFS_PID=$!
    RACE_MOUNTS+=("$race_mp")
    for _ in $(seq 100); do
      grep -Fq " $race_mp " /proc/self/mountinfo && break
      sleep 0.05
    done
    race_seen="$(stat -f -c %t "$race_mp" 2>/dev/null):$(stat -c %i "$race_mp" 2>/dev/null)"
    if ! grep -F " $race_mp " /proc/self/mountinfo | grep -Fq ' - fuse.agentharborfs '; then
      race_skip="bindfs did not mount $race_mp as fuse.agentharborfs"
    elif [ "$race_seen" != 65735546:1 ]; then
      race_skip="the bindfs mount root is not a FUSE root at inode 1 (magic:inode $race_seen)"
    fi
  fi
fi
if [ -n "$race_skip" ]; then
  echo "case 6 skipped: $race_skip" >>"$LOG_FILE"
else
  # Nothing swapped: the owner goes to the mount root (bindfs passes the
  # chown on to the tmpfs root).
  ah_chown_fuse_mount_root "$race_mp" 65534 65534 >>"$LOG_FILE" 2>&1 ||
    fail "case 6: refused the AgentHarborFS mount root at $race_mp"
  [ "$(stat -c %u "$race_src")" = 65534 ] ||
    fail "case 6: the mount root is owned by uid $(stat -c %u "$race_src"), not 65534"
  chown 0:0 "$race_src"
  # The hook: between the checks and the chown, the mount point becomes a
  # symlink to a root-owned directory, as a developer's process could make it.
  {
    echo '#!/bin/sh'
    printf 'umount -l %q && rmdir %q && ln -s %q %q && : >%q\n' \
      "$race_mp" "$race_mp" "$race_victim" "$race_mp" "$race/swapped"
    printf 'exec %q "$@"\n' "$(command -v chown)"
  } >"$race/hook/chown"
  chmod 0755 "$race/hook/chown"
  race_rc=0
  PATH="$race/hook:$PATH" ah_chown_fuse_mount_root "$race_mp" 65534 65534 >>"$LOG_FILE" 2>&1 || race_rc=$?
  echo "case 6: ah_chown_fuse_mount_root returned $race_rc across the swap" >>"$LOG_FILE"
  [ -e "$race/swapped" ] && [ -L "$race_mp" ] ||
    fail "case 6: the hook did not replace the mount point with a symlink (the swap was not exercised)"
  [ "$(stat -c %u "$race_victim")" = 0 ] ||
    fail "case 6: root gave $race_victim, swapped in for the mount point after the checks, to uid $(stat -c %u "$race_victim")"
  [ "$(stat -c %u "$race_src")" = 65534 ] ||
    fail "case 6: the owner did not go to the mount root the checks passed (uid $(stat -c %u "$race_src"))"
  undo_race_mounts
  echo "case 6 ok" >>"$LOG_FILE"
fi

if [ -s "$TMP_ROOT/sudo.log" ]; then
  fail "escalated: $(cat "$TMP_ROOT/sudo.log")"
fi
echo PASS >>"$LOG_FILE"
