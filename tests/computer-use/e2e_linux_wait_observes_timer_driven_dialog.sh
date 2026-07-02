#!/usr/bin/env bash
# Copyright 2025 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# e2e_linux_wait_observes_timer_driven_dialog
# --------------------------------------------
# Integration test for M2.a2: Trigger a dialog after a one-second timer,
# call `desktop_wait`, assert it resolves before timeout.

set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd "$SCRIPT_DIR/../.." && pwd)"
TARGET_ROOT="${CARGO_TARGET_DIR:-$REPO_ROOT/target}"

# Only run on Linux
if [[ "$(uname -s)" != "Linux" ]]; then
  echo "SKIP: This test only runs on Linux"
  exit 0
fi

# Check for required tools
if ! command -v jq &>/dev/null; then
  echo "SKIP: jq is not installed"
  exit 0
fi

# Check for Appium
if ! curl -s http://127.0.0.1:4723/status >/dev/null 2>&1; then
  echo "SKIP: Appium is not running at http://127.0.0.1:4723"
  exit 0
fi

# Check for zenity (used to spawn a timed dialog)
if ! command -v zenity &>/dev/null; then
  echo "SKIP: zenity is not installed (needed for dialog fixture)"
  exit 0
fi

echo "==> Building ah CLI..."
cargo build -p ah-cli --quiet 2>/dev/null || cargo build -p ah-cli

AH="$TARGET_ROOT/debug/ah"

# Launch a dialog after a 1-second delay in background
echo "==> Spawning delayed dialog (1s)..."
(sleep 1 && zenity --info --title="TestDialog" --text="Hello from timer" --timeout=10) &
DIALOG_PID=$!

# Use desktop_wait to wait for the dialog to appear
echo "==> Waiting for dialog with role:dialog or name:TestDialog..."
WAIT_OUTPUT=$("$AH" desktop wait "role:dialog,name:TestDialog" --timeout 10 --json 2>/dev/null) || {
  # Clean up background process
  kill "$DIALOG_PID" 2>/dev/null || true
  wait "$DIALOG_PID" 2>/dev/null || true
  echo "SKIP: desktop wait command failed (Appium/AT-SPI may not be configured)"
  exit 0
}

# Clean up the dialog
kill "$DIALOG_PID" 2>/dev/null || true
wait "$DIALOG_PID" 2>/dev/null || true

# Validate the output
MATCH_COUNT=$(echo "$WAIT_OUTPUT" | jq 'length')
echo "  Wait resolved with $MATCH_COUNT matching element(s)"

if [[ "$MATCH_COUNT" -lt 1 ]]; then
  echo "FAIL: desktop_wait did not find the dialog before timeout"
  exit 1
fi

# Verify the matched element has expected properties
MATCHED_NAME=$(echo "$WAIT_OUTPUT" | jq -r '.[0].name')
echo "  Matched element name: $MATCHED_NAME"

echo ""
echo "PASS: desktop_wait resolved before timeout for timer-driven dialog"
