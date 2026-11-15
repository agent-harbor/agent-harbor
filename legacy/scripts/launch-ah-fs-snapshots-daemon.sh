#!/usr/bin/env bash
# Copyright 2025 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd "$SCRIPT_DIR/../.." && pwd)"

source "$REPO_ROOT/scripts/lib/suid-wrappers-path.sh"
source "$REPO_ROOT/scripts/lib/recorded-daemon-process.sh"

SOCKET_PATH="/tmp/agent-harbor/ah-fs-snapshots-daemon"
# The launched daemon's PID and start time; legacy/scripts/stop-ah-fs-
# snapshots-daemon.sh stops only that process. Kept in this checkout, since
# the socket path is host-wide but the launch is this checkout's.
DAEMON_RECORD="$REPO_ROOT/tmp/legacy-ah-fs-snapshots-daemon.pid"
LAUNCH_PID_FILE="$REPO_ROOT/tmp/legacy-ah-fs-snapshots-daemon.launch-pid"

if [ -e "$SOCKET_PATH" ]; then
  # Check if socket is actually accepting connections by trying to connect
  if ruby -e "require 'socket'; UNIXSocket.open('$SOCKET_PATH').close" 2>/dev/null; then
    echo "AH filesystem snapshots daemon is already running (socket exists: $SOCKET_PATH)"
    exit 1
  else
    echo "Warning: Found stale socket file, cleaning up..."
    sudo rm -f "$SOCKET_PATH"
  fi
fi

echo "Starting AH filesystem snapshots daemon with sudo..."
echo "The daemon will run in the background and handle privileged filesystem snapshot operations."
echo "Stop it with: just legacy-stop-ah-fs-snapshots-daemon"

if previous="$(ahfsd_live_record "$DAEMON_RECORD")" && [ -n "$previous" ]; then
  echo "The daemon launched earlier (PID ${previous%% *}) is still running; stop it first with: just legacy-stop-ah-fs-snapshots-daemon"
  exit 1
fi
mkdir -p "$REPO_ROOT/tmp"
rm -f -- "$DAEMON_RECORD"
sudo rm -f -- "$LAUNCH_PID_FILE"

# `sudo -b` does not report the PID it started: the launched shell writes its
# own PID and execs the daemon, so that PID is the daemon's.
# shellcheck disable=SC2016 # $$ and $@ are expanded by the inner shell.
sudo -b /bin/sh -c 'echo "$$" >"$0"; exec "$@"' "$LAUNCH_PID_FILE" \
  "$REPO_ROOT/bin/ah-fs-snapshots-daemon"

pid=""
for _ in {1..50}; do
  pid="$(ahfsd_read_file "$LAUNCH_PID_FILE" | head -1)"
  case "$pid" in
  '' | *[!0-9]*) pid="" ;;
  *) break ;;
  esac
  sleep 0.1
done
sudo rm -f -- "$LAUNCH_PID_FILE"
if [ -n "$pid" ] && ahfsd_record_pid "$DAEMON_RECORD" "$pid"; then
  echo "Daemon PID: $pid (recorded in $DAEMON_RECORD)"
else
  echo "WARNING: could not record the daemon's PID; the stop script will refuse to stop it." >&2
fi
