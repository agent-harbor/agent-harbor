#!/usr/bin/env bash
# Copyright 2025 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# e2e_linux_screenshot_recording_pipeline
# ----------------------------------------
# Integration test for M2.e: Capture a screenshot, record video, and assert
# that PNG and MP4 artifacts match the fixture contract.

set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd "$SCRIPT_DIR/../.." && pwd)"
TARGET_ROOT="${CARGO_TARGET_DIR:-$REPO_ROOT/target}"

echo "=== e2e_linux_screenshot_recording_pipeline ==="

# Only run on Linux
if [[ "$(uname -s)" != "Linux" ]]; then
  echo "SKIP: This test only runs on Linux"
  exit 0
fi

# Check prerequisites
for cmd in jq; do
  if ! command -v "$cmd" &>/dev/null; then
    echo "SKIP: missing prerequisite: $cmd"
    exit 0
  fi
done

# Need grim for screenshots, ffprobe for dimension/duration validation
for cmd in grim ffprobe; do
  if ! command -v "$cmd" &>/dev/null; then
    echo "SKIP: missing prerequisite: $cmd"
    exit 0
  fi
done

# Need wf-recorder or ffmpeg for recording
HAS_RECORDER=false
if command -v wf-recorder &>/dev/null; then
  HAS_RECORDER=true
elif command -v ffmpeg &>/dev/null; then
  HAS_RECORDER=true
fi

# Check for a running Wayland compositor
if [[ -z "${WAYLAND_DISPLAY:-}" ]]; then
  if ! command -v sway &>/dev/null; then
    echo "SKIP: No Wayland compositor and sway not available"
    exit 0
  fi
fi

# -----------------------------------------------------------------------
# Build the CLI
# -----------------------------------------------------------------------
echo "==> Building ah CLI..."
cargo build -p ah-cli --quiet 2>/dev/null || cargo build -p ah-cli
AH="$TARGET_ROOT/debug/ah"

# -----------------------------------------------------------------------
# Set up infrastructure and cleanup
# -----------------------------------------------------------------------
OUTPUT_DIR="$(mktemp -d)"
SWAY_PID=""
FIXTURE_PID=""
cleanup() {
  [ -n "$FIXTURE_PID" ] && kill "$FIXTURE_PID" 2>/dev/null || true
  [ -n "$SWAY_PID" ] && kill "$SWAY_PID" 2>/dev/null || true
  rm -rf "$OUTPUT_DIR"
}
trap cleanup EXIT

# Start headless sway if needed
if [[ -z "${WAYLAND_DISPLAY:-}" ]]; then
  echo "==> Starting headless sway..."
  WLR_BACKENDS=headless sway &
  SWAY_PID=$!
  for i in $(seq 1 30); do
    SOCK=$(find "${XDG_RUNTIME_DIR:-/run/user/$(id -u)}" -name 'wayland-*' -type s 2>/dev/null | head -1)
    if [[ -n "$SOCK" ]]; then
      WAYLAND_DISPLAY=$(basename "$SOCK")
      export WAYLAND_DISPLAY
      break
    fi
    sleep 0.5
  done
  if [[ -z "${WAYLAND_DISPLAY:-}" ]]; then
    echo "SKIP: Could not start headless sway"
    exit 0
  fi
  echo "  sway running (PID=$SWAY_PID, WAYLAND_DISPLAY=$WAYLAND_DISPLAY)"
fi

# Launch a GTK fixture for visual content
if command -v python3 &>/dev/null; then
  echo "==> Launching GTK fixture..."
  python3 -c "
import gi
gi.require_version('Gtk', '3.0')
from gi.repository import Gtk, GLib

win = Gtk.Window(title='Screenshot Test Fixture')
win.set_default_size(640, 480)
label = Gtk.Label(label='Screenshot and Recording Test')
win.add(label)
win.show_all()
GLib.timeout_add_seconds(120, Gtk.main_quit)
Gtk.main()
" &
  FIXTURE_PID=$!
  sleep 2
  echo "  GTK fixture running (PID=$FIXTURE_PID)"
fi

# -----------------------------------------------------------------------
# Step 1: Capture a screenshot
# -----------------------------------------------------------------------
SCREENSHOT_PATH="$OUTPUT_DIR/test-screenshot.png"
echo "==> Step 1: Capturing screenshot..."
SCREENSHOT_OUTPUT=$("$AH" desktop screenshot --json --output "$SCREENSHOT_PATH" 2>&1) || {
  echo "FAIL: screenshot command exited with error"
  echo "$SCREENSHOT_OUTPUT"
  exit 1
}

# Validate JSON output
if ! echo "$SCREENSHOT_OUTPUT" | jq . >/dev/null 2>&1; then
  echo "FAIL: screenshot output is not valid JSON"
  echo "$SCREENSHOT_OUTPUT"
  exit 1
