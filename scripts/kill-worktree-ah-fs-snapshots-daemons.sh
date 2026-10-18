#!/usr/bin/env bash
# Copyright 2025 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# Kill daemon processes left over for THIS worktree, after the socket-based
# stop-ah-fs-snapshots-daemon.sh has had its turn and before the test
# filesystems are recreated.
#
# `clean-restart-ah-fs-snapshots-daemon` used to do this with
#
#   sudo killall agentharborfs-daemon
#   sudo killall ah-fs-snapshots-daemon
#
# which matches by binary name and is therefore host-wide. The snapshot daemon
# is per worktree, not per host (.agents/config.toml's
# [[branch.ensure-privileged-session-prerequisites]], and the worktree-isolated
# socket paths that stop-ah-fs-snapshots-daemon.sh goes to such lengths to
# honour), so on a host running one daemon per worktree the killall made a
# clean restart in one worktree tear down every sibling worktree's daemon.
# Restoring nine worktrees in sequence left exactly one daemon alive.
#
# Every pattern below is anchored on a path unique to this worktree, so a
# sibling worktree's daemon and FUSE host are left running.

set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd "$SCRIPT_DIR/.." && pwd)"
TARGET_ROOT="${CARGO_TARGET_DIR:-$REPO_ROOT/target}"

# Prefer NixOS's setuid sudo wrapper over the plain store copy.
source "$SCRIPT_DIR/lib/suid-wrappers-path.sh"
source "$SCRIPT_DIR/test-filesystems-config.sh"

CLI_BIN="$TARGET_ROOT/release/ah-fs-snapshots-daemonctl"

# Resolve this worktree's socket path exactly as the start/stop scripts do:
# AH_FS_SNAPSHOTS_DAEMON_SOCKET is deliberately ignored, because it may point
# at the system-wide socket-activated daemon, which these dev scripts must
# never touch.
if [ -x "$CLI_BIN" ]; then
  SOCKET_PATH="$(env -u AH_FS_SNAPSHOTS_DAEMON_SOCKET "$CLI_BIN" print-socket-path)"
else
  SOCKET_PATH="$(unset AH_FS_SNAPSHOTS_DAEMON_SOCKET && ah_get_daemon_socket_path)"
fi

if [ -z "$SOCKET_PATH" ]; then
  echo "Could not resolve this worktree's daemon socket path; nothing swept." >&2
  exit 0
fi

# The FUSE host is launched with `--config <runtime dir>/fs-config.json`, and
# that runtime directory sits next to the socket.
if [ -n "${AGENTHARBORFS_FUSE_RUNTIME_DIR:-}" ]; then
  FUSE_RUNTIME_DIR="$AGENTHARBORFS_FUSE_RUNTIME_DIR"
elif [ -x "$CLI_BIN" ]; then
  FUSE_RUNTIME_DIR="$("$CLI_BIN" print-fuse-runtime-dir)"
else
  FUSE_RUNTIME_DIR="$(dirname "$SOCKET_PATH")/fuse-runtime"
fi

# Full-command-line matches. `--socket-path <path>` and `<runtime dir>/` are
# both exact per-worktree strings; neither is a prefix of another worktree's,
# including the no-suffix production spelling.
PATTERNS=("--socket-path $SOCKET_PATH" "$FUSE_RUNTIME_DIR/")

swept=0
for pattern in "${PATTERNS[@]}"; do
  # The daemon runs as root (systemd-run --system), so signalling it needs
  # sudo. Nothing matching is the normal case: the stop script usually got
  # there first.
  if pids="$(pgrep -f -- "$pattern" 2>/dev/null)" && [ -n "$pids" ]; then
    echo "Killing leftover process(es) for this worktree matching: $pattern"
    printf '%s\n' "$pids" | sed 's/^/  pid /'
    sudo pkill -KILL -f -- "$pattern" 2>/dev/null || true
    swept=1
  fi
done

if [ "$swept" -eq 0 ]; then
  echo "No leftover daemon processes for this worktree."
fi
