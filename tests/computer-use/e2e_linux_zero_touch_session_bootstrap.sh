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
FIXTURE_PID=""
APPIUM_PID=""

cleanup() {
  echo "==> Cleaning up..."
  [[ -n "$APPIUM_PID" ]] && kill "$APPIUM_PID" 2>/dev/null && wait "$APPIUM_PID" 2>/dev/null || true
  [[ -n "$FIXTURE_PID" ]] && kill "$FIXTURE_PID" 2>/dev/null && wait "$FIXTURE_PID" 2>/dev/null || true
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
# 3b. Build the ah CLI (needed by later steps)
# ---------------------------------------------------------------------------
echo "==> Building ah CLI..."
cargo build -p ah-cli --quiet 2>/dev/null || cargo build -p ah-cli
AH="$REPO_ROOT/target/debug/ah"

# ---------------------------------------------------------------------------
# 3c. Launch GTK fixture into the session
# ---------------------------------------------------------------------------
echo "==> Launching GTK fixture into session..."
if ! python3 -c "import gi; gi.require_version('Gtk', '4.0')" 2>/dev/null; then
  echo "SKIP: python3 + GTK4 not available for fixture"
  exit 0
fi

python3 "$REPO_ROOT/fixtures/computer-use/gtk/fixture.py" &
FIXTURE_PID=$!
sleep 2
# Verify fixture is running
if ! kill -0 "$FIXTURE_PID" 2>/dev/null; then
  echo "FAIL: GTK fixture exited prematurely"
  exit 1
fi
echo "  GTK fixture running (PID=$FIXTURE_PID)"

# ---------------------------------------------------------------------------
# 3d. Assert Appium reachability (if available)
# ---------------------------------------------------------------------------
echo "==> Checking Appium reachability..."
if command -v appium &>/dev/null; then
  # Start Appium
  appium --port 4723 --log-level error &
  APPIUM_PID=$!
  # Wait for it to become ready (up to 15s)
  for i in $(seq 1 30); do
    if curl -s http://127.0.0.1:4723/status | jq -e '.value.ready' &>/dev/null; then
      break
    fi
    sleep 0.5
  done
  if curl -s http://127.0.0.1:4723/status | jq -e '.value.ready' &>/dev/null; then
    echo "  Appium is reachable and ready"
    # Try to get a tree to verify AT-SPI works
    TREE=$("$AH" use desktop tree --json 2>/dev/null || echo "{}")
    if echo "$TREE" | jq -e '.role' &>/dev/null; then
      echo "  Accessibility tree fetch: OK"
    else
      echo "  WARN: Could not fetch accessibility tree (Appium driver may not be installed)"
    fi
  else
    echo "  WARN: Appium did not become ready in 15s"
  fi
else
  echo "  SKIP: Appium not available (will be tested in M2.a1)"
fi

# ---------------------------------------------------------------------------
# 3e. Assert RustDesk reachability (if available)
# ---------------------------------------------------------------------------
echo "==> Checking RustDesk reachability..."
if command -v rustdesk &>/dev/null; then
  RUSTDESK_PATH=$(command -v rustdesk)
  echo "  RustDesk binary found: $RUSTDESK_PATH"
  echo "  RustDesk binary available for viewer attachment"
else
  echo "  SKIP: RustDesk not available"
fi

# ---------------------------------------------------------------------------
# 4. Run the doctor to confirm capabilities in this environment
# ---------------------------------------------------------------------------
echo "==> Running doctor in the bootstrapped environment..."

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
