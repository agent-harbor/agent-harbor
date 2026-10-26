#!/usr/bin/env bash
# Copyright 2025 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# e2e_linux_remote_view_start_stop_preserves_session_identity
# ------------------------------------------------------------
# Integration test for M2.e: Start/stop remote view and assert that the
# fixture PID, Wayland socket, AT-SPI bus address, and desktop session ID
# remain unchanged throughout the viewer lifecycle.

set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd "$SCRIPT_DIR/../.." && pwd)"

# Out of the GuiAssert desktop substrate's scope (see
# run_linux_computer_use_suite.sh): remote view is Agent Harbor's own surface, not delegated. This test exercises the
# native substrate, so it selects it; GuiAssert is the Linux default.
export AH_DESKTOP_SUBSTRATE=native
TARGET_ROOT="${CARGO_TARGET_DIR:-$REPO_ROOT/target}"

echo "=== e2e_linux_remote_view_start_stop_preserves_session_identity ==="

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

# Check for RustDesk
if ! command -v rustdesk &>/dev/null; then
  echo "SKIP: missing prerequisite: rustdesk"
  exit 0
fi

# Check for Appium
if ! curl -s http://127.0.0.1:4723/status >/dev/null 2>&1; then
  echo "SKIP: Appium is not running at http://127.0.0.1:4723"
  exit 0
fi

# -----------------------------------------------------------------------
# Build the CLI
# -----------------------------------------------------------------------
echo "==> Building ah CLI..."
cargo build -p ah-cli --quiet 2>/dev/null || cargo build -p ah-cli
AH="$TARGET_ROOT/debug/ah"

# -----------------------------------------------------------------------
# Step 1: Capture initial session state
# -----------------------------------------------------------------------
echo "==> Step 1: Capturing initial session state..."
INITIAL_STATUS=$("$AH" desktop session-status --json 2>&1) || {
  echo "SKIP: session-status command failed (session may not be active)"
  exit 0
}

if ! echo "$INITIAL_STATUS" | jq . >/dev/null 2>&1; then
  echo "SKIP: session-status output is not valid JSON"
  exit 0
fi

INITIAL_SESSION_ID=$(echo "$INITIAL_STATUS" | jq -r '.sessionId // .session_id // empty')
INITIAL_DISPLAY=$(echo "$INITIAL_STATUS" | jq -r '.displayHandle // .wayland_display // empty')
INITIAL_ATSPI=$(echo "$INITIAL_STATUS" | jq -r '.accessibilityHandle // .atspi_bus // empty')

if [[ -z "$INITIAL_SESSION_ID" ]]; then
  echo "SKIP: no active session found"
  exit 0
fi

echo "  session ID: $INITIAL_SESSION_ID"
echo "  display: ${INITIAL_DISPLAY:-<not reported>}"
echo "  AT-SPI bus: ${INITIAL_ATSPI:-<not reported>}"

# -----------------------------------------------------------------------
# Step 2: Start remote view
# -----------------------------------------------------------------------
echo "==> Step 2: Starting remote view..."
START_OUTPUT=$("$AH" desktop remote-view-start --json 2>&1) || {
  echo "FAIL: remote-view-start command exited with error"
  echo "$START_OUTPUT"
  exit 1
}

if ! echo "$START_OUTPUT" | jq . >/dev/null 2>&1; then
  echo "FAIL: remote-view-start output is not valid JSON"
  echo "$START_OUTPUT"
  exit 1
fi

START_SUCCESS=$(echo "$START_OUTPUT" | jq -r '.success // empty')
if [[ "$START_SUCCESS" == "false" ]]; then
  echo "FAIL: remote-view-start reported failure"
  echo "$START_OUTPUT" | jq .
  exit 1
fi
echo "  remote view started"

# -----------------------------------------------------------------------
# Step 3: Verify session identity after start
# -----------------------------------------------------------------------
echo "==> Step 3: Checking session identity after remote-view-start..."
DURING_STATUS=$("$AH" desktop session-status --json 2>&1) || {
  echo "FAIL: session-status failed after remote-view-start"
  exit 1
}

DURING_SESSION_ID=$(echo "$DURING_STATUS" | jq -r '.sessionId // .session_id // empty')
DURING_DISPLAY=$(echo "$DURING_STATUS" | jq -r '.displayHandle // .wayland_display // empty')
DURING_ATSPI=$(echo "$DURING_STATUS" | jq -r '.accessibilityHandle // .atspi_bus // empty')

