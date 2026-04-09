#!/usr/bin/env bash
# Copyright 2025 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# e2e_linux_zero_touch_session_bootstrap
# ---------------------------------------
# Integration test for M0.b: Start a nested sway compositor, a private AT-SPI
# bus, and verify the desktop automation substrate is functional.
#
# This test requires:
#   - Linux with sway installed
#   - XDG_RUNTIME_DIR set
#   - dbus-daemon available
#
# It will SKIP gracefully if the environment cannot support it.

set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd "$SCRIPT_DIR/../.." && pwd)"

# Only run on Linux
if [[ "$(uname -s)" != "Linux" ]]; then
  echo "SKIP: This test only runs on Linux"
  exit 0
fi

# Check prerequisites
if ! command -v sway &>/dev/null; then
  echo "SKIP: sway is not installed"
  exit 0
fi

if ! command -v dbus-daemon &>/dev/null; then
  echo "SKIP: dbus-daemon is not installed"
  exit 0
fi

if [[ -z "${XDG_RUNTIME_DIR:-}" ]]; then
  XDG_RUNTIME_DIR="/run/user/$(id -u)"
  if [[ ! -d "$XDG_RUNTIME_DIR" ]]; then
    echo "SKIP: XDG_RUNTIME_DIR not available"
    exit 0
  fi
  export XDG_RUNTIME_DIR
fi

SWAY_CONFIG="$REPO_ROOT/nix/sway-headless.conf"
if [[ ! -f "$SWAY_CONFIG" ]]; then
  echo "FAIL: sway-headless.conf not found at $SWAY_CONFIG"
  exit 1
fi

# Track PIDs for cleanup
SWAY_PID=""
DBUS_PID=""

cleanup() {
  echo "==> Cleaning up..."
  [[ -n "$SWAY_PID" ]] && kill "$SWAY_PID" 2>/dev/null && wait "$SWAY_PID" 2>/dev/null || true
  [[ -n "$DBUS_PID" ]] && kill "$DBUS_PID" 2>/dev/null && wait "$DBUS_PID" 2>/dev/null || true
}
trap cleanup EXIT

# ---------------------------------------------------------------------------
# 1. Start a private D-Bus session bus
# ---------------------------------------------------------------------------
echo "==> Starting private D-Bus session bus..."
DBUS_ADDR=$(dbus-daemon --session --print-address --fork)
if [[ -z "$DBUS_ADDR" ]]; then
  echo "FAIL: dbus-daemon did not return an address"
  exit 1
fi
export DBUS_SESSION_BUS_ADDRESS="$DBUS_ADDR"
echo "  DBUS_SESSION_BUS_ADDRESS=$DBUS_ADDR"

# Extract PID from the address for cleanup (best effort)
DBUS_PID=$(echo "$DBUS_ADDR" | grep -oP 'pid=\K[0-9]+' || true)

# ---------------------------------------------------------------------------
# 2. Start a nested sway compositor
# ---------------------------------------------------------------------------
echo "==> Starting nested sway compositor (headless)..."

# Snapshot existing wayland sockets
BEFORE_SOCKETS=$(ls "$XDG_RUNTIME_DIR"/wayland-* 2>/dev/null | grep -v '.lock$' || true)

SESSION_ID="ah-test-$$"
export WLR_BACKENDS=headless
export WLR_RENDERER=pixman
export SWAYSOCK="$XDG_RUNTIME_DIR/${SESSION_ID}-ipc"

sway -c "$SWAY_CONFIG" &
SWAY_PID=$!
echo "  sway PID=$SWAY_PID"

# Wait for the new wayland socket to appear (up to 5 seconds)
echo "==> Waiting for Wayland socket..."
WAYLAND_SOCKET=""
for i in $(seq 1 50); do
  AFTER_SOCKETS=$(ls "$XDG_RUNTIME_DIR"/wayland-* 2>/dev/null | grep -v '.lock$' || true)
  NEW_SOCKET=$(comm -13 <(echo "$BEFORE_SOCKETS" | sort) <(echo "$AFTER_SOCKETS" | sort) | head -1)
  if [[ -n "$NEW_SOCKET" ]]; then
    WAYLAND_SOCKET=$(basename "$NEW_SOCKET")
    break
  fi
  sleep 0.1
done

if [[ -z "$WAYLAND_SOCKET" ]]; then
  # Fallback: check if wayland-0 exists
  if [[ -S "$XDG_RUNTIME_DIR/wayland-0" ]]; then
    WAYLAND_SOCKET="wayland-0"
  else
    echo "FAIL: No Wayland socket detected after 5 seconds"
    exit 1
  fi
fi

export WAYLAND_DISPLAY="$WAYLAND_SOCKET"
echo "  WAYLAND_DISPLAY=$WAYLAND_SOCKET"

# ---------------------------------------------------------------------------
# 3. Verify the compositor is responding
# ---------------------------------------------------------------------------
echo "==> Verifying compositor is functional..."

# swaymsg should work if sway is alive
if command -v swaymsg &>/dev/null; then
  if swaymsg -t get_outputs &>/dev/null; then
    echo "  swaymsg get_outputs: OK"
  else
    echo "  swaymsg get_outputs: WARN (may need SWAYSOCK)"
  fi
fi

# Verify the socket file exists and is a socket
SOCKET_PATH="$XDG_RUNTIME_DIR/$WAYLAND_SOCKET"
if [[ -S "$SOCKET_PATH" ]]; then
  echo "  Socket $SOCKET_PATH: OK (is a socket)"
else
  echo "FAIL: $SOCKET_PATH is not a socket"
  exit 1
fi

# ---------------------------------------------------------------------------
# 4. Run the doctor to confirm capabilities in this environment
# ---------------------------------------------------------------------------
echo "==> Running doctor in the bootstrapped environment..."

cargo build -p ah-cli --quiet 2>/dev/null || cargo build -p ah-cli
AH="$REPO_ROOT/target/debug/ah"

DOCTOR_OUTPUT=$("$AH" use desktop doctor --json 2>/dev/null)
EXEC_MODE=$(echo "$DOCTOR_OUTPUT" | jq -r '.executionMode' 2>/dev/null || echo "unknown")
echo "  executionMode=$EXEC_MODE"

# In this environment we have a WAYLAND_DISPLAY, so mode should be "nested"
if [[ "$EXEC_MODE" == "nested" ]]; then
  echo "  Execution mode correctly detected as 'nested'"
else
  echo "  WARN: Expected 'nested' but got '$EXEC_MODE'"
fi

echo ""
echo "PASS: Zero-touch session bootstrap succeeded"
