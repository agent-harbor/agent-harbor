#!/usr/bin/env bash
# Copyright 2025 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# Stop the AgentHarborFS snapshots daemon for the current worktree.
#
# This script uses worktree-isolated socket paths to ensure only the daemon
# for the current worktree is stopped, not daemons from other worktrees.

set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "$0")" && pwd)"
REPO_ROOT="$(cd "$SCRIPT_DIR/.." && pwd)"
TARGET_ROOT="${CARGO_TARGET_DIR:-$REPO_ROOT/target}"

# Prefer NixOS's setuid sudo wrapper over the plain store copy.
source "$SCRIPT_DIR/lib/suid-wrappers-path.sh"

CLI_BIN="$TARGET_ROOT/release/ah-fs-snapshots-daemonctl"

# Identity normalization — see start-ah-fs-snapshots-daemon.sh for context.
# When invoked via `sudo`, restore the original user's `XDG_RUNTIME_DIR`
# so the socket path the daemonctl binary computes matches what the
# user-mode daemon actually uses.
if [ "$(id -u)" = "0" ] && [ -n "${SUDO_UID:-}" ]; then
  REAL_UID="$SUDO_UID"
  : "${XDG_RUNTIME_DIR:=/run/user/$SUDO_UID}"
  export XDG_RUNTIME_DIR
else
  REAL_UID="$(id -u)"
fi

# Compute the worktree-specific socket path.
# IMPORTANT: We deliberately ignore AH_FS_SNAPSHOTS_DAEMON_SOCKET here because
# that env var may point to the system-wide (systemd socket-activated) daemon.
# These dev scripts must only target the worktree-specific dev daemon.
if [ -x "$CLI_BIN" ]; then
  SOCKET_PATH="$(env -u AH_FS_SNAPSHOTS_DAEMON_SOCKET "$CLI_BIN" print-socket-path)"
else
  # Fallback if binary not built
  OS_NAME="$(uname -s)"
  if [ "$OS_NAME" = "Darwin" ]; then
    RUNTIME_BASE="${XDG_RUNTIME_DIR:-$HOME/Library/Caches/agent-harbor/run}"
  else
    RUNTIME_BASE="${XDG_RUNTIME_DIR:-/run/user/$REAL_UID}"
  fi
  SOCKET_PATH="$RUNTIME_BASE/agentharborfsd/ah-fs-snapshots-daemon"
fi

# Check if daemon is running.
PING_OUTPUT=""
daemon_is_running() {
  PING_OUTPUT=""
  if [ -x "$CLI_BIN" ]; then
    if PING_OUTPUT="$("$CLI_BIN" --socket-path "$SOCKET_PATH" ping 2>&1)"; then
      return 0
    fi
    [ -e "$SOCKET_PATH" ] && printf '%s\n' "$PING_OUTPUT" | grep -qi "permission denied"
  else
    [ -e "$SOCKET_PATH" ]
  fi
}

daemon_socket_permission_denied() {
  [ -e "$SOCKET_PATH" ] && printf '%s\n' "$PING_OUTPUT" | grep -qi "permission denied"
}

ensure_sudo() {
  if [ "$(id -u)" = "0" ]; then
    return 0
  fi

  if sudo -n true >/dev/null 2>&1; then
    return 0
  fi

  echo "sudo authentication required to stop the AgentHarborFS snapshots daemon..."
  sudo -v || {
    echo "sudo auth failed; cannot stop daemon"
    exit 1
  }
}

# Find the PID of the daemon listening on the socket.
# This ensures we only kill the daemon for THIS worktree, not others.
find_daemon_pid() {
  # Try lsof first (works on Linux and macOS)
  if command -v lsof >/dev/null 2>&1; then
    sudo lsof -t "$SOCKET_PATH" 2>/dev/null | head -1
    return
  fi

  # Fallback to fuser on Linux
  if command -v fuser >/dev/null 2>&1; then
    sudo fuser "$SOCKET_PATH" 2>/dev/null | awk '{print $1}'
    return
  fi

  # No way to find PID - return empty
  echo ""
}

# Units the previous launch may have left behind that systemd still knows
# about. `systemctl show` needs no privileges, so this is a cheap way to tell
# "nothing to clean" apart from "needs root to clean".
transient_unit_candidates() {
  command -v systemctl >/dev/null 2>&1 || return 0

  local units=()
  if [ -r "$SOCKET_PATH.unit" ]; then
    local recorded
    recorded="$(cat "$SOCKET_PATH.unit" 2>/dev/null || true)"
    [ -n "$recorded" ] && units+=("$recorded")
  fi
  # Always also try the legacy fixed-name unit for backward compatibility.
  units+=("ah-fs-snapshots-daemon-$REAL_UID.service")

  local unit load
  for unit in "${units[@]}"; do
    load="$(systemctl show -p LoadState --value "$unit" 2>/dev/null || true)"
    if [ -n "$load" ] && [ "$load" != "not-found" ]; then
      printf '%s\n' "$unit"
    fi
  done
}