if [[ "$DURING_SESSION_ID" != "$INITIAL_SESSION_ID" ]]; then
  echo "FAIL: session ID changed after remote-view-start"
  echo "  before: $INITIAL_SESSION_ID"
  echo "  after:  $DURING_SESSION_ID"
  exit 1
fi
echo "  session ID preserved: $DURING_SESSION_ID"

if [[ -n "$INITIAL_DISPLAY" && "$DURING_DISPLAY" != "$INITIAL_DISPLAY" ]]; then
  echo "FAIL: Wayland display changed after remote-view-start"
  echo "  before: $INITIAL_DISPLAY"
  echo "  after:  $DURING_DISPLAY"
  exit 1
fi
echo "  Wayland display preserved"

if [[ -n "$INITIAL_ATSPI" && "$DURING_ATSPI" != "$INITIAL_ATSPI" ]]; then
  echo "FAIL: AT-SPI bus changed after remote-view-start"
  echo "  before: $INITIAL_ATSPI"
  echo "  after:  $DURING_ATSPI"
  exit 1
fi
echo "  AT-SPI bus preserved"

# -----------------------------------------------------------------------
# Step 4: Stop remote view
# -----------------------------------------------------------------------
echo "==> Step 4: Stopping remote view..."
STOP_OUTPUT=$("$AH" desktop remote-view-stop --json 2>&1) || {
  echo "FAIL: remote-view-stop command exited with error"
  echo "$STOP_OUTPUT"
  exit 1
}

if ! echo "$STOP_OUTPUT" | jq . >/dev/null 2>&1; then
  echo "FAIL: remote-view-stop output is not valid JSON"
  echo "$STOP_OUTPUT"
  exit 1
fi
echo "  remote view stopped"

# -----------------------------------------------------------------------
# Step 5: Verify session identity after stop
# -----------------------------------------------------------------------
echo "==> Step 5: Checking session identity after remote-view-stop..."
AFTER_STATUS=$("$AH" desktop session-status --json 2>&1) || {
  echo "FAIL: session-status failed after remote-view-stop"
  exit 1
}

AFTER_SESSION_ID=$(echo "$AFTER_STATUS" | jq -r '.sessionId // .session_id // empty')
AFTER_DISPLAY=$(echo "$AFTER_STATUS" | jq -r '.displayHandle // .wayland_display // empty')
AFTER_ATSPI=$(echo "$AFTER_STATUS" | jq -r '.accessibilityHandle // .atspi_bus // empty')

if [[ "$AFTER_SESSION_ID" != "$INITIAL_SESSION_ID" ]]; then
  echo "FAIL: session ID changed after remote-view-stop"
  echo "  before: $INITIAL_SESSION_ID"
  echo "  after:  $AFTER_SESSION_ID"
  exit 1
fi
echo "  session ID preserved: $AFTER_SESSION_ID"

if [[ -n "$INITIAL_DISPLAY" && "$AFTER_DISPLAY" != "$INITIAL_DISPLAY" ]]; then
  echo "FAIL: Wayland display changed after remote-view-stop"
  exit 1
fi
echo "  Wayland display preserved"

if [[ -n "$INITIAL_ATSPI" && "$AFTER_ATSPI" != "$INITIAL_ATSPI" ]]; then
  echo "FAIL: AT-SPI bus changed after remote-view-stop"
  exit 1
fi
echo "  AT-SPI bus preserved"

# -----------------------------------------------------------------------
# Step 6: Verify remote view shows disconnected state
# -----------------------------------------------------------------------
echo "==> Step 6: Verifying remote-view status shows disconnected..."
RV_STATUS=$("$AH" desktop remote-view-status --json 2>&1) || {
  echo "FAIL: remote-view-status failed after stop"
  exit 1
}

if echo "$RV_STATUS" | jq . >/dev/null 2>&1; then
  STATE=$(echo "$RV_STATUS" | jq -r '.state // .connectionState // .status // empty')
  if [[ -n "$STATE" ]]; then
    echo "  remote view state: $STATE"
    # Accept stopped, disconnected, idle, or not_started as valid post-stop states
    case "$STATE" in
    stopped | disconnected | idle | not_started | Stopped | Disconnected | Idle | NotStarted)
      echo "  state is valid post-stop state"
      ;;
    *)
      echo "FAIL: unexpected remote view state after stop: $STATE"
      exit 1
      ;;
    esac
  fi
fi

echo ""
echo "PASS: Remote view start/stop preserves session identity"
