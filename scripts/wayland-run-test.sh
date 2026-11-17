#!/usr/bin/env bash
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

# wayland-run-test.sh - Run commands in a nested Wayland compositor
#
# This script starts a Wayland compositor (headless or windowed), sets
# WAYLAND_DISPLAY to point to it, and runs the provided command. The compositor
# is automatically cleaned up when the command finishes.
#
# Display Modes:
#   - Headless (default): No visible window, tests run invisibly
#   - Window (--window): Compositor appears as a nested window on your desktop
#   - Stream (--stream): Headless but video streams to mpv for real-time viewing
#
# Usage:
#   ./scripts/wayland-run-test.sh <command> [args...]
#   ./scripts/wayland-run-test.sh --window <command> [args...]
#   ./scripts/wayland-run-test.sh --stream <command> [args...]
#   ./scripts/wayland-run-test.sh --record <command> [args...]
#   ./scripts/wayland-run-test.sh --window --record <command> [args...]
#   ./scripts/wayland-run-test.sh --compositor sway <command> [args...]
#
# Options:
#   --window              Show compositor as a visible nested window
#   --record              Record the Wayland display to a video file (MP4)
#   --stream              Stream the Wayland display to a video player (mpv)
#   --compositor <name>   Force specific compositor: weston, sway, or cage
#                         Default: weston for basic tests, sway for recording/window
#
# Environment variables:
#   HEADLESS_GUI_WINDOW=1          Show compositor as nested window (same as --window)
#   HEADLESS_GUI_COMPOSITOR        Force specific compositor (same as --compositor)
#   HEADLESS_GUI_RECORD=1          Enable video recording (same as --record)
#   HEADLESS_GUI_STREAM=1          Enable video streaming (same as --stream)
#   HEADLESS_GUI_RECORDING_DIR     Directory for recordings (default: target/test-recordings)
#   HEADLESS_GUI_PLAYER            Video player for streaming (default: mpv)
#   HEADLESS_GUI_RESOLUTION        Display resolution (default: 1920x1080)
#   HEADLESS_GUI_FRAMERATE         Video framerate (default: 30)
#
# Examples:
#   # Run wayland-info in headless compositor (invisible)
#   ./scripts/wayland-run-test.sh wayland-info
#
#   # Run with compositor as a visible window
#   ./scripts/wayland-run-test.sh --window cargo test --package ah-mux test_wezterm
#
#   # Run headless but stream to mpv for real-time viewing
#   ./scripts/wayland-run-test.sh --stream cargo test --package ah-mux test_wezterm
#
#   # Run with video recording (headless, saves to file)
#   ./scripts/wayland-run-test.sh --record cargo test --package ah-mux test_wezterm

set -euo pipefail

# Select this checkout's test snapshots daemon (and the worktree-isolated state
# paths): a test selects it itself, the dev shell does not
# (specs/FS-Snapshots/FS-Snapshots-Overview.md § "Development Mode").
export AH_DEV_MODE=1

# Configuration with defaults
RESOLUTION="${HEADLESS_GUI_RESOLUTION:-1920x1080}"
FRAMERATE="${HEADLESS_GUI_FRAMERATE:-30}"
RECORDING_DIR="${HEADLESS_GUI_RECORDING_DIR:-target/test-recordings}"
PLAYER="${HEADLESS_GUI_PLAYER:-mpv}"

# Parse options
RECORD="${HEADLESS_GUI_RECORD:-0}"
STREAM="${HEADLESS_GUI_STREAM:-0}"
WINDOW="${HEADLESS_GUI_WINDOW:-0}"
EXPLICIT_COMPOSITOR="${HEADLESS_GUI_COMPOSITOR:-}"

while [[ $# -gt 0 ]]; do
  case "$1" in
  --record)
    RECORD=1
    shift
    ;;
  --stream)
    STREAM=1
    shift
    ;;
  --window)
    WINDOW=1
    shift
    ;;
  --compositor)
    if [[ -z "${2:-}" ]]; then
      echo "Error: --compositor requires an argument (weston, sway, or cage)" >&2
      exit 1
    fi
    EXPLICIT_COMPOSITOR="$2"
    shift 2
    ;;
  --)
    shift
    break
    ;;
  -*)
    echo "Unknown option: $1" >&2
    echo "Usage: $0 [--window] [--record] [--stream] [--compositor <name>] [--] <command> [args...]" >&2
    exit 1
    ;;
  *)
    break
    ;;
  esac