fi
echo "  screenshot output is valid JSON"

# Assert the PNG file exists
if [[ ! -f "$SCREENSHOT_PATH" ]]; then
  echo "FAIL: screenshot file does not exist at $SCREENSHOT_PATH"
  exit 1
fi
echo "  screenshot file exists"

# Assert non-zero size
SCREENSHOT_SIZE=$(stat -c%s "$SCREENSHOT_PATH" 2>/dev/null || stat -f%z "$SCREENSHOT_PATH" 2>/dev/null)
if [[ "$SCREENSHOT_SIZE" -lt 100 ]]; then
  echo "FAIL: screenshot is suspiciously small ($SCREENSHOT_SIZE bytes)"
  exit 1
fi
echo "  screenshot size: $SCREENSHOT_SIZE bytes"

# Validate dimensions via ffprobe
WIDTH=$(ffprobe -v error -select_streams v:0 -show_entries stream=width -of csv=p=0 "$SCREENSHOT_PATH" 2>/dev/null || echo "0")
HEIGHT=$(ffprobe -v error -select_streams v:0 -show_entries stream=height -of csv=p=0 "$SCREENSHOT_PATH" 2>/dev/null || echo "0")
if [[ "$WIDTH" -gt 0 && "$HEIGHT" -gt 0 ]]; then
  echo "  screenshot dimensions: ${WIDTH}x${HEIGHT}"
else
  echo "FAIL: could not read valid screenshot dimensions via ffprobe (got ${WIDTH}x${HEIGHT})"
  exit 1
fi

# -----------------------------------------------------------------------
# Step 2: Record video (if recording tools available)
# -----------------------------------------------------------------------
if [[ "$HAS_RECORDER" == "true" ]]; then
  RECORDING_PATH="$OUTPUT_DIR/test-recording.mp4"
  echo "==> Step 2: Recording video (3 seconds)..."
  RECORD_OUTPUT=$("$AH" desktop record --duration 3 --output "$RECORDING_PATH" --json 2>&1) || {
    echo "FAIL: record command exited with error"
    echo "$RECORD_OUTPUT"
    exit 1
  }

  # Validate JSON output
  if ! echo "$RECORD_OUTPUT" | jq . >/dev/null 2>&1; then
    echo "FAIL: record output is not valid JSON"
    echo "$RECORD_OUTPUT"
    exit 1
  fi
  echo "  record output is valid JSON"

  # Assert the MP4 file exists
  if [[ ! -f "$RECORDING_PATH" ]]; then
    echo "FAIL: recording file does not exist at $RECORDING_PATH"
    exit 1
  fi
  echo "  recording file exists"

  # Assert non-zero size
  RECORDING_SIZE=$(stat -c%s "$RECORDING_PATH" 2>/dev/null || stat -f%z "$RECORDING_PATH" 2>/dev/null)
  if [[ "$RECORDING_SIZE" -lt 100 ]]; then
    echo "FAIL: recording is suspiciously small ($RECORDING_SIZE bytes)"
    exit 1
  fi
  echo "  recording size: $RECORDING_SIZE bytes"

  # Validate video duration and dimensions via ffprobe
  DURATION=$(ffprobe -v error -show_entries format=duration -of csv=p=0 "$RECORDING_PATH" 2>/dev/null || echo "0")
  VID_WIDTH=$(ffprobe -v error -select_streams v:0 -show_entries stream=width -of csv=p=0 "$RECORDING_PATH" 2>/dev/null || echo "0")
  VID_HEIGHT=$(ffprobe -v error -select_streams v:0 -show_entries stream=height -of csv=p=0 "$RECORDING_PATH" 2>/dev/null || echo "0")

  if [[ "$VID_WIDTH" -gt 0 && "$VID_HEIGHT" -gt 0 ]]; then
    echo "  recording dimensions: ${VID_WIDTH}x${VID_HEIGHT}"
  else
    echo "FAIL: could not read valid recording dimensions (got ${VID_WIDTH}x${VID_HEIGHT})"
    exit 1
  fi

  # Duration should be at least 2 seconds (allowing some tolerance for 3-second recording)
  if [[ $(echo "$DURATION >= 2.0" | bc -l 2>/dev/null || echo "0") == "1" ]]; then
    echo "  recording duration: ${DURATION}s (>= 2s as expected)"
  else
    echo "FAIL: recording duration ${DURATION}s is less than expected 2s minimum"
    exit 1
  fi
else
  echo "==> Step 2: SKIP recording test (no wf-recorder or ffmpeg)"
fi

echo ""
echo "PASS: Screenshot and recording pipeline produced valid artifacts"
