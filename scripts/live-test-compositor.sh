#!/usr/bin/env bash
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

# live-test-compositor.sh - Persistent nested compositor for live test development
#
# This script manages a long-running nested Wayland compositor for development.
# Unlike wayland-run-test.sh which starts/stops a compositor for each test run,
# this keeps the compositor running so you can iterate quickly on tests.
#
# Features:
# - Workspace isolation: Each git worktree gets its own compositor instance
# - Persistent session: Start once, run tests many times
# - Dynamic recording: Start/stop video recording without restarting compositor
# - Auto-detection: Tests automatically find the compositor for their workspace
#
# Usage:
#   ./scripts/live-test-compositor.sh start [--window]    # Start compositor
#   ./scripts/live-test-compositor.sh stop                # Stop compositor
#   ./scripts/live-test-compositor.sh status              # Check if running
#   ./scripts/live-test-compositor.sh record start        # Start recording
#   ./scripts/live-test-compositor.sh record stop         # Stop recording
#   ./scripts/live-test-compositor.sh env                 # Print env vars to source
#
# Environment:
#   After starting, source the env vars:
#     eval "$(./scripts/live-test-compositor.sh env)"
#   Or use the just targets which handle this automatically.
#
# Workspace Isolation:
#   The compositor socket is named based on the git worktree root path hash.
#   This allows multiple worktrees to have independent compositor instances.
#   State files are stored in .live-test-compositor/ in the worktree root.

set -euo pipefail

# Configuration
RECORDING_DIR="${HEADLESS_GUI_RECORDING_DIR:-target/test-recordings}"
PLAYER="${HEADLESS_GUI_PLAYER:-mpv}"

# Get git worktree root for workspace isolation
get_worktree_root() {
  git rev-parse --show-toplevel 2>/dev/null || pwd
}

# Generate workspace-specific identifier (short hash of path)
get_workspace_id() {
  local root
  root="$(get_worktree_root)"
  echo "$root" | md5sum | cut -c1-8
}

# Get state directory for this workspace
get_state_dir() {
  local root
  root="$(get_worktree_root)"
  echo "$root/.live-test-compositor"
}

# Get socket name for this workspace
get_socket_name() {
  echo "wayland-live-test-$(get_workspace_id)"
}

# State file paths
get_pid_file() {
  echo "$(get_state_dir)/compositor.pid"
}

get_socket_file() {
  echo "$(get_state_dir)/socket"
}

get_recorder_pid_file() {
  echo "$(get_state_dir)/recorder.pid"
}

get_mode_file() {
  echo "$(get_state_dir)/mode"
}

# Check if compositor is running
is_running() {
  local pid_file
  pid_file="$(get_pid_file)"

  if [[ ! -f "$pid_file" ]]; then
    return 1
  fi

  local pid
  pid="$(cat "$pid_file")"

  if kill -0 "$pid" 2>/dev/null; then
    return 0
  else
    # Stale PID file
    rm -f "$pid_file"
    return 1
  fi
}

# Check if recorder is running
is_recording() {
  local pid_file
  pid_file="$(get_recorder_pid_file)"

  if [[ ! -f "$pid_file" ]]; then
    return 1
  fi

  local pid
  pid="$(cat "$pid_file")"

  if kill -0 "$pid" 2>/dev/null; then
    return 0
  else
    rm -f "$pid_file"
    return 1
  fi
}

