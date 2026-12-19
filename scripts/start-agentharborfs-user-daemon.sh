#!/usr/bin/env bash
# Copyright 2025 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

# Start an AgentHarborFS snapshots daemon and FUSE mount in user space (no sudo).
# The daemon, socket, runtime, logs, and mountpoint are isolated to a
# per-run session directory so this helper will not clash with an existing
# privileged daemon. It builds the needed binaries when they are missing.

set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "$0")" && pwd)"
REPO_ROOT="$(cd "$SCRIPT_DIR/.." && pwd)"
TARGET_ROOT="${CARGO_TARGET_DIR:-$REPO_ROOT/target}"

# Session-scoped paths (overridable for CI/debugging)
SESSION_DIR="${AGENTHARBORFS_USER_SESSION_DIR:-$REPO_ROOT/logs/agentharborfs-user-$(date +%Y%m%d-%H%M%S)}"
SOCKET_PATH="${AGENTHARBORFS_USER_SOCKET:-$SESSION_DIR/agentharborfs.sock}"
RUNTIME_DIR="${AGENTHARBORFS_FUSE_RUNTIME_DIR:-$SESSION_DIR/runtime}"
# The daemon serves a mount point only strictly beneath the caller's per-user
# root `<base>/<uid>/`, which it makes; this session's daemon gets a base of
# its own. The mount point defaults to `<per-user root>/mnt`, asked of the
# daemon once it is up; an explicit AGENTHARBORFS_USER_MOUNT is used verbatim
# (the daemon refuses it unless it lies beneath the per-user root).
USER_ROOT_BASE="${AGENTHARBORFSD_USER_ROOT:-$SESSION_DIR/roots}"
MOUNT_POINT="${AGENTHARBORFS_USER_MOUNT:-}"
LOG_DIR="${AGENTHARBORFS_USER_LOG_DIR:-$SESSION_DIR}"

DAEMON_BIN="${AGENTHARBORFS_DAEMON_BIN:-$TARGET_ROOT/debug/ah-fs-snapshots-daemon}"
CTL_BIN="${AGENTHARBORFS_DAEMONCTL_BIN:-$TARGET_ROOT/debug/ah-fs-snapshots-daemonctl}"
HOST_BIN="${AGENTHARBORFS_FUSE_HOST_BIN:-$TARGET_ROOT/debug/agentharborfs-fuse-host}"

BACKSTORE="${AGENTHARBORFS_FUSE_BACKSTORE:-in-memory}"
AUTO_UNMOUNT="${AGENTHARBORFS_FUSE_AUTO_UNMOUNT:-1}"
MATERIALIZATION="${AGENTHARBORFS_FUSE_MATERIALIZATION:-lazy}"
RUST_LOG_LEVEL="${RUST_LOG:-info,agentharborfs_fuse_host=info,agentharborfs::fuse=info}"

mkdir -p "$SESSION_DIR" "$RUNTIME_DIR" "$USER_ROOT_BASE" "$LOG_DIR" "$(dirname "$SOCKET_PATH")"
# The base must be the daemon user's and written by no one else.
chmod 0755 "$USER_ROOT_BASE"
if [ -n "$MOUNT_POINT" ]; then
  mkdir -p "$MOUNT_POINT"
fi

# Build binaries on demand (debug profile keeps turnaround fast for tests)
if [ ! -x "$DAEMON_BIN" ] || [ ! -x "$CTL_BIN" ]; then
  echo "Building ah-fs-snapshots-daemon (daemon + ctl)..."
  cargo build --package ah-fs-snapshots-daemon --bins
fi

echo "Building agentharborfs-fuse-host (debug, fuse feature)..."
cargo build --package agentharborfs-fuse-host --no-default-features --features fuse

# Remove stale socket if present
if [ -e "$SOCKET_PATH" ]; then
  echo "Removing stale socket at $SOCKET_PATH"
  rm -f "$SOCKET_PATH"
fi

DAEMON_LOG="$LOG_DIR/ah-fs-snapshots-daemon.log"
DAEMON_STDOUT="$LOG_DIR/ah-fs-snapshots-daemon.stdout"

echo "Starting user-mode ah-fs-snapshots-daemon (socket: $SOCKET_PATH)"
AGENTHARBORFS_FUSE_RUNTIME_DIR="$RUNTIME_DIR" \
  AGENTHARBORFSD_USER_ROOT="$USER_ROOT_BASE" \
  AGENTHARBORFS_FUSE_HOST_BIN="$HOST_BIN" \
  RUST_LOG="$RUST_LOG_LEVEL" \
  "$DAEMON_BIN" --socket-path "$SOCKET_PATH" --log-dir "$LOG_DIR" --log-level debug \
  >"$DAEMON_STDOUT" 2>&1 &
DAEMON_PID=$!

echo "Waiting for daemon socket..."
for _ in {1..40}; do
  if [ -S "$SOCKET_PATH" ]; then
    break
  fi
  sleep 0.25
done

if [ ! -S "$SOCKET_PATH" ]; then
  echo "Daemon failed to create socket at $SOCKET_PATH (see $DAEMON_STDOUT)"
  exit 1
fi

if [ -z "$MOUNT_POINT" ]; then
  USER_ROOT="$("$CTL_BIN" --socket-path "$SOCKET_PATH" print-user-root)"
  MOUNT_POINT="$USER_ROOT/mnt"
fi

MOUNT_LOG="$LOG_DIR/agentharborfs-mount.log"
MOUNT_ARGS=("--socket-path" "$SOCKET_PATH" fuse mount "--mount-point" "$MOUNT_POINT" "--backstore" "$BACKSTORE" "--materialization" "$MATERIALIZATION" "--mount-timeout-ms" "20000")
if [ "$AUTO_UNMOUNT" = "1" ]; then
  MOUNT_ARGS+=("--auto-unmount")
fi

echo "Requesting user-mode FUSE mount at $MOUNT_POINT"
AGENTHARBORFS_FUSE_RUNTIME_DIR="$RUNTIME_DIR" \
  AGENTHARBORFS_FUSE_HOST_BIN="$HOST_BIN" \
  "$CTL_BIN" "${MOUNT_ARGS[@]}" >"$MOUNT_LOG" 2>&1

CONTROL_PATH="$MOUNT_POINT/.agentharborfs/control"
for _ in {1..60}; do
  if [ -e "$CONTROL_PATH" ]; then
    break
  fi
  sleep 0.25
done

if [ ! -e "$CONTROL_PATH" ]; then
  echo "Mount did not become ready (missing $CONTROL_PATH). See $MOUNT_LOG"
  kill "$DAEMON_PID" >/dev/null 2>&1 || true
  exit 1
fi

# Persist session metadata for tooling/teardown
cat >"$SESSION_DIR/metadata.json" <<EOF
{
  "socket_path": "${SOCKET_PATH}",
  "runtime_dir": "${RUNTIME_DIR}",
  "mount_point": "${MOUNT_POINT}",
  "user_root_base": "${USER_ROOT_BASE}",
  "log_dir": "${LOG_DIR}",
  "daemon_pid": ${DAEMON_PID},
  "daemon_log": "${DAEMON_LOG}",
  "mount_log": "${MOUNT_LOG}",
  "host_bin": "${HOST_BIN}",
  "daemon_bin": "${DAEMON_BIN}"
}
EOF

ln -sfn "$SESSION_DIR" "$REPO_ROOT/logs/agentharborfs-user-latest"

echo "User-mode AgentHarborFS daemon running (pid=$DAEMON_PID) with mount at $MOUNT_POINT"
echo "Metadata: $SESSION_DIR/metadata.json"
