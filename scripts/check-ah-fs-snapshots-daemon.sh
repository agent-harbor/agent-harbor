#!/usr/bin/env bash
# Copyright 2025 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

set -euo pipefail

# Select this checkout's test snapshots daemon (and the worktree-isolated state
# paths): a test selects it itself, the dev shell does not
# (specs/FS-Snapshots/FS-Snapshots-Overview.md § "Development Mode").
export AH_DEV_MODE=1

OS_NAME="$(uname -s)"

REPO_ROOT="$(cd "$(dirname "$0")/.." && pwd)"
TARGET_ROOT="${CARGO_TARGET_DIR:-$REPO_ROOT/target}"
CLI_BIN="$TARGET_ROOT/release/ah-fs-snapshots-daemonctl"
MODE="${AGENTHARBORFS_CHECK_MODE:-}"

if [ -z "$MODE" ]; then
  if [ "$(uname -s)" = "Darwin" ]; then
    MODE="interpose"
  else
    MODE="fuse"
  fi
fi

if [ ! -x "$CLI_BIN" ]; then
  echo "Error: $CLI_BIN not found. Build it with 'cargo build --release --package ah-fs-snapshots-daemon --bins'"
  exit 1
fi

# Compute the worktree-specific socket path.
# IMPORTANT: We deliberately ignore AH_FS_SNAPSHOTS_DAEMON_SOCKET here because
# that env var may point to the system-wide (systemd socket-activated) daemon.
# These dev scripts must only target the worktree-specific dev daemon.
SOCKET_PATH="$(env -u AH_FS_SNAPSHOTS_DAEMON_SOCKET "$CLI_BIN" print-socket-path)"

# Print the centralized log directory so developers know where to look
LOG_DIR="$(env -u AH_FS_SNAPSHOTS_LOG_DIR "$CLI_BIN" print-log-dir)"
echo "Log dir: $LOG_DIR"

# Check if daemon is responding
if ! "$CLI_BIN" --socket-path "$SOCKET_PATH" ping 2>/dev/null; then
  echo "AH filesystem snapshots daemon is not running (socket: $SOCKET_PATH)"
  exit 1
fi

# Get status using daemonctl
case "$MODE" in
fuse)
  STATUS_JSON="$($CLI_BIN --socket-path "$SOCKET_PATH" fuse status --json --allow-not-ready)"
  ;;
interpose)
  STATUS_JSON="$($CLI_BIN --socket-path "$SOCKET_PATH" interpose status --json --allow-not-ready)"
  ;;
*)
  echo "Unknown AGENTHARBORFS_CHECK_MODE '$MODE'"
  exit 1
  ;;
esac

if [ -z "$STATUS_JSON" ]; then
  echo "Error: cli returned empty status payload"
  exit 1
fi

STATUS_JSON_PAYLOAD="$STATUS_JSON" STATUS_MODE="$MODE" python3 - <<'PY'
import json, os, sys
payload = os.environ["STATUS_JSON_PAYLOAD"]
mode = os.environ["STATUS_MODE"]
data = json.loads(payload)
print(f"AH filesystem snapshots daemon status ({mode}):")
print(f"  state      : {data['state']}")
print(f"  pid        : {data['pid']}")
print(f"  log_path   : {data['log_path']}")
print(f"  runtime_dir: {data['runtime_dir']}")

if mode == "fuse":
    print(f"  mount_point: {data['mount_point']}")
    print(f"  backstore  : {data['backstore']}")
elif mode == "interpose":
    print(f"  socket_path: {data['socket_path']}")
    print(f"  repo_root  : {data['repo_root']}")

if data.get('last_error'):
    print(f"  last_error : {data['last_error']}")

if data['state'] != 'running':
    print("Daemon is not running the requested AgentHarborFS service (state mismatch)")
    sys.exit(1)
PY
