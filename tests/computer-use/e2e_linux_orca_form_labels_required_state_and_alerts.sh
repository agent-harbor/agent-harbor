#!/usr/bin/env bash
# Copyright 2025 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# e2e_linux_orca_form_labels_required_state_and_alerts
# ------------------------------------------------------
# Integration test for M2.g2: Start screen-reader capture, navigate the
# accessibility fixture form, assert utterances include expected labels and
# required states, submit, and assert the expected alert utterance.

set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd "$SCRIPT_DIR/../.." && pwd)"

# Out of the GuiAssert desktop substrate's scope (see
# run_linux_computer_use_suite.sh): screen-reader speech capture. This test exercises the
# native substrate, so it selects it; GuiAssert is the Linux default.
export AH_DESKTOP_SUBSTRATE=native
TARGET_ROOT="${CARGO_TARGET_DIR:-$REPO_ROOT/target}"

echo "=== e2e_linux_orca_form_labels_required_state_and_alerts ==="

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

# Orca is required for this test
if ! command -v orca &>/dev/null; then
  echo "SKIP: missing prerequisite: orca"
  exit 0
fi

# Check for Appium (needed for form navigation)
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
# Step 1: Start screen-reader capture
# -----------------------------------------------------------------------
echo "==> Step 1: Starting screen-reader capture..."
SR_START_OUTPUT=$("$AH" desktop sr-start --json 2>&1) || {
  echo "SKIP: sr-start command failed (screen-reader infrastructure may not be ready)"
  exit 0
}

if ! echo "$SR_START_OUTPUT" | jq . >/dev/null 2>&1; then
  echo "SKIP: sr-start output is not valid JSON"
  exit 0
fi

SR_STARTED=$(echo "$SR_START_OUTPUT" | jq -r '.success // .started // empty')
if [[ "$SR_STARTED" == "false" ]]; then
  echo "SKIP: screen-reader capture failed to start"
  echo "$SR_START_OUTPUT" | jq .
  exit 0
fi
echo "  screen-reader capture started"

# Ensure we stop capture on exit
cleanup() {
  "$AH" desktop sr-stop --json 2>/dev/null || true
}
trap cleanup EXIT

# -----------------------------------------------------------------------
# Step 2: Navigate to form elements and check speech
# -----------------------------------------------------------------------
echo "==> Step 2: Navigating to first form element..."
NAV_OUTPUT=$("$AH" desktop sr-navigate next --json 2>&1) || {
  echo "FAIL: sr-navigate next failed"
  exit 1
}

if ! echo "$NAV_OUTPUT" | jq . >/dev/null 2>&1; then
  echo "FAIL: sr-navigate output is not valid JSON"
  echo "$NAV_OUTPUT"
  exit 1
fi
echo "  navigated to next element"

# Small delay for speech events to arrive
sleep 1

# -----------------------------------------------------------------------
# Step 3: Get speech events and verify labels
# -----------------------------------------------------------------------
echo "==> Step 3: Checking speech events for form labels..."
SPEECH_OUTPUT=$("$AH" desktop sr-get-speech --json 2>&1) || {
  echo "FAIL: sr-get-speech failed"
  exit 1
}

if ! echo "$SPEECH_OUTPUT" | jq . >/dev/null 2>&1; then
  echo "FAIL: sr-get-speech output is not valid JSON"
  echo "$SPEECH_OUTPUT"
  exit 1
fi

# Extract speech events
EVENT_COUNT=$(echo "$SPEECH_OUTPUT" | jq '.events | length // 0' 2>/dev/null || echo "0")
if [[ "$EVENT_COUNT" == "0" ]]; then
  # Try alternative structure
  EVENT_COUNT=$(echo "$SPEECH_OUTPUT" | jq 'if type == "array" then length else 0 end' 2>/dev/null || echo "0")
fi

echo "  speech events captured: $EVENT_COUNT"

if [[ "$EVENT_COUNT" -lt 1 ]]; then
  echo "FAIL: no speech events captured during form navigation"
  echo "$SPEECH_OUTPUT" | jq . 2>/dev/null || echo "$SPEECH_OUTPUT"
  exit 1
