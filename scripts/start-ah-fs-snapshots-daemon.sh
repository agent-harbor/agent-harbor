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

SCRIPT_DIR="$(cd "$(dirname "$0")" && pwd)"
REPO_ROOT="$(cd "$SCRIPT_DIR/.." && pwd)"

# Restore terminal settings in case a previous daemon corrupted them.
# Background daemons can leave the terminal in a bad state (e.g., onlcr disabled)
# which causes newlines to not return the cursor to column 0.
stty sane 2>/dev/null || true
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

# Ensure sudo available; prompt if needed (interactive)
if ! sudo -n true >/dev/null 2>&1; then
  echo "sudo authentication required to start the AgentFS snapshots daemon..."
  if ! sudo -v; then
    echo "sudo auth failed; cannot start daemon"
    exit 1
  fi
fi

# Build before anything else (need the binaries)
echo "Building ah-fs-snapshots-daemon (daemon + ctl), agentfs-daemon, and agentfs-fuse-host (release)..."
cargo build --release --package ah-fs-snapshots-daemon --bins
cargo build --release --package agentfs-daemon
cargo build --release --package agentfs-fuse-host --features fuse

# Worktree isolation: compute the socket path BEFORE running sudo.
# The daemon runs as root and can't detect the git worktree properly,
# so we use daemonctl (running as the user) to compute the correct path.
#
# When AH_FS_SNAPSHOTS_DAEMON_SOCKET is set, use that override instead.
if [ -n "${AH_FS_SNAPSHOTS_DAEMON_SOCKET:-}" ]; then
  SOCKET_PATH="$AH_FS_SNAPSHOTS_DAEMON_SOCKET"
else
  SOCKET_PATH="$("$CLI_BIN" print-socket-path)"
fi

# Worktree-isolated FUSE runtime directory: compute BEFORE running sudo.
# The FUSE runtime directory stores daemon state (config, logs, pid, status)
# and must be worktree-specific to prevent conflicts between parallel dev worktrees.
if [ -n "${AGENTFS_FUSE_RUNTIME_DIR:-}" ]; then
  FUSE_RUNTIME_DIR="$AGENTFS_FUSE_RUNTIME_DIR"
else
  FUSE_RUNTIME_DIR="$("$CLI_BIN" print-fuse-runtime-dir)"
fi

# Worktree-isolated log directory: compute BEFORE running sudo.
if [ -n "${AH_FS_SNAPSHOTS_LOG_DIR:-}" ]; then
  LOG_DIR="$AH_FS_SNAPSHOTS_LOG_DIR"
else
  LOG_DIR="$("$CLI_BIN" print-log-dir)"
fi

mkdir -p "$LOG_DIR"

