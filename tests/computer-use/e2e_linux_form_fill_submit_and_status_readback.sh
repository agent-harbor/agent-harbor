#!/usr/bin/env bash
# Copyright 2025 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# e2e_linux_form_fill_submit_and_status_readback
# ------------------------------------------------
# Integration test for M2.b1: Drive a GTK fixture login form end to end,
# filling fields by accessibility path, submitting with desktop_do_action,
# and asserting success through a follow-up accessibility read.
#
# Substrate-aware (support/linux_desktop_lib.sh). On the GuiAssert substrate,
# the Linux default, the script starts a private GuiAssert session with Agent
# Harbor's GTK 4 fixture, every step is required (a failing verb, or a typed
# value that cannot be read back, is a FAIL, not a SKIP or a warning), and the
# typed text is read back as the entry's `value` (Agent Harbor's node field).
# On the native substrate (AH_DESKTOP_SUBSTRATE=native) the script reads
# whatever desktop Appium reaches and skips without Appium, as before
# (native-only: the Appium precondition and the lenient read-back).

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
if cu_native; then
  # Native-only precondition: the native tree backend is Appium.
  if ! curl -s http://127.0.0.1:4723/status >/dev/null 2>&1; then
    echo "SKIP: Appium is not running at http://127.0.0.1:4723"
    exit 0
  fi
else
  cu_ga_fixture_session form
fi

# entry_text JSON: the first entry's text, from its value (Agent Harbor's
# node field for a text field's content) or its text or name.
entry_text() {
  jq -r '.[0].value // .[0].text // .[0].name // ""' <<<"$1"
}

# ---------------------------------------------------------------------------
# Step 1: Discover the form — find text entry elements
# ---------------------------------------------------------------------------
echo "==> Step 1: Discovering form elements..."
ENTRIES=$("$AH" desktop find --role "text" --state "editable" --json 2>/dev/null) ||
  cu_soft_fail "desktop find command failed (Appium/AT-SPI may not be configured)"
ENTRY_COUNT=$(echo "$ENTRIES" | jq 'length')
echo "  Found $ENTRY_COUNT editable text element(s)"

if [[ "$ENTRY_COUNT" -lt 1 ]]; then
  cu_soft_fail "No editable text entries found — GTK fixture may not be running"
fi

# Get the path of the first text entry
ENTRY_PATH=$(echo "$ENTRIES" | jq -r '.[0].path')
echo "  Using entry at: $ENTRY_PATH"

# ---------------------------------------------------------------------------
# Step 2: Focus and type into the field
# ---------------------------------------------------------------------------
echo "==> Step 2: Focusing and typing into entry..."
FOCUS_RESULT=$("$AH" desktop focus "$ENTRY_PATH" --json 2>/dev/null) ||
  cu_soft_fail "desktop focus command failed"
FOCUS_OK=$(echo "$FOCUS_RESULT" | jq -r '.success')
if [[ "$FOCUS_OK" != "true" ]]; then
  echo "FAIL: Focus on '$ENTRY_PATH' failed"
  echo "$FOCUS_RESULT" | jq .
  exit 1
fi
echo "  Focus succeeded."

TYPE_RESULT=$("$AH" desktop type "testuser" --json 2>/dev/null) ||
  cu_soft_fail "desktop type command failed"
TYPE_OK=$(echo "$TYPE_RESULT" | jq -r '.success')
if [[ "$TYPE_OK" != "true" ]]; then
  echo "FAIL: Type command failed"
  echo "$TYPE_RESULT" | jq .
  exit 1
fi
echo "  Typed 'testuser'."

# Verify the typed text was actually entered
ENTRY_READ=$("$AH" desktop find --role "text" --state "editable" --json 2>/dev/null || echo "[]")
ENTRY_TEXT=$(entry_text "$ENTRY_READ")
if echo "$ENTRY_TEXT" | grep -qi "testuser"; then
  echo "  Verified: entry contains 'testuser'."
elif cu_guiassert; then
  echo "FAIL: the entry does not hold the typed text (got: '$ENTRY_TEXT')"
  exit 1
else
  echo "  WARNING: Could not verify entry text (got: '$ENTRY_TEXT'). Continuing anyway."