done

if [[ $# -eq 0 ]]; then
  echo "Usage: $0 [--window] [--record] [--stream] [--compositor <name>] [--] <command> [args...]" >&2
  exit 1
fi

# Determine which compositor to use
# Sway supports wlr-screencopy (required for wf-recorder) with proper headless output
# management and an active render loop needed for video capture. Sway also works well
# as a nested window. Weston is used for basic headless tests (lightweight).
# Cage was previously used but has issues with damage-based frame generation.
# See: docs/contributors/wayland-headless-recording-issue.md
if [[ -n "$EXPLICIT_COMPOSITOR" ]]; then
  # Validate explicit compositor choice
  case "$EXPLICIT_COMPOSITOR" in
  weston | sway | cage)
    COMPOSITOR="$EXPLICIT_COMPOSITOR"
    ;;
  *)
    echo "Error: Unknown compositor '$EXPLICIT_COMPOSITOR'. Valid options: weston, sway, cage" >&2
    exit 1
    ;;
  esac
elif [[ "$RECORD" == "1" ]] || [[ "$STREAM" == "1" ]] || [[ "$WINDOW" == "1" ]]; then
  # Default to sway for recording/streaming/window mode (has active render loop, good nested support)
  COMPOSITOR="sway"
else
  # Default to weston for basic headless tests (lightweight)
  COMPOSITOR="weston"
fi

# Determine if we should use headless backend
# Headless is used unless --window is specified
USE_HEADLESS=1
if [[ "$WINDOW" == "1" ]]; then
  USE_HEADLESS=0
fi

# Set compositor-specific flags
USE_SWAY=0
USE_CAGE=0
case "$COMPOSITOR" in
sway)
  USE_SWAY=1
  ;;
cage)
  USE_CAGE=1
  ;;
esac

# Path to Sway headless config (relative to script location)
SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
SWAY_CONFIG="${SCRIPT_DIR}/../nix/sway-headless.conf"

# Verify required tools are available
case "$COMPOSITOR" in
sway)
  for tool in sway wayland-info; do
    if ! command -v "$tool" &>/dev/null; then
      echo "Error: $tool not found. Ensure sway and wayland-utils are in your nix dev shell." >&2
      exit 1
    fi
  done
  if [[ ! -f "$SWAY_CONFIG" ]]; then
    echo "Error: Sway config not found at $SWAY_CONFIG" >&2
    exit 1
  fi
  ;;
cage)
  for tool in cage wayland-info; do
    if ! command -v "$tool" &>/dev/null; then
      echo "Error: $tool not found. Ensure cage and wayland-utils are in your nix dev shell." >&2
      exit 1
    fi
  done
  ;;
weston)
  for tool in weston wayland-info; do
    if ! command -v "$tool" &>/dev/null; then
      echo "Error: $tool not found. Ensure weston and wayland-utils are in your nix dev shell." >&2
      exit 1
    fi
  done
  ;;
esac

if [[ "$RECORD" == "1" ]] || [[ "$STREAM" == "1" ]]; then
  if ! command -v wf-recorder &>/dev/null; then
    echo "Error: wf-recorder not found. Required for video recording/streaming." >&2
    exit 1
  fi
fi

# ffmpeg is required for combined record+stream mode (uses tee muxer)
if [[ "$RECORD" == "1" ]] && [[ "$STREAM" == "1" ]]; then
  if ! command -v ffmpeg &>/dev/null; then
    echo "Error: ffmpeg not found. Required for simultaneous recording and streaming." >&2
    exit 1
  fi
fi

if [[ "$STREAM" == "1" ]]; then
  if ! command -v "$PLAYER" &>/dev/null; then
    echo "Warning: $PLAYER not found. Streaming may not work." >&2
  fi
fi