# Clear previous daemon/interpose logs (they may be root-owned).
# Remove ALL *.log files in the log directory, and the agentfs-fuse-host
# log in the FUSE runtime dir, so each restart starts with a clean slate.
echo "Clearing previous AgentFS daemon logs in $LOG_DIR ..."
sudo rm -f "$LOG_DIR"/*.log 2>/dev/null || true
sudo rm -f "$FUSE_RUNTIME_DIR/agentfs-fuse-host.log" 2>/dev/null || true

# Ensure socket directory exists and is private
SOCKET_DIR="$(dirname "$SOCKET_PATH")"
mkdir -p "$SOCKET_DIR"
chmod 700 "$SOCKET_DIR" || true

# Ensure FUSE runtime directory exists
mkdir -p "$FUSE_RUNTIME_DIR"

# Check if daemon is already running
if "$CLI_BIN" --socket-path "$SOCKET_PATH" ping 2>/dev/null; then
  echo "AH filesystem snapshots daemon is already running (socket: $SOCKET_PATH)"
  exit 1
fi

# Clean up stale socket if it exists
if [ -e "$SOCKET_PATH" ]; then
  echo "Warning: found stale socket, removing..."
  sudo rm -f "$SOCKET_PATH"
fi

echo "Launching AH filesystem snapshots daemon with sudo (debug logging to file)..."
echo "Socket: $SOCKET_PATH"
echo "FUSE runtime: $FUSE_RUNTIME_DIR"
echo "Log dir: $LOG_DIR"
echo "Stop it with: just stop-ah-fs-snapshots-daemon"

# On NixOS, the fusermount3 binary in /nix/store lacks the suid bit required for
# non-root users to mount FUSE filesystems. The suid wrapper lives at
# /run/wrappers/bin/fusermount3. Prepend it to PATH so that the fuser crate's
# detect_fusermount_bin() finds the suid wrapper first — this is critical when the
# daemon drops privileges and spawns agentfs-fuse-host as a non-root user.
DAEMON_PATH="/run/wrappers/bin:$PATH"

# On NixOS, the fusermount3 binary in /nix/store lacks the suid bit required for
# non-root users to mount FUSE filesystems. The suid wrapper lives at
# /run/wrappers/bin/fusermount3. Prepend it to PATH so that the fuser crate's
# detect_fusermount_bin() finds the suid wrapper first — this is critical when the
# daemon drops privileges and spawns agentfs-fuse-host as a non-root user.
DAEMON_PATH="/run/wrappers/bin:$PATH"

sudo -b \
  PATH="$DAEMON_PATH" \
  AGENTFS_FUSE_HOST_BIN="$HOST_BIN" \
  AGENTFS_INTERPOSE_DAEMON_BIN="$INTERPOSE_DAEMON_BIN" \
  AGENTFS_INTERPOSE_RUNTIME_DIR="$RUNTIME_INTERPOSE_DIR" \
  AGENTFS_FUSE_RUNTIME_DIR="$FUSE_RUNTIME_DIR" \
  "$DAEMON_BIN" --socket-path "$SOCKET_PATH" --log-level debug --log-dir "$LOG_DIR" \
  >/dev/null 2>&1

# Wait for daemon to be ready by polling with daemonctl ping
echo -n "Waiting for daemon to be ready ..."
for _ in {1..30}; do
  if "$CLI_BIN" --socket-path "$SOCKET_PATH" ping 2>/dev/null; then
    echo " ready"
    break
  fi
  sleep 1
done

# Final check that daemon is responding
if ! "$CLI_BIN" --socket-path "$SOCKET_PATH" ping 2>/dev/null; then
  echo
  echo "Timed out waiting for daemon; check sudo/logs"
  exit 1
fi

# Platform detection - choose mount mode (FUSE on Linux, interpose on macOS)
if [ "$OS_NAME" = "Linux" ]; then
  AUTOMOUNT="${AGENTFS_FUSE_AUTOMOUNT:-1}"
else
  AUTOMOUNT="${AGENTFS_FUSE_AUTOMOUNT:-1}"
fi

# Worktree-isolated mount point: compute BEFORE running sudo (similar to socket path).
# When AGENTFS_FUSE_MOUNT_POINT is set, use that override instead.
if [ -n "${AGENTFS_FUSE_MOUNT_POINT:-}" ]; then
  MOUNT_POINT="$AGENTFS_FUSE_MOUNT_POINT"
else
  MOUNT_POINT="$("$CLI_BIN" print-mount-point)"
fi

RUNTIME_INTERPOSE_DIR="${AGENTFS_INTERPOSE_RUNTIME_DIR:-$RUNTIME_BASE/agentfs-interpose}"

mkdir -p "$(dirname "$MOUNT_POINT")" "$RUNTIME_INTERPOSE_DIR"
# `allow_other` is required for sandbox tests because the sandbox creates a user
# namespace with UID remapping. Without `allow_other`, the FUSE kernel module rejects
# access from the remapped UID. Requires `user_allow_other` in `/etc/fuse.conf`.
# Default to enabled on Linux (needed for sandboxing), can be overridden to 0 if needed.
if [ "$OS_NAME" = "Linux" ]; then
  ALLOW_OTHER="${AGENTFS_FUSE_ALLOW_OTHER:-1}"
else
  ALLOW_OTHER="${AGENTFS_FUSE_ALLOW_OTHER:-0}"
fi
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
