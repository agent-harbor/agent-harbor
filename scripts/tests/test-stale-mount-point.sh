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
#
# Restore the old per-entry `mkdir -p "$backup"` / `mv "$entry" "$backup/"`
# and case 1 fails. Linux only; everything happens in a temporary directory.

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
trap 'rm -rf "$TMP_ROOT"' EXIT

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
  # developer's, as under $XDG_RUNTIME_DIR.
  REAL_UID=65534
  REAL_GID=65534
  # setpriv --init-groups needs a passwd entry; 65534 is nobody.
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

if [ -s "$TMP_ROOT/sudo.log" ]; then
  fail "escalated: $(cat "$TMP_ROOT/sudo.log")"
fi
echo PASS >>"$LOG_FILE"
