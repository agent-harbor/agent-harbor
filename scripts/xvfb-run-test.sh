#!/usr/bin/env bash
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

# xvfb-run-test.sh - Run commands in a virtual X11 display (Xvfb)
#
# This script starts an Xvfb (X Virtual Framebuffer) server, sets DISPLAY to point
# to it, and runs the provided command. The Xvfb server is automatically cleaned up
# when the command finishes.
#
# Usage:
#   ./scripts/xvfb-run-test.sh <command> [args...]
#   ./scripts/xvfb-run-test.sh --record <command> [args...]
#   ./scripts/xvfb-run-test.sh --stream <command> [args...]
#   ./scripts/xvfb-run-test.sh --record --stream <command> [args...]
#
# Options:
#   --record    Record the X11 display to a video file (MP4)
#   --stream    Stream the X11 display to a video player (mpv)
#
# Environment variables:
#   HEADLESS_GUI_RECORD=1          Enable video recording (same as --record)
#   HEADLESS_GUI_STREAM=1          Enable video streaming (same as --stream)
#   HEADLESS_GUI_RECORDING_DIR     Directory for recordings (default: target/test-recordings)
#   HEADLESS_GUI_PLAYER            Video player for streaming (default: mpv)
#   HEADLESS_GUI_RESOLUTION        Display resolution (default: 1920x1080)
#   HEADLESS_GUI_DEPTH             Color depth (default: 24)
#   HEADLESS_GUI_FRAMERATE         Video framerate (default: 30)
#
# Examples:
#   # Run xdpyinfo to verify Xvfb works
#   ./scripts/xvfb-run-test.sh xdpyinfo
#
#   # Run cargo test with Xvfb
#   ./scripts/xvfb-run-test.sh cargo test --package ah-mux test_kitty
#
#   # Run with video recording
#   ./scripts/xvfb-run-test.sh --record cargo test --package ah-mux test_kitty
#
#   # Run with video streaming (live view)
#   HEADLESS_GUI_STREAM=1 ./scripts/xvfb-run-test.sh cargo test --package ah-mux test_kitty

set -euo pipefail

# Select this checkout's test snapshots daemon (and the worktree-isolated state
# paths): a test selects it itself, the dev shell does not
# (specs/FS-Snapshots/FS-Snapshots-Overview.md § "Development Mode").
export AH_DEV_MODE=1

# Configuration with defaults
RESOLUTION="${HEADLESS_GUI_RESOLUTION:-1920x1080}"
DEPTH="${HEADLESS_GUI_DEPTH:-24}"
FRAMERATE="${HEADLESS_GUI_FRAMERATE:-30}"
RECORDING_DIR="${HEADLESS_GUI_RECORDING_DIR:-target/test-recordings}"
PLAYER="${HEADLESS_GUI_PLAYER:-mpv}"

# Parse options
RECORD="${HEADLESS_GUI_RECORD:-0}"
STREAM="${HEADLESS_GUI_STREAM:-0}"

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
  --)
    shift
    break
    ;;
  -*)
    echo "Unknown option: $1" >&2
    echo "Usage: $0 [--record] [--stream] [--] <command> [args...]" >&2
    exit 1
    ;;
  *)
    break
    ;;
  esac
done