# XDG_RUNTIME_DIR is required by Wayland compositors (Weston, Sway, Cage) for socket creation.
# On modern distros with systemd, this is typically /run/user/$UID.
# In containerized/nix shells or CI runners, it might not exist or TMPDIR might be set to
# a deeply nested path. Linux AF_UNIX sockets (sockaddr_un.sun_path) have a strict 108-byte
# limit; Sway IPC sockets ($XDG_RUNTIME_DIR/sway-ipc.<uid>.<pid>.sock) fail to bind if
# XDG_RUNTIME_DIR is too long (> 60 chars). Ensure a short directory in /tmp with 0700 permissions.
if [[ -z "${XDG_RUNTIME_DIR:-}" ]] || [[ ! -d "${XDG_RUNTIME_DIR:-}" ]] || [[ ${#XDG_RUNTIME_DIR} -gt 60 ]]; then
  export XDG_RUNTIME_DIR="$(mktemp -d /tmp/ah-wl-XXXXXX)"
  chmod 0700 "$XDG_RUNTIME_DIR"
  echo "Using short XDG_RUNTIME_DIR for UNIX socket length safety: $XDG_RUNTIME_DIR"
  CLEANUP_XDG=1
fi

# Create unique socket name to avoid conflicts in parallel test runs
# wlroots-based compositors (sway, cage) auto-generate socket names (wayland-0, wayland-1, etc.)
# Weston allows explicit socket naming via --socket flag
case "$COMPOSITOR" in
sway | cage)
  SOCKET="wayland-0" # Will be detected after startup
  ;;
weston)
  SOCKET="wayland-test-$$"
  ;;
esac

# Start the selected compositor
case "$COMPOSITOR" in
sway)
  if [[ "$USE_HEADLESS" == "1" ]]; then
    echo "Starting Sway compositor (headless) in $XDG_RUNTIME_DIR..."
  else
    echo "Starting Sway compositor (nested window) in $XDG_RUNTIME_DIR..."
  fi

  # Remember existing wayland sockets to detect which one Sway creates
  EXISTING_SOCKETS=$(ls "$XDG_RUNTIME_DIR"/wayland-* 2>/dev/null | grep -v '\.lock$' || true)

  # Start Sway with our custom config
  # WLR_BACKENDS=headless runs without physical display (when USE_HEADLESS=1)
  # Without WLR_BACKENDS, sway runs as a nested window on the current display
  # WLR_RENDERER=pixman uses software rendering (required for headless)
  # Sway auto-generates socket names (wayland-0, wayland-1, etc.)
  SWAY_LOG="$XDG_RUNTIME_DIR/sway.log"
  if [[ "$USE_HEADLESS" == "1" ]]; then
    WLR_BACKENDS=headless WLR_RENDERER=pixman sway --unsupported-gpu -c "$SWAY_CONFIG" >"$SWAY_LOG" 2>&1 &
  else
    # For windowed mode, sway runs as a nested Wayland client on the current display
    sway --unsupported-gpu -c "$SWAY_CONFIG" >"$SWAY_LOG" 2>&1 &
  fi
  COMPOSITOR_PID=$!

  # Wait for Sway to create its socket (up to 15 seconds)
  NEW_SOCKET=""
  for _ in {1..150}; do
    if ! kill -0 "$COMPOSITOR_PID" 2>/dev/null; then
      echo "ERROR: Sway process (PID $COMPOSITOR_PID) exited prematurely" >&2
      if [[ -f "$SWAY_LOG" ]]; then
        echo "--- sway log ---" >&2
        cat "$SWAY_LOG" >&2
      fi
      exit 1
    fi
    for sock in "$XDG_RUNTIME_DIR"/wayland-*; do
      [[ -e "$sock" ]] || continue
      [[ "$sock" == *.lock ]] && continue
      if ! echo "$EXISTING_SOCKETS" | grep -q "^${sock}$"; then
        NEW_SOCKET=$(basename "$sock")
        break 2
      fi
    done
    sleep 0.1
  done

  if [[ -z "$NEW_SOCKET" ]]; then
    # Fallback to wayland-0 if detection failed
    NEW_SOCKET="wayland-0"
  fi

  SOCKET="$NEW_SOCKET"
  echo "Sway created socket: $SOCKET"
  ;;

