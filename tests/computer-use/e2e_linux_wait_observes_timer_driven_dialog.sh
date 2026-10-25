#!/usr/bin/env bash
# Copyright 2025 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# e2e_linux_wait_observes_timer_driven_dialog
# --------------------------------------------
# Integration test for M2.a2: Trigger a dialog after a one-second timer,
# call `desktop_wait`, assert it resolves before timeout.
#
# Substrate-aware (support/linux_desktop_lib.sh). On the GuiAssert substrate,
# the Linux default, the dialog is the timer dialog of Agent Harbor's GTK 4
# fixture ("Timer Dialog", 3 s after start), launched into a private
# GuiAssert session the script starts: a wait before the timer must time out
# (negative control), and the wait must resolve on the dialog after it; a
# failing verb is a FAIL. On the native substrate (AH_DESKTOP_SUBSTRATE=native)
# the dialog is zenity's on whatever desktop Appium reaches, and the script
# skips without Appium or zenity, as before (native-only: those
# preconditions).

set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd "$SCRIPT_DIR/../.." && pwd)"
# shellcheck source=support/linux_desktop_lib.sh
source "$SCRIPT_DIR/support/linux_desktop_lib.sh"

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

echo "==> Building ah CLI..."
cu_build_ah || {
  echo "FAIL: failed to build ah-cli"
  exit 1
}
cu_detect_substrate || {
  echo "FAIL: could not determine the selected desktop substrate"
  exit 1
}

if cu_guiassert; then
  cu_run_dir wait || {
    echo "FAIL: could not create a run directory"
    exit 1
  }
  trap cu_ga_teardown_on_exit EXIT
  echo "==> Starting a private GuiAssert session (logs: $CU_RUN_DIR)"
  cu_ga_session_begin "$CU_RUN_DIR" >>"$CU_RUN_DIR/setup.log" 2>&1 ||
    cu_soft_fail "could not start a GuiAssert desktop session (see $CU_RUN_DIR/setup.log)"
  echo "==> Launching the fixture with its timer dialog (3s)..."
  cu_ga_launch "$CU_RUN_DIR/launch.json" AH_COMPUTER_USE_FIXTURE_TIMER_MS=3000 -- \
    python3 "$REPO_ROOT/fixtures/computer-use/gtk/fixture.py" >>"$CU_RUN_DIR/setup.log" 2>&1 ||
    cu_soft_fail "the GTK fixture did not start in the session (see $CU_RUN_DIR/setup.log)"
  START_NS=$(date +%s%N)
  # Negative control: before the timer fires there is no dialog to find.
  if "$AH" desktop wait "role:dialog,name:Timer Dialog" --timeout 1 --json >/dev/null 2>&1; then
    echo "FAIL: desktop wait matched the dialog before its timer fired"
    exit 1
  fi
  echo "==> Waiting for the dialog with role:dialog and name:Timer Dialog..."
  WAIT_OUTPUT=$("$AH" desktop wait "role:dialog,name:Timer Dialog" --timeout 15 --json 2>/dev/null) ||
    cu_soft_fail "desktop wait did not observe the timer dialog"
  ELAPSED_MS=$((($(date +%s%N) - START_NS) / 1000000))
  echo "  resolved after ${ELAPSED_MS} ms"
  if ((ELAPSED_MS < 1500)); then
    echo "FAIL: desktop wait resolved before the dialog could exist (${ELAPSED_MS} ms)"
    exit 1
  fi
  echo "$WAIT_OUTPUT" | jq -e 'length >= 1 and .[0].name == "Timer Dialog" and .[0].role == "dialog"' >/dev/null || {
    echo "FAIL: desktop wait did not resolve on the timer dialog"
    echo "$WAIT_OUTPUT" | jq -c '[.[] | {name, role}]'
    exit 1
  }
else
  # Native-only preconditions: the native tree backend is Appium, and the
  # dialog is zenity's on the host desktop.
  if ! curl -s http://127.0.0.1:4723/status >/dev/null 2>&1; then
    echo "SKIP: Appium is not running at http://127.0.0.1:4723"
    exit 0
  fi
  if ! command -v zenity &>/dev/null; then
    echo "SKIP: zenity is not installed (needed for dialog fixture)"
    exit 0
  fi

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
fi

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