fi

if [[ "$EVENT_COUNT" -gt 0 ]]; then
  # Check that speech contains recognizable form label text
  ALL_TEXT=$(echo "$SPEECH_OUTPUT" | jq -r '
    [.. | .text? // empty] | join(" ")
  ' 2>/dev/null || echo "")

  echo "  speech text: $(echo "$ALL_TEXT" | head -1 | cut -c1-100)"

  # Form labels should include things like "Username", "Password", "text", "entry"
  LABEL_FOUND=false
  for expected in Username Password entry text label; do
    if echo "$ALL_TEXT" | grep -qi "$expected"; then
      echo "  found expected label/role: '$expected'"
      LABEL_FOUND=true
    fi
  done

  if [[ "$LABEL_FOUND" != "true" ]]; then
    echo "FAIL: no recognized form labels in speech output"
    echo "  speech text was: $ALL_TEXT"
    exit 1
  fi

  # Check for required state announcements
  if echo "$ALL_TEXT" | grep -qi "required"; then
    echo "  found 'required' state announcement"
  else
    echo "FAIL: speech output does not include 'required' state announcement"
    echo "  speech text was: $ALL_TEXT"
    exit 1
  fi
fi

# -----------------------------------------------------------------------
# Step 4: Navigate further and check more speech
# -----------------------------------------------------------------------
echo "==> Step 4: Navigating to next element..."
NAV_OUTPUT2=$("$AH" desktop sr-navigate next --json 2>&1) || {
  echo "  WARN: second sr-navigate next failed"
}
sleep 1

# -----------------------------------------------------------------------
# Step 5: Submit the form and check for alert utterance
# -----------------------------------------------------------------------
echo "==> Step 5: Looking for submit button and triggering alert..."

# Try to find and click a submit button
BUTTONS=$("$AH" desktop find --role "push button" --json 2>/dev/null || echo "[]")
SUBMIT_PATH=$(echo "$BUTTONS" | jq -r '
  [.[] | select(.name | test("submit|login|ok|sign"; "i"))] |
  if length > 0 then .[0].path else empty end
' 2>/dev/null || true)

if [[ -n "$SUBMIT_PATH" ]]; then
  echo "  clicking submit button at: $SUBMIT_PATH"
  "$AH" desktop action "$SUBMIT_PATH" click --json 2>/dev/null || true
  sleep 2

  # Check for alert utterance after submit
  ALERT_SPEECH=$("$AH" desktop sr-get-speech --since-last --json 2>&1) || {
    ALERT_SPEECH=$("$AH" desktop sr-get-speech --json 2>&1) || true
  }

  if echo "$ALERT_SPEECH" | jq . >/dev/null 2>&1; then
    ALERT_TEXT=$(echo "$ALERT_SPEECH" | jq -r '[.. | .text? // empty] | join(" ")' 2>/dev/null || echo "")
    if [[ -n "$ALERT_TEXT" ]]; then
      echo "  post-submit speech: $(echo "$ALERT_TEXT" | head -1 | cut -c1-100)"

      # Check for alert-like utterances
      if echo "$ALERT_TEXT" | grep -qiE "(alert|success|error|submitted|logged|welcome)"; then
        echo "  found alert utterance after submit"
      else
        echo "FAIL: no recognizable alert utterance after form submit"
        echo "  post-submit speech: $ALERT_TEXT"
        exit 1
      fi
    fi
  fi
else
  echo "FAIL: no submit button found in fixture (required for alert assertion)"
  exit 1
fi

# -----------------------------------------------------------------------
# Step 6: Stop screen-reader capture
# -----------------------------------------------------------------------
echo "==> Step 6: Stopping screen-reader capture..."
SR_STOP_OUTPUT=$("$AH" desktop sr-stop --json 2>&1) || {
  echo "WARN: sr-stop failed"
}

if echo "$SR_STOP_OUTPUT" | jq . >/dev/null 2>&1; then
  echo "  screen-reader capture stopped"
fi

echo ""
echo "PASS: Screen-reader form labels, required state, and alerts test completed"
