#!/usr/bin/env bash
# Copyright 2025 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# Start the AgentFS snapshots daemon. Requires sudo for the daemon process and mount.

set -euo pipefail

OS_NAME="$(uname -s)"

# Runtime directories (avoid /tmp to prevent sandbox clashes)
if [ "$OS_NAME" = "Darwin" ]; then
  RUNTIME_BASE="${XDG_RUNTIME_DIR:-$HOME/Library/Caches/agent-harbor/run}"
else
  RUNTIME_BASE="${XDG_RUNTIME_DIR:-/run/user/$(id -u)}"
fi

is_mount_point_mounted() {
  local mount_point="$1"
  grep -Fq " $mount_point " /proc/self/mountinfo 2>/dev/null
}

prepare_mount_point_for_mount() {
  local mount_point="$1"

  if is_mount_point_mounted "$mount_point"; then
    echo "Detected existing mount at $mount_point; attempting to unmount stale mount..."
    sudo fusermount -u "$mount_point" >/dev/null 2>&1 || sudo umount "$mount_point" >/dev/null 2>&1 || true
  fi

  if is_mount_point_mounted "$mount_point"; then
    echo "Mount point $mount_point is already mounted and could not be unmounted"
    return 1
  fi

  if [ -d "$mount_point" ] && find "$mount_point" -mindepth 1 -maxdepth 1 -print -quit | grep -q .; then
    local backup="${mount_point}.stale.$(date +%Y%m%d-%H%M%S)"
    echo "Mount point $mount_point is non-empty; moving existing contents to $backup"
    mkdir -p "$backup"
    while IFS= read -r -d '' entry; do
      if ! mv "$entry" "$backup/" 2>/dev/null; then
        sudo mv "$entry" "$backup/"
      fi
    done < <(find "$mount_point" -mindepth 1 -maxdepth 1 -print0)
  fi

  return 0
}

SOCKET_DIR="$RUNTIME_BASE/agentfsd"
SOCKET_PATH="$SOCKET_DIR/ah-fs-snapshots-daemon"
SCRIPT_DIR="$(cd "$(dirname "$0")" && pwd)"
REPO_ROOT="$(cd "$SCRIPT_DIR/.." && pwd)"
DAEMON_BIN="$REPO_ROOT/target/release/ah-fs-snapshots-daemon"
CLI_BIN="$REPO_ROOT/target/release/ah-fs-snapshots-daemonctl"
HOST_BIN="${AGENTFS_FUSE_HOST_BIN:-$REPO_ROOT/target/release/agentfs-fuse-host}"
INTERPOSE_DAEMON_BIN="${AGENTFS_INTERPOSE_DAEMON_BIN:-$REPO_ROOT/target/release/agentfs-daemon}"
if [ "$OS_NAME" = "Darwin" ]; then
  LOG_DIR="$HOME/Library/Logs/agent-harbor"
else
  LOG_DIR="${XDG_STATE_HOME:-$HOME/.local/state}/agent-harbor"
fi
RUNTIME_INTERPOSE_DIR="${AGENTFS_INTERPOSE_RUNTIME_DIR:-$RUNTIME_BASE/agentfs-interpose}"

# Ensure runtime dir exists and is private
mkdir -p "$SOCKET_DIR"
chmod 700 "$SOCKET_DIR" || true
mkdir -p "$LOG_DIR"

# Clear previous daemon/interpose logs (they may be root-owned)
echo "Clearing previous AgentFS daemon logs in $LOG_DIR ..."
for log_name in ah-fs-snapshots-daemon.log agentfs-daemon.log agentfs-trampoline.log; do
  sudo rm -f "$LOG_DIR/$log_name" 2>/dev/null || true
done

# Ensure sudo available; prompt if needed (interactive)
if ! sudo -n true >/dev/null 2>&1; then
  echo "sudo authentication required to start the AgentFS snapshots daemon..."
  if ! sudo -v; then
    echo "sudo auth failed; cannot start daemon"
    exit 1
  fi
fi

# If socket exists and responds, refuse to start a second instance
if [ -e "$SOCKET_PATH" ]; then
  if ruby -e "require 'socket'; UNIXSocket.open('$SOCKET_PATH').close" 2>/dev/null; then
    echo "AH filesystem snapshots daemon is already running (socket exists: $SOCKET_PATH)"
    exit 1
  else
    echo "Warning: found stale socket, removing..."
    sudo rm -f "$SOCKET_PATH"
  fi
fi

echo "Building ah-fs-snapshots-daemon (daemon + ctl), agentfs-daemon, and agentfs-fuse-host (release)..."
cargo build --release --package ah-fs-snapshots-daemon --bins
cargo build --release --package agentfs-daemon
cargo build --release --package agentfs-fuse-host --features fuse

echo "Launching AH filesystem snapshots daemon with sudo (debug logging to file)..."
echo "Stop it with: just stop-ah-fs-snapshots-daemon"
echo "Logs: $LOG_DIR/ah-fs-snapshots-daemon.log (platform-default if dir missing)"
sudo -b \
  AGENTFS_FUSE_HOST_BIN="$HOST_BIN" \
  AGENTFS_INTERPOSE_DAEMON_BIN="$INTERPOSE_DAEMON_BIN" \
  AGENTFS_INTERPOSE_RUNTIME_DIR="$RUNTIME_INTERPOSE_DIR" \
  AGENTFS_FUSE_SOCKET_PATH="$SOCKET_PATH" \
  "$DAEMON_BIN" --socket-path "$SOCKET_PATH" --log-level debug --log-dir "$LOG_DIR"