if [[ $# -eq 0 ]]; then
  echo "Usage: $0 [--record] [--stream] [--] <command> [args...]" >&2
  exit 1
fi

# Check if we're on Linux (Xvfb is Linux-only)
if [[ "$(uname -s)" != "Linux" ]]; then
  echo "Warning: Xvfb is only available on Linux. Running command directly." >&2
  export AH_XVFB_AVAILABLE=0
  exec "$@"
fi

# Check if Xvfb binary is available
if ! command -v Xvfb &>/dev/null; then
  echo "Warning: Xvfb not found in PATH. Running command without X11 display." >&2
  echo "   GUI tests will be skipped. To enable, ensure xorg.xorgserver is in your nix dev shell." >&2
  export AH_XVFB_AVAILABLE=0
  exec "$@"
fi

# Quick smoke test: verify Xvfb can actually start
# This catches MicroVM/container environments where the binary exists but can't run
_smoke_test_xvfb() {
  local test_display=":$((200 + RANDOM % 50))"
  local xvfb_pid

  # Try to start Xvfb briefly
  if Xvfb "$test_display" -screen 0 640x480x24 -nolisten tcp &>/dev/null & then
    xvfb_pid=$!
    sleep 0.3

    # Check if it's still running
    if kill -0 "$xvfb_pid" 2>/dev/null; then
      kill "$xvfb_pid" 2>/dev/null || true
      wait "$xvfb_pid" 2>/dev/null || true
      return 0 # Xvfb works
    fi
  fi
  return 1 # Xvfb failed
}

if ! _smoke_test_xvfb; then
  echo "Warning: Xvfb binary found but failed to start. Running command without X11 display." >&2
  echo "   This may be expected in MicroVM or containerized environments." >&2
  echo "   GUI tests will be skipped." >&2
  export AH_XVFB_AVAILABLE=0
  exec "$@"
fi

# Xvfb is available and working
export AH_XVFB_AVAILABLE=1

# Verify recording/streaming tools if needed
if [[ "$RECORD" == "1" ]] || [[ "$STREAM" == "1" ]]; then
  if ! command -v ffmpeg &>/dev/null; then
    echo "Error: ffmpeg not found. Required for video recording/streaming." >&2
    exit 1
  fi
fi

if [[ "$STREAM" == "1" ]]; then
  if ! command -v "$PLAYER" &>/dev/null; then
    echo "Warning: $PLAYER not found. Streaming may not work." >&2
  fi
fi

# ── GL / display environment (must be set BEFORE Xvfb starts) ─────────────
# Xvfb loads the GLX server extension at startup.  Without the correct
# LD_LIBRARY_PATH pointing at mesa, the GLX module is missing and clients
# (like kitty) get "GLX extension not found".

# Force X11 mode for applications that support multiple display backends.
# This ensures GUI applications use X11 instead of attempting Wayland.
export XDG_SESSION_TYPE=x11
export KITTY_DISABLE_WAYLAND=1
# GTK3/GDK needs an explicit backend hint under Xvfb; without it, GDK's
# automatic backend detection fails to connect to the virtual display and
# GTK apps (e.g. tilix) exit with "cannot open display".
export GDK_BACKEND=x11
unset WAYLAND_DISPLAY

# Prevent kitty-specific rendering quirks from leaking into test processes.
# When a developer runs tests from a kitty terminal, TERM=xterm-kitty and
# KITTY_WINDOW_ID are inherited. Code that detects kitty (e.g. logo glyph
# selection in ah-tui) would produce different output, making snapshot tests
# non-deterministic across terminal emulators. Under Xvfb there is no real
# kitty instance, so these variables are meaningless.
unset KITTY_WINDOW_ID
unset KITTY_PID

# Enable software OpenGL rendering for Xvfb (no hardware GPU).
# Kitty requires OpenGL 3.1 — mesa's llvmpipe provides this via LIBGL_ALWAYS_SOFTWARE.
# See: https://www.mesa3d.org/envvars.html
export LIBGL_ALWAYS_SOFTWARE=1

# Ensure mesa driver paths are set for software GL rendering.
# The nix devshell exports these in its shellHook, but direnv caching may not
# propagate them to subprocesses (the direnv cache may predate the export).
# Resolve from the nix store as a reliable fallback.
if [[ -z "${LIBGL_DRIVERS_PATH:-}" ]]; then
  _mesa_dri=$(ls -d /nix/store/*-mesa-*/lib/dri 2>/dev/null | head -1)
  if [[ -n "$_mesa_dri" ]]; then
    export LIBGL_DRIVERS_PATH="$_mesa_dri"
    _mesa_lib=$(dirname "$_mesa_dri")
    _libglvnd_lib=$(dirname "$(ls /nix/store/*-libglvnd-*/lib/libGL.so.1 2>/dev/null | head -1)")
    export LD_LIBRARY_PATH="${_mesa_lib}:${_libglvnd_lib:+$_libglvnd_lib:}${LD_LIBRARY_PATH:-}"
    echo "Resolved mesa GL paths: LIBGL_DRIVERS_PATH=$LIBGL_DRIVERS_PATH"
  fi
fi

# Find a free display number starting from a random offset in 99-150 range
# This reduces collision probability in multi-job environments on the same host.
# We check both the lock file and the Unix socket to handle cases where X crashed
# and left behind orphaned sockets.
DISPLAY_START=$((99 + RANDOM % 52))
DISPLAY_NUM=$DISPLAY_START
while [ -e "/tmp/.X${DISPLAY_NUM}-lock" ] || [ -e "/tmp/.X11-unix/X${DISPLAY_NUM}" ]; do
  DISPLAY_NUM=$((DISPLAY_NUM + 1))
  if [[ $DISPLAY_NUM -gt 200 ]]; then
    # Wrap around and try from 99 up to our starting point
    DISPLAY_NUM=99
  fi
  if [[ $DISPLAY_NUM -eq $DISPLAY_START ]]; then
    echo "Error: Could not find a free display number (tried :99-:200)" >&2
    exit 1
  fi
done

echo "Starting Xvfb on display :$DISPLAY_NUM with resolution ${RESOLUTION}x${DEPTH}..."

# Start Xvfb with -nolisten tcp to avoid exposing a TCP X server (security best practice)
Xvfb ":$DISPLAY_NUM" -screen 0 "${RESOLUTION}x${DEPTH}" -nolisten tcp &
XVFB_PID=$!

# Set the display for child processes
export DISPLAY=":$DISPLAY_NUM"

# WezTerm honors WEZTERM_UNIX_SOCKET for its mux-server endpoint, but still
# takes a singleton pid-file lock below XDG_RUNTIME_DIR. Give WezTerm both a
# private socket and a private child-only runtime namespace without changing
# the wrapper's XDG_RUNTIME_DIR, which is also the discovery namespace for
# unrelated services such as AgentHarborFS.
_runtime_parent="${XDG_RUNTIME_DIR:-${TMPDIR:-/tmp}}"
if [[ ! -d "$_runtime_parent" ]] || [[ ! -w "$_runtime_parent" ]]; then
  _runtime_parent="${TMPDIR:-/tmp}"
fi
XVFB_WEZTERM_RUNTIME_DIR=$(mktemp -d "${_runtime_parent%/}/agent-harbor-xvfb-wezterm.XXXXXXXX")
chmod 700 "$XVFB_WEZTERM_RUNTIME_DIR"
XVFB_WEZTERM_UNIX_SOCKET="$XVFB_WEZTERM_RUNTIME_DIR/srv.sock"
export WEZTERM_UNIX_SOCKET="$XVFB_WEZTERM_UNIX_SOCKET"
export WEZTERM_TEST_RUNTIME_ROOT="$XVFB_WEZTERM_RUNTIME_DIR"

# Detached wezterm-mux-server processes outlive the command that spawned them.
# On Linux, /proc preserves the environment with which each process started,
# so the private socket is a reliable ownership boundary. Never use a global
# pkill here: nested wrappers run concurrently with ah-mux tests.
cleanup_owned_wezterm_mux_servers() {
  local comm_path pid process_socket process_runtime_root
  local -a owned_pids=()

  # `pgrep` asks procps to inspect every process. A completely unrelated task
  # stuck in an uninterruptible kernel memory operation can make that global
  # scan block forever while reading its address space, which in turn strands
  # Xvfb and prevents an otherwise completed test command from returning.
  # Linux exposes the truncated process name through `/proc/<pid>/comm`
  # without reading process memory, so enumerate that narrow field directly.
  for comm_path in /proc/[0-9]*/comm; do
    [[ -r "$comm_path" ]] || continue
    [[ "$(<"$comm_path")" == "wezterm-mux-ser" ]] || continue
    pid=${comm_path#/proc/}
    pid=${pid%/comm}
    [[ -r "/proc/$pid/environ" ]] || continue
    process_socket=$(tr '\0' '\n' <"/proc/$pid/environ" 2>/dev/null |
      sed -n 's/^WEZTERM_UNIX_SOCKET=//p' | tail -n 1)
    process_runtime_root=$(tr '\0' '\n' <"/proc/$pid/environ" 2>/dev/null |
      sed -n 's/^WEZTERM_TEST_RUNTIME_ROOT=//p' | tail -n 1)
    if [[ "$process_socket" == "$XVFB_WEZTERM_UNIX_SOCKET" ||
      "$process_runtime_root" == "$XVFB_WEZTERM_RUNTIME_DIR" ]]; then
      owned_pids+=("$pid")
    fi
  done

  if ((${#owned_pids[@]} == 0)); then
    return
  fi

  kill "${owned_pids[@]}" 2>/dev/null || true
  for _ in {1..20}; do
    local -a alive_pids=()
    for pid in "${owned_pids[@]}"; do
      if kill -0 "$pid" 2>/dev/null; then
        alive_pids+=("$pid")
      fi
    done
    if ((${#alive_pids[@]} == 0)); then
      return
    fi
    owned_pids=("${alive_pids[@]}")
    sleep 0.05
  done

  kill -KILL "${owned_pids[@]}" 2>/dev/null || true
}

# Cleanup function
cleanup() {
  local exit_code=$?

  # Stop ffmpeg if running
  if [[ -n "${FFMPEG_PID:-}" ]]; then
    echo "Stopping video capture..."
    kill -INT "$FFMPEG_PID" 2>/dev/null || true
    wait "$FFMPEG_PID" 2>/dev/null || true
  fi

  # Stop streaming player if running
  if [[ -n "${STREAM_PID:-}" ]]; then
    kill "$STREAM_PID" 2>/dev/null || true
    wait "$STREAM_PID" 2>/dev/null || true
  fi

  # Stop only WezTerm mux servers owned by this wrapper invocation. The
  # --daemonize flag detaches them from the test command, so explicit cleanup
  # is still required even though their socket directory is private.
  cleanup_owned_wezterm_mux_servers
  rm -rf "$XVFB_WEZTERM_RUNTIME_DIR"

  # Stop Xvfb
  if [[ -n "${XVFB_PID:-}" ]]; then
    echo "Stopping Xvfb (PID $XVFB_PID)..."
    kill "$XVFB_PID" 2>/dev/null || true
    wait "$XVFB_PID" 2>/dev/null || true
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

# Wait for Xvfb to be ready (up to 30 seconds).
# Under heavy parallel test load (full workspace rebuild + thousands of tests),
# Xvfb startup latency can spike past the original 5s budget. We poll
# fast (every 100ms) so a quiet host still proceeds quickly.
echo "Waiting for Xvfb to be ready..."
for i in {1..300}; do
  if xdpyinfo &>/dev/null 2>&1; then
    echo "Xvfb is ready on display :$DISPLAY_NUM"
    break
  fi
  # If Xvfb has already exited, no amount of waiting will help — bail
  # immediately with the failure mode rather than the deadline expiring.
  if ! kill -0 "$XVFB_PID" 2>/dev/null; then
    echo "ERROR: Xvfb (PID $XVFB_PID) exited before becoming ready" >&2
    exit 1
  fi
  sleep 0.1
done

# Final check to ensure Xvfb is actually ready - fail early with clear error message
# rather than letting tests fail cryptically with "can't open display" errors
if ! xdpyinfo &>/dev/null 2>&1; then
  echo "ERROR: Xvfb did not become ready on $DISPLAY after 30s" >&2
  exit 1
fi

# Build player command line arguments
# For mpv: use --no-config for deterministic behavior (no user config surprises in CI)
PLAYER_ARGS="--no-terminal"
if [[ "$PLAYER" == "mpv" ]]; then
  PLAYER_ARGS="--no-config --no-terminal"
fi

# Start video capture if requested
if [[ "$RECORD" == "1" ]] && [[ "$STREAM" == "1" ]]; then
  # Both recording and streaming
  mkdir -p "$RECORDING_DIR"
  VIDEO_FILE="$RECORDING_DIR/test-$(date +%Y%m%d-%H%M%S).mp4"
  echo "Recording to $VIDEO_FILE and streaming to $PLAYER..."

  # Use tee muxer to output to both file and pipe
  ffmpeg -f x11grab -video_size "$RESOLUTION" -framerate "$FRAMERATE" -i "$DISPLAY" \
    -c:v libx264 -preset ultrafast -tune zerolatency \
    -f tee "[f=mp4]$VIDEO_FILE|[f=mpegts]pipe:1" 2>/dev/null |
    $PLAYER $PLAYER_ARGS - &
  FFMPEG_PID=$!
  STREAM_PID=$FFMPEG_PID

elif [[ "$RECORD" == "1" ]]; then
  # Recording only
  mkdir -p "$RECORDING_DIR"
  VIDEO_FILE="$RECORDING_DIR/test-$(date +%Y%m%d-%H%M%S).mp4"
  FFMPEG_LOG="$RECORDING_DIR/ffmpeg-$(date +%Y%m%d-%H%M%S).log"
  echo "Recording to $VIDEO_FILE..."

  ffmpeg -f x11grab -video_size "$RESOLUTION" -framerate "$FRAMERATE" -i "$DISPLAY" \
    -c:v libx264 -preset ultrafast -pix_fmt yuv420p \
    "$VIDEO_FILE" 2>"$FFMPEG_LOG" &
  FFMPEG_PID=$!

elif [[ "$STREAM" == "1" ]]; then
  # Streaming only
  echo "Streaming to $PLAYER..."

  ffmpeg -f x11grab -video_size "$RESOLUTION" -framerate "$FRAMERATE" -i "$DISPLAY" \
    -c:v libx264 -preset ultrafast -tune zerolatency \
    -f mpegts pipe:1 2>/dev/null |
    $PLAYER $PLAYER_ARGS - &
  STREAM_PID=$!
fi

# Give video capture a moment to start and verify it's running
if [[ "$RECORD" == "1" ]] || [[ "$STREAM" == "1" ]]; then
  sleep 0.5
  # Check if ffmpeg is still running (it may have failed to start)
  if [[ -n "${FFMPEG_PID:-}" ]] && ! kill -0 "$FFMPEG_PID" 2>/dev/null; then
    echo "ERROR: ffmpeg failed to start. Check log: ${FFMPEG_LOG:-'(no log)'}" >&2
    if [[ -n "${FFMPEG_LOG:-}" ]] && [[ -f "$FFMPEG_LOG" ]]; then
      echo "--- ffmpeg log ---" >&2
      cat "$FFMPEG_LOG" >&2
      echo "--- end ffmpeg log ---" >&2
    fi
    exit 1
  fi
fi

# Run the command
echo "Running: $*"
echo "---"
"$@"
