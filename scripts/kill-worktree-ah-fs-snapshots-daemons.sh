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
# A pattern anchored on this worktree's paths (`pkill -f "--socket-path
# <socket>"`) replaced it, but still killed by pattern: anything whose command
# line held the string, launched by whoever. Now only recorded processes are
# killed, and only while each PID still names the process that was recorded
# (same start time; see scripts/lib/recorded-daemon-process.sh):
#
#   <records>.launched  the daemon start-ah-fs-snapshots-daemon.sh launched,
#                       if the stop script failed to stop it;
#   <records>.children  its descendants (FUSE host, interpose daemon), which
#                       stop-ah-fs-snapshots-daemon.sh records before it
#                       signals the daemon;
#
# <records> being $SOCKET_PATH, or root's state directory for a daemon the
# root-owned copies launched (scripts/lib/recorded-daemon-process.sh,
# ahfsd_record_base).
#
# A daemon or FUSE host for this worktree that no record accounts for is
# reported, not killed, and the script exits 1 so the clean restart stops
# before it recreates the filesystems under a process it does not own.

set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd "$SCRIPT_DIR/.." && pwd)"
TARGET_ROOT="${CARGO_TARGET_DIR:-$REPO_ROOT/target}"

# Prefer NixOS's setuid sudo wrapper over the plain store copy.
source "$SCRIPT_DIR/lib/suid-wrappers-path.sh"
source "$SCRIPT_DIR/test-filesystems-config.sh"
source "$SCRIPT_DIR/lib/recorded-daemon-process.sh"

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

# The records sit next to the socket, or, for a daemon root launched through
# the root-owned copies the agent-iteration sudoers drop-in names, in root's
# state directory (ahfsd_record_base).
if ! RECORD_BASE="$(ahfsd_record_base "$SOCKET_PATH" find)"; then
  echo "ERROR: no root-owned directory for the daemon's launch records; nothing swept." >&2
  exit 1
fi
DAEMON_RECORD="$RECORD_BASE.launched"
CHILDREN_RECORD="$RECORD_BASE.children"

# The daemon itself, if the stop script left it running. Its descendants join
# the children record first, so they are reaped with it.
swept=0
recorded="$(ahfsd_live_record "$DAEMON_RECORD")"
if [ -n "$recorded" ]; then
  read -r daemon_pid daemon_started <<<"$recorded"
  {
    ahfsd_read_file "$CHILDREN_RECORD"
    ahfsd_descendants "$daemon_pid"
  } | ahfsd_write_file "$CHILDREN_RECORD" || true
  echo "Killing the recorded daemon for this worktree (PID $daemon_pid)"
  ahfsd_ensure_sudo_for "$daemon_pid" || true
  ahfsd_signal KILL "$daemon_pid" "$daemon_started" || true
  if ahfsd_wait_gone "$daemon_pid" "$daemon_started" 20; then
    ahfsd_remove_file "$DAEMON_RECORD"
  else
    # Keep the record: it is what lets a rerun reach this process.
    echo "ERROR: recorded daemon PID $daemon_pid is still running; its record is kept in $DAEMON_RECORD" >&2
    exit 1
  fi
  swept=1
else
  ahfsd_remove_file "$DAEMON_RECORD"
fi

if [ -n "$(ahfsd_read_file "$CHILDREN_RECORD")" ]; then
  echo "Killing leftover recorded child processes of this worktree's daemon:"
  rc=0
  ahfsd_kill_recorded_list "$CHILDREN_RECORD" || rc=$?
  case "$rc" in
  0) swept=1 ;;
  1) echo "  (none still running)" ;;
  *)
    echo "ERROR: recorded processes survived SIGKILL; they stay in $CHILDREN_RECORD" >&2
    exit 1
    ;;
  esac
fi
ahfsd_remove_file "$CHILDREN_RECORD"

# Anything still running for this worktree was not started by a recorded
# launch. `--socket-path <path> ` and `<runtime dir>/` are exact per-worktree
# strings (neither is a prefix of another worktree's, including the no-suffix
# production spelling); argv[0] is confirmed too, so a shell or editor that
# merely mentions the path is not reported.
unrecorded="$(
  ahfsd_find_unrecorded "--socket-path $SOCKET_PATH " "ah-fs-snapshots-daemon"
  ahfsd_find_unrecorded "$FUSE_RUNTIME_DIR/" "agentharborfs-fuse-host agentharborfs-daemon ah-fs-snapshots-daemon"
)"
if [ -n "$unrecorded" ]; then
  {
    echo "ERROR: daemon processes for this worktree are running that no record accounts for:"
    printf '%s\n' "$unrecorded" | sort -u | sed 's/^/  pid /'
    echo "Refusing to kill them: this script kills only processes a recorded launch"
    echo "started, never by name or pattern. If they are yours, stop them yourself"
    echo "(e.g. sudo kill <pid>) and rerun."
  } >&2
  exit 1
fi

if [ "$swept" -eq 0 ]; then
  echo "No leftover daemon processes for this worktree."
fi