cleanup_transient_unit() {
  # Tear down the transient systemd unit launched by start-ah-fs-snapshots-daemon.
  # Newer start scripts pick a unique unit name per launch and persist it next
  # to the socket; older versions used a fixed name (handled as a fallback in
  # transient_unit_candidates).
  local units=()
  local unit
  while IFS= read -r unit; do
    [ -n "$unit" ] && units+=("$unit")
  done < <(transient_unit_candidates)

  if [ ${#units[@]} -eq 0 ]; then
    # Systemd has no trace of any unit, so the only possible leftover is the
    # tracking file. It lives in the user's own runtime directory, so removing
    # it needs no privileges and no prompt.
    rm -f "$SOCKET_PATH.unit" 2>/dev/null || true
    return 0
  fi

  local sudo_prefix=()
  if [ "$(id -u)" != "0" ]; then
    # There is a real unit to tear down. Ask for credentials rather than
    # skipping: a stale transient unit is exactly what a clean restart has to
    # remove, and leaving it makes the next launch inherit its wedged cgroup.
    # Non-fatal on failure -- the caller may be a plain "daemon not running"
    # path that should still exit 0.
    if ! sudo -n true >/dev/null 2>&1; then
      echo "sudo authentication required to remove the leftover transient systemd unit..."
      if ! sudo -v; then
        echo "Skipping transient systemd unit cleanup; sudo authentication failed." >&2
        return 1
      fi
    fi
    sudo_prefix=(sudo -n)
  fi

  for unit in "${units[@]}"; do
    # `--no-block` so we don't wait when defunct FUSE-host children remain
    # stuck in the unit's cgroup (systemd keeps the unit "deactivating" until
    # PID 1 reaps them; we don't need to block on that).
    "${sudo_prefix[@]}" systemctl reset-failed "$unit" 2>/dev/null || true
    "${sudo_prefix[@]}" systemctl stop --no-block "$unit" 2>/dev/null || true
    # If the unit is stuck "deactivating", force SIGKILL on every cgroup
    # member so systemd gives up faster.
    "${sudo_prefix[@]}" systemctl kill --kill-who=all --signal=SIGKILL "$unit" 2>/dev/null || true
    "${sudo_prefix[@]}" rm -f "/run/systemd/transient/$unit" 2>/dev/null || true
  done
  "${sudo_prefix[@]}" systemctl daemon-reload 2>/dev/null || true
  rm -f "$SOCKET_PATH.unit" 2>/dev/null || "${sudo_prefix[@]}" rm -f "$SOCKET_PATH.unit" 2>/dev/null || true
}

if ! daemon_is_running; then
  echo "AH filesystem snapshots daemon is not running (socket: $SOCKET_PATH)"
  cleanup_transient_unit || true
  exit 0
fi

if daemon_socket_permission_denied; then
  echo "AH filesystem snapshots daemon socket exists but is not accessible to $USER:" >&2
  echo "  $SOCKET_PATH" >&2
  echo "daemonctl error: $PING_OUTPUT" >&2
fi

ensure_sudo

echo "Stopping AH filesystem snapshots daemon (socket: $SOCKET_PATH)..."

# Find the specific daemon PID for this socket
DAEMON_PID=$(find_daemon_pid)

if [ -z "$DAEMON_PID" ]; then
  echo "Warning: Could not determine daemon PID from socket, daemon may not be running"
  if [ -e "$SOCKET_PATH" ]; then
    echo "Cleaning up stale socket..."
    sudo -n rm -f "$SOCKET_PATH"
  fi
  cleanup_transient_unit
  exit 0
fi

echo "Found daemon PID: $DAEMON_PID"

# Safety guard: never kill PID 1 (systemd) or other low system PIDs.
# If fuser/lsof returns PID 1, it means the socket is owned by systemd
# (socket activation), not a dev daemon. Killing PID 1 with SIGINT reboots
# the machine.
if [ "$DAEMON_PID" -lt 100 ] 2>/dev/null; then
  echo "ERROR: Refusing to kill PID $DAEMON_PID (system process)."
  echo "The socket at $SOCKET_PATH appears to be managed by systemd, not a dev daemon."
  echo "Use 'systemctl stop ah-fs-snapshots-daemon' to manage the system-wide daemon."
  exit 1
fi

# Graceful stop (SIGINT)
sudo -n kill -INT "$DAEMON_PID" 2>/dev/null || true

cleanup_transient_unit

for _ in {1..10}; do
  if ! daemon_is_running; then
    echo "AH filesystem snapshots daemon stopped successfully"
    exit 0
  fi
  sleep 0.5
done

echo "Warning: Daemon didn't shut down gracefully, force killing..."
sudo -n kill -KILL "$DAEMON_PID" 2>/dev/null || true
sleep 1

if [ -e "$SOCKET_PATH" ]; then
  echo "Warning: Socket still exists, cleaning up..."
  sudo -n rm -f "$SOCKET_PATH"
fi

echo "AH filesystem snapshots daemon forcefully stopped"
