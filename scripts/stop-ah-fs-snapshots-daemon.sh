#!/usr/bin/env bash
# Copyright 2025 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# Stop the AgentHarborFS snapshots daemon for the current worktree.
#
# This script uses worktree-isolated socket paths to ensure only the daemon
# for the current worktree is stopped, not daemons from other worktrees.
#
# It signals only the daemon start-ah-fs-snapshots-daemon.sh recorded
# ($SOCKET_PATH.launched: PID and start time), and only while that PID still
# names the same process. A daemon answering on this worktree's socket that no record
# accounts for is reported and left running, and the script exits 1: it may
# belong to someone else, and nothing here kills by name, pattern or socket.
# The daemon's descendants (FUSE host, interpose daemon) are recorded in
# $SOCKET_PATH.children for kill-worktree-ah-fs-snapshots-daemons.sh.

set -euo pipefail

# Select this checkout's test snapshots daemon (and the worktree-isolated state
# paths): a test selects it itself, the dev shell does not
# (specs/FS-Snapshots/FS-Snapshots-Overview.md § "Development Mode").
export AH_DEV_MODE=1

SCRIPT_DIR="$(cd "$(dirname "$0")" && pwd)"
REPO_ROOT="$(cd "$SCRIPT_DIR/.." && pwd)"
TARGET_ROOT="${CARGO_TARGET_DIR:-$REPO_ROOT/target}"

# Prefer NixOS's setuid sudo wrapper over the plain store copy.
source "$SCRIPT_DIR/lib/suid-wrappers-path.sh"
source "$SCRIPT_DIR/lib/recorded-daemon-process.sh"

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
# AH_ITERATION_SOCKET_PATH: the worktree socket pinned by the root-owned copy's
# wrapper (see start-ah-fs-snapshots-daemon.sh).
if [ -n "${AH_ITERATION_SOCKET_PATH:-}" ]; then
  SOCKET_PATH="$AH_ITERATION_SOCKET_PATH"
elif [ -x "$CLI_BIN" ]; then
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

# The PID of the process holding the socket, for *reporting* an unrecorded
# daemon only; it is never signalled.
socket_holder_pid() {
  # Try lsof first (works on Linux and macOS)
  if command -v lsof >/dev/null 2>&1; then
    { lsof -t "$SOCKET_PATH" 2>/dev/null || sudo -n lsof -t "$SOCKET_PATH" 2>/dev/null; } | head -1
    return
  fi

  # Fallback to fuser on Linux
  if command -v fuser >/dev/null 2>&1; then
    sudo -n fuser "$SOCKET_PATH" 2>/dev/null | awk '{print $1}'
    return
  fi

  # No way to find PID - return empty
  echo ""
}

UNIT_RECORD="$SOCKET_PATH.unit"

# Units the previous launch may have left behind that systemd still knows
# about. `systemctl show` needs no privileges, so this is a cheap way to tell
# "nothing to clean" apart from "needs root to clean".
transient_unit_candidates() {
  command -v systemctl >/dev/null 2>&1 || return 0

  local units=()
  if [ -r "$SOCKET_PATH.unit" ]; then
    local recorded
    recorded="$(cat "$SOCKET_PATH.unit" 2>/dev/null || true)"
    # The record sits in the user's runtime directory, and this script may
    # run as root (the root-owned copy the agent-iteration drop-in names): take
    # only a name of the form the start script generates for this user, so the
    # record cannot steer root's `systemctl stop/kill` at another unit.
    if [[ "$recorded" =~ ^ah-fs-snapshots-daemon-${REAL_UID}-[0-9]+-[0-9]+\.service$ ]]; then
      units+=("$recorded")
    elif [ -n "$recorded" ]; then
      echo "Ignoring unexpected unit name in $SOCKET_PATH.unit: $recorded" >&2
    fi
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

DAEMON_RECORD="$SOCKET_PATH.launched"
CHILDREN_RECORD="$SOCKET_PATH.children"

RUNNING=0
if daemon_is_running; then
  RUNNING=1
  # A start script run as a whole under sudo leaves a root-owned socket
  # directory, and the record in it unreadable to us.
  record_dir="$(dirname "$DAEMON_RECORD")"
  if [ ! -x "$record_dir" ] || { [ -e "$DAEMON_RECORD" ] && [ ! -r "$DAEMON_RECORD" ]; }; then
    ensure_sudo
  fi
fi

# The daemon this worktree's start script launched, if it is still running.
RECORDED="$(ahfsd_live_record "$DAEMON_RECORD")"
if [ -z "$RECORDED" ] && [ -e "$UNIT_RECORD" ] && command -v systemctl >/dev/null 2>&1; then
  # A launch by an older start script recorded only its transient unit. That
  # unit's main process is the daemon it started, so the unit record names it
  # just as well.
  recorded_unit="$(ahfsd_read_file "$UNIT_RECORD" | head -1)"
  if [ -n "$recorded_unit" ]; then
    main_pid="$(systemctl show -p MainPID --value "$recorded_unit" 2>/dev/null || true)"
    case "$main_pid" in
    '' | 0 | *[!0-9]*) ;;
    *)
      main_started="$(ahfsd_start_time "$main_pid")"
      [ -z "$main_started" ] || RECORDED="$main_pid $main_started"
      ;;
    esac
  fi