# Start the compositor
cmd_start() {
  local window_mode=0

  # Parse options
  while [[ $# -gt 0 ]]; do
    case "$1" in
    --window)
      window_mode=1
      shift
      ;;
    *)
      echo "Unknown option: $1" >&2
      echo "Usage: $0 start [--window]" >&2
      exit 1
      ;;
    esac
  done

  if is_running; then
    echo "Compositor already running for this workspace"
    echo "Use '$0 status' to see details or '$0 stop' to stop it"
    exit 1
  fi

  # Create state directory
  local state_dir
  state_dir="$(get_state_dir)"
  mkdir -p "$state_dir"

  # Ensure XDG_RUNTIME_DIR exists
  if [[ -z "${XDG_RUNTIME_DIR:-}" ]] || [[ ! -d "${XDG_RUNTIME_DIR:-}" ]]; then
    export XDG_RUNTIME_DIR="/tmp/live-test-runtime-$(id -u)"
    mkdir -p "$XDG_RUNTIME_DIR"
    echo "Created XDG_RUNTIME_DIR: $XDG_RUNTIME_DIR"
  fi

  # Get socket name
  local socket_name
  socket_name="$(get_socket_name)"

  # Find sway config
  local script_dir
  script_dir="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
  local sway_config="${script_dir}/../nix/sway-headless.conf"

  if [[ ! -f "$sway_config" ]]; then
    echo "Error: Sway config not found at $sway_config" >&2
    exit 1
  fi

  # Verify sway is available
  if ! command -v sway &>/dev/null; then
    echo "Error: sway not found. Ensure it's in your nix dev shell." >&2
    exit 1
  fi

  # Record existing sockets BEFORE starting compositor
  local existing_sockets=""
  for sock in "$XDG_RUNTIME_DIR"/wayland-*; do
    if [[ -S "$sock" ]] && [[ "$sock" != *.lock ]]; then
      existing_sockets="$existing_sockets $(basename "$sock")"
    fi
  done

  # Start sway
  if [[ "$window_mode" == "1" ]]; then
    echo "Starting persistent Sway compositor (window mode)..."
    echo "window" >"$(get_mode_file)"
    # Window mode: run as nested Wayland client
    WAYLAND_DISPLAY="${WAYLAND_DISPLAY:-wayland-0}" sway -c "$sway_config" &
  else
    echo "Starting persistent Sway compositor (headless mode)..."
    echo "headless" >"$(get_mode_file)"
    # Headless mode
    WLR_BACKENDS=headless WLR_RENDERER=pixman sway -c "$sway_config" &>/dev/null &
  fi

  local compositor_pid=$!

  # Wait for a NEW socket to appear (one that wasn't in existing_sockets)
  echo "Waiting for compositor to initialize..."
  local attempts=0
  local max_attempts=50
  local actual_socket=""

  while [[ $attempts -lt $max_attempts ]]; do
    sleep 0.1

    # Check if process died
    if ! kill -0 "$compositor_pid" 2>/dev/null; then
      echo "Error: Compositor process died during startup" >&2
      exit 1
    fi

    # Look for a NEW socket that sway created
    for sock in "$XDG_RUNTIME_DIR"/wayland-*; do
      if [[ -S "$sock" ]] && [[ "$sock" != *.lock ]]; then
        local sock_name
        sock_name="$(basename "$sock")"
        # Check if this socket is new (not in existing_sockets)
        if [[ ! " $existing_sockets " =~ " $sock_name " ]]; then
          actual_socket="$sock_name"
          break 2
        fi
      fi
    done

    ((attempts++))
  done

  if [[ -z "$actual_socket" ]]; then
    echo "Error: Compositor did not create a socket within timeout" >&2
    kill "$compositor_pid" 2>/dev/null || true
    exit 1
  fi

  # Save state
  echo "$compositor_pid" >"$(get_pid_file)"
  echo "$actual_socket" >"$(get_socket_file)"

  echo ""
  echo "✅ Compositor started successfully!"
  echo "   PID: $compositor_pid"
  echo "   Socket: $actual_socket"
  echo "   Mode: $(cat "$(get_mode_file)")"
  echo ""
  echo "To use in your shell:"
  echo "   eval \"\$(./scripts/live-test-compositor.sh env)\""
  echo ""
  echo "Or run tests with:"
  echo "   just test-live-dev"
}

# Stop the compositor
cmd_stop() {
  if ! is_running; then
    echo "No compositor running for this workspace"
    exit 0
  fi

  # Stop recorder first if running
  if is_recording; then
    echo "Stopping video recorder..."
    cmd_record stop
  fi

  local pid
  pid="$(cat "$(get_pid_file)")"

  echo "Stopping compositor (PID $pid)..."

  # Graceful shutdown
  kill "$pid" 2>/dev/null || true

  # Wait for it to stop
  local attempts=0
  while kill -0 "$pid" 2>/dev/null && [[ $attempts -lt 30 ]]; do
    sleep 0.1
    ((attempts++))
  done

  # Force kill if needed
  if kill -0 "$pid" 2>/dev/null; then
    echo "Force killing compositor..."
    kill -9 "$pid" 2>/dev/null || true
  fi

  # Clean up state files
  rm -f "$(get_pid_file)" "$(get_socket_file)" "$(get_mode_file)"

  echo "✅ Compositor stopped"
}

# Show status
cmd_status() {
  local state_dir
  state_dir="$(get_state_dir)"

  echo "Workspace: $(get_worktree_root)"
  echo "State dir: $state_dir"
  echo ""

  if is_running; then
    local pid socket mode
    pid="$(cat "$(get_pid_file)")"
    socket="$(cat "$(get_socket_file)" 2>/dev/null || echo "unknown")"
    mode="$(cat "$(get_mode_file)" 2>/dev/null || echo "unknown")"

    echo "Compositor: ✅ Running"
    echo "  PID: $pid"
    echo "  Socket: $socket"
    echo "  Mode: $mode"

    if is_recording; then
      local rec_pid
      rec_pid="$(cat "$(get_recorder_pid_file)")"
      echo ""
      echo "Recording: 🔴 Active"
      echo "  Recorder PID: $rec_pid"
    else
      echo ""
      echo "Recording: ⏹️  Not recording"
    fi
  else
    echo "Compositor: ❌ Not running"
    echo ""
    echo "Start with: $0 start [--window]"
  fi
}