cage)
  if [[ "$USE_HEADLESS" == "1" ]]; then
    echo "Starting Cage compositor (headless kiosk mode) in $XDG_RUNTIME_DIR..."
    # Warning: Cage has issues with damage-based rendering in headless mode.
    # Recording may produce low framerates. Use Sway for recording instead.
    # See: docs/contributors/wayland-headless-recording-issue.md
    if [[ "$RECORD" == "1" ]] || [[ "$STREAM" == "1" ]]; then
      echo "Warning: Cage has low framerates in headless mode. Consider using Sway for recording." >&2
    fi
  else
    echo "Starting Cage compositor (nested window kiosk mode) in $XDG_RUNTIME_DIR..."
  fi

  # Remember existing wayland sockets to detect which one Cage creates
  EXISTING_SOCKETS=$(ls "$XDG_RUNTIME_DIR"/wayland-* 2>/dev/null | grep -v '\.lock$' || true)

  # Start Cage with -d (don't run a program) and a dummy process
  # WLR_BACKENDS=headless runs without physical display (when USE_HEADLESS=1)
  if [[ "$USE_HEADLESS" == "1" ]]; then
    WLR_BACKENDS=headless cage -d -- sh -c "sleep 3600" &>/dev/null &
  else
    cage -d -- sh -c "sleep 3600" &
  fi
  COMPOSITOR_PID=$!

  # Wait briefly for Cage to create its socket
  sleep 1

  # Find the new socket Cage created
  NEW_SOCKET=""
  for sock in "$XDG_RUNTIME_DIR"/wayland-*; do
    [[ -e "$sock" ]] || continue
    [[ "$sock" == *.lock ]] && continue
    if ! echo "$EXISTING_SOCKETS" | grep -q "^${sock}$"; then
      NEW_SOCKET=$(basename "$sock")
      break
    fi
  done

  if [[ -z "$NEW_SOCKET" ]]; then
    # Fallback to wayland-0 if detection failed
    NEW_SOCKET="wayland-0"
  fi

  SOCKET="$NEW_SOCKET"
  echo "Cage created socket: $SOCKET"
  ;;

weston)
  if [[ "$USE_HEADLESS" == "1" ]]; then
    echo "Starting Weston compositor (headless) on socket $SOCKET..."
    # Start Weston with headless backend
    # Note: Different Weston versions may use different backend names
    weston --backend=headless-backend.so --socket="$SOCKET" &>/dev/null &
  else
    echo "Starting Weston compositor (nested window) on socket $SOCKET..."
    # Start Weston as a nested Wayland window
    # wayland-backend.so runs Weston inside an existing Wayland session
    weston --backend=wayland-backend.so --socket="$SOCKET" &
  fi
  COMPOSITOR_PID=$!
  ;;
esac

# Set the Wayland display for child processes
export WAYLAND_DISPLAY="$SOCKET"

# Cleanup function
cleanup() {
  local exit_code=$?

  # Stop wf-recorder if running
  if [[ -n "${RECORDER_PID:-}" ]]; then
    echo "Stopping video recorder..."
    kill -INT "$RECORDER_PID" 2>/dev/null || true
    # Wait up to 5 seconds for graceful shutdown, then force kill
    for i in {1..50}; do
      if ! kill -0 "$RECORDER_PID" 2>/dev/null; then break; fi
      sleep 0.1
    done
    # Force kill if still running
    if kill -0 "$RECORDER_PID" 2>/dev/null; then
      echo "Force killing video recorder..."
      kill -9 "$RECORDER_PID" 2>/dev/null || true
    fi
    wait "$RECORDER_PID" 2>/dev/null || true
  fi

  # Stop streaming player if running
  if [[ -n "${STREAM_PID:-}" ]]; then
    kill "$STREAM_PID" 2>/dev/null || true
    wait "$STREAM_PID" 2>/dev/null || true
  fi

  # Stop compositor (Weston or Sway)
  if [[ -n "${COMPOSITOR_PID:-}" ]]; then
    echo "Stopping $COMPOSITOR (PID $COMPOSITOR_PID)..."
    # First try SIGTERM
    kill "$COMPOSITOR_PID" 2>/dev/null || true
    # Wait up to 3 seconds for graceful shutdown
    for i in {1..30}; do
      if ! kill -0 "$COMPOSITOR_PID" 2>/dev/null; then break; fi
      sleep 0.1
    done
    # Force kill if still running
    if kill -0 "$COMPOSITOR_PID" 2>/dev/null; then
      echo "Force killing $COMPOSITOR..."
      kill -9 "$COMPOSITOR_PID" 2>/dev/null || true
    fi
    wait "$COMPOSITOR_PID" 2>/dev/null || true
  fi

  # Clean up XDG_RUNTIME_DIR if we created it
  if [[ "${CLEANUP_XDG:-0}" == "1" ]]; then
    rm -rf "$XDG_RUNTIME_DIR"
  fi

  # Report recording location
  if [[ -n "${VIDEO_FILE:-}" ]] && [[ -f "$VIDEO_FILE" ]]; then
    echo "Recording saved: $VIDEO_FILE"
    if command -v ffprobe &>/dev/null; then
      DURATION=$(ffprobe -v error -show_entries format=duration -of default=noprint_wrappers=1:nokey=1 "$VIDEO_FILE" 2>/dev/null || echo "unknown")
      SIZE=$(du -h "$VIDEO_FILE" | cut -f1)
      echo "  Duration: ${DURATION}s, Size: $SIZE"
    fi
  fi

  exit $exit_code
}