fi
if [ -z "$RECORDED" ]; then
  # No record, or a stale one whose PID has exited or been reused.
  ahfsd_remove_file "$DAEMON_RECORD"
fi

if [ -z "$RECORDED" ] && [ "$RUNNING" = "0" ]; then
  echo "AH filesystem snapshots daemon is not running (socket: $SOCKET_PATH)"
  cleanup_transient_unit || true
  exit 0
fi

if [ -z "$RECORDED" ]; then
  holder="$(socket_holder_pid || true)"
  {
    echo "ERROR: a daemon is answering on $SOCKET_PATH, but no launch recorded it"
    echo "       (no live record in $DAEMON_RECORD)."
    if [ -n "$holder" ]; then
      echo "       Process holding the socket: PID $holder: $(ps -o args= -p "$holder" 2>/dev/null || true)"
    fi
    echo "       Refusing to stop it: this script stops only the daemon"
    echo "       start-ah-fs-snapshots-daemon.sh recorded, never one found by name or socket."
    echo "       If it is yours, stop it yourself (e.g. sudo kill -INT <pid>), then rerun."
  } >&2
  exit 1
fi

if daemon_socket_permission_denied; then
  echo "AH filesystem snapshots daemon socket exists but is not accessible to $USER:" >&2
  echo "  $SOCKET_PATH" >&2
  echo "daemonctl error: $PING_OUTPUT" >&2
fi

read -r DAEMON_PID DAEMON_STARTED <<<"$RECORDED"

# The daemon normally runs as root; one started without sudo (macOS
# --skip-mount) is ours to signal directly.
if [ "$(ps -o uid= -p "$DAEMON_PID" 2>/dev/null | tr -d ' ')" != "$(id -u)" ]; then
  ensure_sudo
fi

echo "Stopping AH filesystem snapshots daemon (socket: $SOCKET_PATH)..."
echo "Recorded daemon PID: $DAEMON_PID (started $DAEMON_STARTED)"

# Safety guard: never signal PID 1 (systemd) or other low system PIDs, whatever
# a record says. SIGINT to PID 1 reboots the machine.
if [ "$DAEMON_PID" -lt 100 ] 2>/dev/null; then
  echo "ERROR: Refusing to signal PID $DAEMON_PID (system process)."
  echo "Use 'systemctl stop ah-fs-snapshots-daemon' to manage the system-wide daemon."
  exit 1
fi

# The FUSE host and interpose daemon are the daemon's children. Record them
# now, while they are still attributable to it: once it is gone they are
# reparented and only this record identifies them.
# Earlier entries are kept: a previous stop's children that no sweep has
# reaped yet are still ours, and ahfsd_kill_recorded_list skips the ones gone.
{
  ahfsd_read_file "$CHILDREN_RECORD"
  ahfsd_descendants "$DAEMON_PID"
} | ahfsd_write_file "$CHILDREN_RECORD" || true

# Graceful stop (SIGINT), then SIGKILL after 5 s -- only while the PID is still
# the recorded daemon.
ahfsd_signal INT "$DAEMON_PID" "$DAEMON_STARTED" || true

cleanup_transient_unit || true

STOPPED_GRACEFULLY=1
if ! ahfsd_wait_gone "$DAEMON_PID" "$DAEMON_STARTED" 50; then
  STOPPED_GRACEFULLY=0
  echo "Warning: Daemon didn't shut down gracefully, force killing..."
  ahfsd_signal KILL "$DAEMON_PID" "$DAEMON_STARTED" || true
  ahfsd_wait_gone "$DAEMON_PID" "$DAEMON_STARTED" 20 || {
    echo "ERROR: recorded daemon PID $DAEMON_PID is still running after SIGKILL." >&2
    exit 1
  }
fi
ahfsd_remove_file "$DAEMON_RECORD"

if daemon_is_running && ! daemon_socket_permission_denied; then
  # Someone else's daemon now answers on this socket. Not ours to stop.
  echo "ERROR: the recorded daemon exited, but a daemon still answers on $SOCKET_PATH" >&2
  echo "       (PID $(socket_holder_pid || true)); no record accounts for it, so it is left running." >&2
  exit 1
fi

if [ -e "$SOCKET_PATH" ]; then
  echo "Cleaning up stale socket..."
  ahfsd_remove_file "$SOCKET_PATH"
fi

if [ "$STOPPED_GRACEFULLY" = "1" ]; then
  echo "AH filesystem snapshots daemon stopped successfully"
else
  echo "AH filesystem snapshots daemon forcefully stopped"
fi
