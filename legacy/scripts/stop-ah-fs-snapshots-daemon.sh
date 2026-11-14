#!/usr/bin/env bash
# Copyright 2025 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# Stop the legacy AH filesystem snapshots daemon that
# legacy/scripts/launch-ah-fs-snapshots-daemon.sh launched from this checkout.
#
# Only the recorded PID is signalled, and only while it still names the
# process that was recorded (same start time). This used to be
# `sudo pkill -f "ah-fs-snapshots-daemon"`, which also killed every other
# worktree's daemon, the current one included, and anything whose command line
# merely mentioned the name. A daemon answering on the socket that no record
# accounts for is reported and left running.

set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd "$SCRIPT_DIR/../.." && pwd)"

source "$REPO_ROOT/scripts/lib/suid-wrappers-path.sh"
source "$REPO_ROOT/scripts/lib/recorded-daemon-process.sh"

SOCKET_PATH="/tmp/agent-harbor/ah-fs-snapshots-daemon"
# Kept in this checkout: the socket path is host-wide, the launch is not.
DAEMON_RECORD="$REPO_ROOT/tmp/legacy-ah-fs-snapshots-daemon.pid"

recorded="$(ahfsd_live_record "$DAEMON_RECORD")"

if [ -z "$recorded" ]; then
  rm -f -- "$DAEMON_RECORD"
  if [ ! -e "$SOCKET_PATH" ]; then
    echo "AH filesystem snapshots daemon is not running (socket not found: $SOCKET_PATH)"
    exit 1
  fi
  echo "ERROR: $SOCKET_PATH exists, but no daemon launched from this checkout is recorded" >&2
  echo "       in $DAEMON_RECORD. Refusing to stop a daemon found by name or socket;" >&2
  echo "       if it is yours, stop it yourself (sudo kill -INT <pid>)." >&2
  exit 1
fi

read -r pid started <<<"$recorded"
echo "Stopping AH filesystem snapshots daemon (PID $pid)..."

# The daemon runs as root; get sudo credentials (prompting if needed) before
# signalling it, as the `sudo pkill` this replaced did.
ahfsd_ensure_sudo_for "$pid" || {
  echo "ERROR: sudo authentication failed; daemon PID $pid left running" >&2
  exit 1
}

# SIGINT lets the daemon clean up gracefully; SIGKILL after 5 s.
ahfsd_signal INT "$pid" "$started" || true
graceful=1
if ! ahfsd_wait_gone "$pid" "$started" 50; then
  graceful=0
  echo "Warning: Daemon didn't shut down gracefully, force killing..."
  ahfsd_signal KILL "$pid" "$started" || true
  ahfsd_wait_gone "$pid" "$started" 20 || {
    echo "ERROR: daemon PID $pid is still running after SIGKILL" >&2
    exit 1
  }
fi
rm -f -- "$DAEMON_RECORD"

if [ -e "$SOCKET_PATH" ]; then
  echo "Warning: Socket still exists, manually cleaning up..."
  sudo rm -f "$SOCKET_PATH"
fi

if [ "$graceful" = "1" ]; then
  echo "AH filesystem snapshots daemon stopped successfully"
else
  echo "AH filesystem snapshots daemon forcefully stopped"
fi