# Print environment variables for sourcing
cmd_env() {
  if ! is_running; then
    echo "echo 'Error: No compositor running for this workspace'" >&2
    echo "false"
    return 1
  fi

  local socket
  socket="$(cat "$(get_socket_file)")"

  echo "export WAYLAND_DISPLAY='$socket'"
  echo "export LIVE_TESTS_MODE='nested'"
  echo "export LIVE_TESTS_COMPOSITOR_MANAGED='1'"
}

# Control video recording
cmd_record() {
  local action="${1:-}"

  case "$action" in
  start)
    if ! is_running; then
      echo "Error: Compositor not running. Start it first with: $0 start" >&2
      exit 1
    fi

    if is_recording; then
      echo "Already recording"
      exit 1
    fi

    # Verify wf-recorder is available
    if ! command -v wf-recorder &>/dev/null; then
      echo "Error: wf-recorder not found. Required for video recording." >&2
      exit 1
    fi

    # Set up environment for wf-recorder
    local socket
    socket="$(cat "$(get_socket_file)")"
    export WAYLAND_DISPLAY="$socket"

    # Create recording directory
    mkdir -p "$RECORDING_DIR"

    # Generate filename with timestamp
    local video_file="$RECORDING_DIR/live-test-$(date +%Y%m%d-%H%M%S).mp4"

    echo "Starting video recording to: $video_file"

    # Start wf-recorder in background
    wf-recorder -f "$video_file" &>/dev/null &
    local rec_pid=$!

    # Save PID
    echo "$rec_pid" >"$(get_recorder_pid_file)"

    # Save current recording path for later reference
    echo "$video_file" >"$(get_state_dir)/current_recording"

    sleep 0.5

    if kill -0 "$rec_pid" 2>/dev/null; then
      echo "🔴 Recording started (PID: $rec_pid)"
    else
      rm -f "$(get_recorder_pid_file)"
      echo "Error: wf-recorder failed to start" >&2
      exit 1
    fi
    ;;

  stop)
    if ! is_recording; then
      echo "Not recording"
      exit 0
    fi

    local rec_pid
    rec_pid="$(cat "$(get_recorder_pid_file)")"

    echo "Stopping video recorder (PID: $rec_pid)..."

    # Send SIGINT for graceful stop (finalizes video file)
    kill -INT "$rec_pid" 2>/dev/null || true

    # Wait for it to finish
    local attempts=0
    while kill -0 "$rec_pid" 2>/dev/null && [[ $attempts -lt 50 ]]; do
      sleep 0.1
      ((attempts++))
    done

    # Force kill if needed
    if kill -0 "$rec_pid" 2>/dev/null; then
      kill -9 "$rec_pid" 2>/dev/null || true
    fi

    rm -f "$(get_recorder_pid_file)"

    # Report recording details
    if [[ -f "$(get_state_dir)/current_recording" ]]; then
      local video_file
      video_file="$(cat "$(get_state_dir)/current_recording")"
      if [[ -f "$video_file" ]]; then
        local size
        size="$(du -h "$video_file" | cut -f1)"
        echo "⏹️  Recording stopped"
        echo "   File: $video_file"
        echo "   Size: $size"
      fi
      rm -f "$(get_state_dir)/current_recording"
    else
      echo "⏹️  Recording stopped"
    fi
    ;;

  status)
    if is_recording; then
      local rec_pid
      rec_pid="$(cat "$(get_recorder_pid_file)")"
      echo "🔴 Recording active (PID: $rec_pid)"
      if [[ -f "$(get_state_dir)/current_recording" ]]; then
        echo "   File: $(cat "$(get_state_dir)/current_recording")"
      fi
    else
      echo "⏹️  Not recording"
    fi
    ;;

  *)
    echo "Usage: $0 record {start|stop|status}" >&2
    exit 1
    ;;
  esac
}

# Main command dispatch
main() {
  local cmd="${1:-}"
  shift || true

  case "$cmd" in
  start)
    cmd_start "$@"
    ;;
  stop)
    cmd_stop "$@"
    ;;
  status)
    cmd_status "$@"
    ;;
  env)
    cmd_env "$@"
    ;;
  record)
    cmd_record "$@"
    ;;
  *)
    echo "Usage: $0 {start|stop|status|env|record} [options]" >&2
    echo "" >&2
    echo "Commands:" >&2
    echo "  start [--window]   Start persistent compositor (headless or window mode)" >&2
    echo "  stop               Stop the compositor" >&2
    echo "  status             Show compositor and recording status" >&2
    echo "  env                Print environment variables to source" >&2
    echo "  record start       Start video recording" >&2
    echo "  record stop        Stop video recording" >&2
    echo "  record status      Check recording status" >&2
    exit 1
    ;;
  esac
}

main "$@"