echo -n "Waiting for daemon socket $SOCKET_PATH ..."
for _ in {1..30}; do
  if [ -e "$SOCKET_PATH" ]; then
    echo " ready"
    break
  fi
  sleep 1
done

if [ ! -e "$SOCKET_PATH" ]; then
  echo
  echo "Timed out waiting for daemon socket; check sudo/logs"
  exit 1
fi

# Platform detection - choose mount mode (FUSE on Linux, interpose on macOS)
if [ "$OS_NAME" = "Linux" ]; then
  AUTOMOUNT="${AGENTFS_FUSE_AUTOMOUNT:-1}"
else
  AUTOMOUNT="${AGENTFS_FUSE_AUTOMOUNT:-1}"
fi

# Default mount point uses XDG_RUNTIME_DIR to avoid /tmp conflicts
if [ -n "${AGENTFS_FUSE_MOUNT_POINT:-}" ]; then
  MOUNT_POINT="$AGENTFS_FUSE_MOUNT_POINT"
else
  MOUNT_POINT="$RUNTIME_BASE/agentfs"
fi

RUNTIME_INTERPOSE_DIR="${AGENTFS_INTERPOSE_RUNTIME_DIR:-$RUNTIME_BASE/agentfs-interpose}"

mkdir -p "$(dirname "$MOUNT_POINT")" "$RUNTIME_INTERPOSE_DIR"
# `allow_other` requires `user_allow_other` in `/etc/fuse.conf` on many Linux systems.
# Default to single-user mounts unless explicitly requested.
ALLOW_OTHER="${AGENTFS_FUSE_ALLOW_OTHER:-0}"
ALLOW_ROOT="${AGENTFS_FUSE_ALLOW_ROOT:-0}"
# Auto-unmount can also be restricted when mounting without `allow_other`/`allow_root`.
AUTO_UNMOUNT="${AGENTFS_FUSE_AUTO_UNMOUNT:-0}"
WRITEBACK="${AGENTFS_FUSE_WRITEBACK_CACHE:-0}"
BACKSTORE="${AGENTFS_FUSE_BACKSTORE:-in-memory}"
HOSTFS_ROOT="${AGENTFS_FUSE_HOSTFS_ROOT:-$REPO_ROOT/tmp/agentfs-hostfs}"
RAMDISK_MB="${AGENTFS_FUSE_RAMDISK_MB:-2048}"

if [ "$AUTOMOUNT" = "1" ]; then
  if [ "$OS_NAME" = "Linux" ]; then
    if ! prepare_mount_point_for_mount "$MOUNT_POINT"; then
      echo "Failed to prepare mount point $MOUNT_POINT for AgentFS FUSE"
      exit 1
    fi
    [ "$BACKSTORE" = "hostfs" ] && mkdir -p "$HOSTFS_ROOT"
    echo "Requesting AgentFS FUSE mount at $MOUNT_POINT via daemonctl (sudo)..."
    MOUNT_CMD=("$CLI_BIN" --socket-path "$SOCKET_PATH" fuse mount --mount-point "$MOUNT_POINT")
    [ "$ALLOW_OTHER" = "1" ] && MOUNT_CMD+=(--allow-other)
    [ "$ALLOW_ROOT" = "1" ] && MOUNT_CMD+=(--allow-root)
    [ "$AUTO_UNMOUNT" = "1" ] && MOUNT_CMD+=(--auto-unmount)
    [ "$WRITEBACK" = "1" ] && MOUNT_CMD+=(--writeback-cache)
    MOUNT_CMD+=(--backstore "$BACKSTORE")
    case "$BACKSTORE" in
    hostfs) MOUNT_CMD+=(--hostfs-root "$HOSTFS_ROOT") ;;
    ramdisk) MOUNT_CMD+=(--ramdisk-size-mb "$RAMDISK_MB") ;;
    esac
    if ! sudo "${MOUNT_CMD[@]}"; then
      echo "Daemon mount request failed; inspect the logs and rerun manually."
      exit 1
    fi

    # Only chown the mount point itself, not contents.
    # FUSE virtual directories (branches, .agentfs) don't support chown.
    echo "Ensuring $MOUNT_POINT is owned by $USER for test runs..."
    sudo chown "$USER":"$(id -gn)" "$MOUNT_POINT" 2>/dev/null || true
  else
    echo "Requesting AgentFS interpose mount via daemonctl..."
    MOUNT_CMD=("$CLI_BIN" --socket-path "$SOCKET_PATH" interpose mount --runtime-dir "$RUNTIME_INTERPOSE_DIR" --repo-root "${AGENTFS_REPO_ROOT:-$REPO_ROOT}")
    if ! sudo "${MOUNT_CMD[@]}"; then
      echo "Daemon interpose mount request failed; inspect the logs and rerun manually."
      exit 1
    fi
    # Ensure runtime dir and socket are accessible to the invoking user for CLI/tests
    sudo chown -R "$USER":"$(id -gn)" "$RUNTIME_INTERPOSE_DIR" || true
  fi
fi

if [ "$OS_NAME" = "Linux" ]; then
  echo "AH filesystem snapshots daemon is running. Use ah-fs-snapshots-daemonctl to manage FUSE mounts."
else
  echo "AH filesystem snapshots daemon is running. Use ah-fs-snapshots-daemonctl to manage interpose mounts."
fi