trap cleanup EXIT

# Wait for compositor to be ready (up to 30 seconds for software rendering under load)
echo "Waiting for $COMPOSITOR to be ready on $WAYLAND_DISPLAY..."
for i in {1..300}; do
  if [[ -n "${COMPOSITOR_PID:-}" ]] && ! kill -0 "$COMPOSITOR_PID" 2>/dev/null; then
    echo "ERROR: $COMPOSITOR process (PID $COMPOSITOR_PID) exited prematurely" >&2
    break
  fi
  if wayland-info &>/dev/null 2>&1; then
    echo "$COMPOSITOR is ready on socket $SOCKET"
    break
  fi
  sleep 0.1
done

# Final check to ensure compositor is actually ready - fail early with clear error message
# rather than letting tests fail cryptically with "can't connect to Wayland display" errors
if ! wayland-info &>/dev/null 2>&1; then
  echo "ERROR: $COMPOSITOR did not become ready on $WAYLAND_DISPLAY" >&2
  if [[ -f "${SWAY_LOG:-}" ]]; then
    echo "--- sway log ---" >&2
    cat "$SWAY_LOG" >&2
  fi
  exit 1
fi

# Force Wayland mode for applications that support multiple display backends
# This ensures GUI applications use Wayland instead of attempting X11
export XDG_SESSION_TYPE=wayland
unset DISPLAY

# Build player command line arguments
# For mpv: use --no-config for deterministic behavior (no user config surprises in CI)
PLAYER_ARGS="--no-terminal"
if [[ "$PLAYER" == "mpv" ]]; then
  PLAYER_ARGS="--no-config --no-terminal"
fi

# Start video capture if requested
# NOTE: Wayland recording uses wf-recorder with wlr-screencopy protocol.
# Sway headless provides an active render loop needed for frame capture, but
# framerates may be lower than X11 (Xvfb) due to damage-based rendering.
# For higher framerates, use X11/Xvfb testing with xvfb-run-test.sh --record.

if [[ "$RECORD" == "1" ]] && [[ "$STREAM" == "1" ]]; then
  # Both recording and streaming
  mkdir -p "$RECORDING_DIR"
  VIDEO_FILE="$RECORDING_DIR/wayland-test-$(date +%Y%m%d-%H%M%S).mp4"
  echo "Recording to $VIDEO_FILE and streaming to $PLAYER..."

  # Use wf-recorder to output to stdout in matroska format, then use ffmpeg tee muxer
  # to split the stream to both a file (MP4) and the player (mpegts)
  wf-recorder -f - -c h264 -m matroska 2>/dev/null |
    ffmpeg -f matroska -i pipe:0 \
      -c:v copy -f tee "[f=mp4]$VIDEO_FILE|[f=mpegts]pipe:1" 2>/dev/null |
    $PLAYER $PLAYER_ARGS - &
  RECORDER_PID=$!
  STREAM_PID=$RECORDER_PID

elif [[ "$RECORD" == "1" ]]; then
  # Recording only
  mkdir -p "$RECORDING_DIR"
  VIDEO_FILE="$RECORDING_DIR/wayland-test-$(date +%Y%m%d-%H%M%S).mp4"
  echo "Recording to $VIDEO_FILE..."

  wf-recorder -f "$VIDEO_FILE" &>/dev/null &
  RECORDER_PID=$!

elif [[ "$STREAM" == "1" ]]; then
  # Streaming only
  echo "Streaming to $PLAYER..."

  # Use wf-recorder to output to stdout in matroska format, then pipe to mpv
  # mpv can handle matroska container directly
  wf-recorder -f - -c h264 -m matroska 2>/dev/null |
    $PLAYER $PLAYER_ARGS - &
  STREAM_PID=$!
fi

# Give video capture a moment to start
if [[ "$RECORD" == "1" ]] || [[ "$STREAM" == "1" ]]; then
  sleep 0.5
fi

# Run the command
echo "Running: $*"
echo "---"
"$@"