fi

# ---------------------------------------------------------------------------
# Step 3: Find and click the submit button
# ---------------------------------------------------------------------------
echo "==> Step 3: Finding submit button..."
BUTTONS=$("$AH" desktop find --role "push button" --json 2>/dev/null)
BUTTON_COUNT=$(echo "$BUTTONS" | jq 'length')

if [[ "$BUTTON_COUNT" -lt 1 ]]; then
  cu_soft_fail "No push buttons found — GTK fixture may not have a submit button"
fi

# Try to find a button named "Submit", "Login", "OK", or "Sign In"; fall back to first
SUBMIT_PATH=$(echo "$BUTTONS" | jq -r '
  [.[] | select(.name | test("submit|login|ok|sign.in"; "i"))] |
  if length > 0 then .[0].path else empty end
' 2>/dev/null || true)

if [[ -z "$SUBMIT_PATH" ]]; then
  SUBMIT_PATH=$(echo "$BUTTONS" | jq -r '.[0].path')
  echo "  No submit-like button found, using first button at: $SUBMIT_PATH"
else
  echo "  Found submit button at: $SUBMIT_PATH"
fi

echo "==> Step 4: Clicking submit button via do_action..."
ACTION_RESULT=$("$AH" desktop action "$SUBMIT_PATH" click --json 2>/dev/null) ||
  cu_soft_fail "desktop action command failed"
ACTION_OK=$(echo "$ACTION_RESULT" | jq -r '.success')
if [[ "$ACTION_OK" != "true" ]]; then
  echo "FAIL: Action 'click' on '$SUBMIT_PATH' failed"
  echo "$ACTION_RESULT" | jq .
  exit 1
fi
echo "  Click action succeeded."

# ---------------------------------------------------------------------------
# Step 5: Read back the status (verify the form submission had an effect)
# ---------------------------------------------------------------------------
echo "==> Step 5: Reading back UI state after submit..."
sleep 1 # Give the UI a moment to update

# Verify status label changed from "Status: Ready" to "Status: Logged in"
LABELS=$("$AH" desktop find --role "label" --json 2>/dev/null || echo "[]")
STATUS_LABEL=$(echo "$LABELS" | jq -r '
  [.[] | select(.name | test("Status:"; "i"))] | .[0].name // ""
')
echo "  Status label text: '$STATUS_LABEL'"

if echo "$STATUS_LABEL" | grep -qi "Logged in"; then
  echo "  Status verified: label shows 'Logged in' after submit."
else
  echo "FAIL: Expected status label to contain 'Logged in' after submit, got: '$STATUS_LABEL'"
  echo "  All labels:"
  echo "$LABELS" | jq -r '.[].name' 2>/dev/null || true
  exit 1
fi

# Verify the username entry still contains the typed text
ENTRIES_AFTER=$("$AH" desktop find --role "text" --state "editable" --json 2>/dev/null || echo "[]")
ENTRY_TEXT_AFTER=$(entry_text "$ENTRIES_AFTER")
if echo "$ENTRY_TEXT_AFTER" | grep -qi "testuser"; then
  echo "  Verified: entry still contains 'testuser' after submit."
elif cu_guiassert; then
  echo "FAIL: the entry lost the typed text after submit (got: '$ENTRY_TEXT_AFTER')"
  exit 1
else
  echo "  WARNING: Could not verify entry text after submit (got: '$ENTRY_TEXT_AFTER')."
fi

# ---------------------------------------------------------------------------
# Step 6: Test key press
# ---------------------------------------------------------------------------
echo "==> Step 6: Testing key press (Tab)..."
KEY_RESULT=$("$AH" desktop key "Tab" --json 2>/dev/null) ||
  cu_soft_fail "desktop key command failed"
KEY_OK=$(echo "$KEY_RESULT" | jq -r '.success')
if [[ "$KEY_OK" != "true" ]]; then
  echo "FAIL: Key press 'Tab' failed"
  echo "$KEY_RESULT" | jq .
  exit 1
fi
echo "  Key press succeeded."

echo ""
echo "PASS: Form fill, submit, and status readback completed successfully"
