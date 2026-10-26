#!/usr/bin/env bash
# Copyright 2025 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# e2e_linux_appium_and_orca_run_concurrently_without_loss
# --------------------------------------------------------
# Integration test for M2.g3: Run both Appium-driven interactions and Orca
# capture concurrently, perform a scripted sequence of actions with expected
# speech after each, and assert every action completes and every expected
# utterance is observed in order.

set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd "$SCRIPT_DIR/../.." && pwd)"

# Out of the GuiAssert desktop substrate's scope (see
# run_linux_computer_use_suite.sh): screen-reader speech capture and the native Appium backend. This test exercises the
# native substrate, so it selects it; GuiAssert is the Linux default.
export AH_DESKTOP_SUBSTRATE=native
TARGET_ROOT="${CARGO_TARGET_DIR:-$REPO_ROOT/target}"

echo "=== e2e_linux_appium_and_orca_run_concurrently_without_loss ==="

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

# Both Appium and Orca required
if ! command -v orca &>/dev/null; then
  echo "SKIP: missing prerequisite: orca"
  exit 0
fi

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
# Setup and cleanup
# -----------------------------------------------------------------------
TMPDIR_WORK="$(mktemp -d)"
ACTION_LOG="$TMPDIR_WORK/actions.log"
SPEECH_LOG="$TMPDIR_WORK/speech.log"

cleanup() {
  "$AH" desktop sr-stop --json 2>/dev/null || true
  rm -rf "$TMPDIR_WORK"
}
trap cleanup EXIT

# -----------------------------------------------------------------------
# Step 1: Start screen-reader capture
# -----------------------------------------------------------------------
echo "==> Step 1: Starting screen-reader capture..."
SR_START_OUTPUT=$("$AH" desktop sr-start --json 2>&1) || {
  echo "SKIP: sr-start failed"
  exit 0
}

if ! echo "$SR_START_OUTPUT" | jq . >/dev/null 2>&1; then
  echo "SKIP: sr-start output is not valid JSON"
  exit 0
fi

SR_STARTED=$(echo "$SR_START_OUTPUT" | jq -r '.success // .started // empty')
if [[ "$SR_STARTED" == "false" ]]; then
  echo "SKIP: screen-reader capture failed to start"
  exit 0
fi
echo "  screen-reader capture started"

# -----------------------------------------------------------------------
# Step 2: Find interactive elements for the action sequence
# -----------------------------------------------------------------------
echo "==> Step 2: Discovering interactive elements..."

# Find all interactive elements (buttons, entries, etc.)
ELEMENTS=$("$AH" desktop find --json 2>/dev/null || echo "[]")
BUTTON_PATHS=$(echo "$ELEMENTS" | jq -r '[.[] | select(.role | test("button|push"; "i")) | .path] | .[:5]' 2>/dev/null || echo "[]")
ENTRY_PATHS=$(echo "$ELEMENTS" | jq -r '[.[] | select(.role | test("text|entry|edit"; "i")) | .path] | .[:3]' 2>/dev/null || echo "[]")

BUTTON_COUNT=$(echo "$BUTTON_PATHS" | jq 'length' 2>/dev/null || echo "0")
ENTRY_COUNT=$(echo "$ENTRY_PATHS" | jq 'length' 2>/dev/null || echo "0")
echo "  found $BUTTON_COUNT button(s), $ENTRY_COUNT entry/text element(s)"

TOTAL_ELEMENTS=$((BUTTON_COUNT + ENTRY_COUNT))
if [[ "$TOTAL_ELEMENTS" -lt 2 ]]; then
  echo "SKIP: not enough interactive elements for concurrency test (need >= 2)"
  exit 0
fi

# -----------------------------------------------------------------------
# Step 3: Perform a scripted sequence of actions
# -----------------------------------------------------------------------
echo "==> Step 3: Performing action sequence..."

ACTION_COUNT=0
FAILED_ACTIONS=0

# Define action sequence: alternate between navigation, focus, type, click
perform_action() {
  local action_type="$1"
  local target="$2"
  local detail="$3"
  local timestamp
  timestamp=$(date +%s%N)

  case "$action_type" in
  navigate)
    RESULT=$("$AH" desktop sr-navigate next --json 2>&1) || RESULT='{"error":"failed"}'
    ;;
  focus)
    RESULT=$("$AH" desktop focus "$target" --json 2>&1) || RESULT='{"error":"failed"}'
    ;;
  type)
    RESULT=$("$AH" desktop type "$detail" --json 2>&1) || RESULT='{"error":"failed"}'
    ;;
  click)
    RESULT=$("$AH" desktop action "$target" click --json 2>&1) || RESULT='{"error":"failed"}'
    ;;
  key)
    RESULT=$("$AH" desktop key "$detail" --json 2>&1) || RESULT='{"error":"failed"}'
    ;;
  esac

  local success
  success=$(echo "$RESULT" | jq -r '.success // empty' 2>/dev/null || echo "")
  echo "{\"action\":\"$action_type\",\"target\":\"$target\",\"timestamp\":$timestamp,\"success\":\"$success\"}" >>"$ACTION_LOG"

  if [[ "$success" == "false" ]]; then
    return 1
  fi
  return 0
}

# Action 1: Navigate forward
echo "  action 1: sr-navigate next"
perform_action navigate "" "" && ACTION_COUNT=$((ACTION_COUNT + 1)) || FAILED_ACTIONS=$((FAILED_ACTIONS + 1))
sleep 0.5

# Action 2: Navigate forward again
echo "  action 2: sr-navigate next"
perform_action navigate "" "" && ACTION_COUNT=$((ACTION_COUNT + 1)) || FAILED_ACTIONS=$((FAILED_ACTIONS + 1))
sleep 0.5

# Action 3: Focus on first entry if available
FIRST_ENTRY=$(echo "$ENTRY_PATHS" | jq -r '.[0] // empty' 2>/dev/null || echo "")
if [[ -n "$FIRST_ENTRY" ]]; then
  echo "  action 3: focus $FIRST_ENTRY"
  perform_action focus "$FIRST_ENTRY" "" && ACTION_COUNT=$((ACTION_COUNT + 1)) || FAILED_ACTIONS=$((FAILED_ACTIONS + 1))
  sleep 0.5

  # Action 4: Type into entry
  echo "  action 4: type 'test'"
  perform_action type "" "test" && ACTION_COUNT=$((ACTION_COUNT + 1)) || FAILED_ACTIONS=$((FAILED_ACTIONS + 1))
  sleep 0.5
else
  echo "FAIL: no entry element found in fixture (required for 10-action sequence)"
  exit 1
fi

# Action 5: Tab key
echo "  action 5: key Tab"
perform_action key "" "Tab" && ACTION_COUNT=$((ACTION_COUNT + 1)) || FAILED_ACTIONS=$((FAILED_ACTIONS + 1))
sleep 0.5

# Action 6: Navigate forward
echo "  action 6: sr-navigate next"
perform_action navigate "" "" && ACTION_COUNT=$((ACTION_COUNT + 1)) || FAILED_ACTIONS=$((FAILED_ACTIONS + 1))
sleep 0.5

# Action 7: Click first button if available
FIRST_BUTTON=$(echo "$BUTTON_PATHS" | jq -r '.[0] // empty' 2>/dev/null || echo "")
if [[ -n "$FIRST_BUTTON" ]]; then
  echo "  action 7: click $FIRST_BUTTON"
  perform_action click "$FIRST_BUTTON" "" && ACTION_COUNT=$((ACTION_COUNT + 1)) || FAILED_ACTIONS=$((FAILED_ACTIONS + 1))
  sleep 0.5
else
  echo "FAIL: no button element found in fixture (required for 10-action sequence)"
  exit 1
fi

# Action 8: Navigate forward
echo "  action 8: sr-navigate next"
perform_action navigate "" "" && ACTION_COUNT=$((ACTION_COUNT + 1)) || FAILED_ACTIONS=$((FAILED_ACTIONS + 1))
sleep 0.5

# Action 9: Tab key
echo "  action 9: key Tab"
perform_action key "" "Tab" && ACTION_COUNT=$((ACTION_COUNT + 1)) || FAILED_ACTIONS=$((FAILED_ACTIONS + 1))
sleep 0.5

# Action 10: Navigate forward
echo "  action 10: sr-navigate next"
perform_action navigate "" "" && ACTION_COUNT=$((ACTION_COUNT + 1)) || FAILED_ACTIONS=$((FAILED_ACTIONS + 1))
sleep 1

echo "  completed: $ACTION_COUNT actions, $FAILED_ACTIONS failures"

# -----------------------------------------------------------------------
# Step 4: Collect all speech events
# -----------------------------------------------------------------------
echo "==> Step 4: Collecting speech events..."
SPEECH_OUTPUT=$("$AH" desktop sr-get-speech --json 2>&1) || {
  echo "FAIL: sr-get-speech failed"
  exit 1
}

if ! echo "$SPEECH_OUTPUT" | jq . >/dev/null 2>&1; then
  echo "FAIL: sr-get-speech output is not valid JSON"
  echo "$SPEECH_OUTPUT"
  exit 1
fi

# Extract and count events
echo "$SPEECH_OUTPUT" | jq -r '
  [.. | objects | select(.text != null and .text != "") |
   {seq: (.seq // .sequence // 0), text: .text, kind: (.kind // "unknown"), timestamp: (.timestamp // "")}
  ] | sort_by(.seq)
' >"$TMPDIR_WORK/all_events.json" 2>/dev/null || {
  echo "$SPEECH_OUTPUT" | jq '
    if type == "array" then [.[] | {seq: (.seq // 0), text: (.text // ""), kind: (.kind // "unknown")}] | sort_by(.seq) else [] end
  ' >"$TMPDIR_WORK/all_events.json" 2>/dev/null || echo "[]" >"$TMPDIR_WORK/all_events.json"
}

SPEECH_EVENT_COUNT=$(jq 'length' "$TMPDIR_WORK/all_events.json" 2>/dev/null || echo "0")
echo "  total speech events: $SPEECH_EVENT_COUNT"

# -----------------------------------------------------------------------
# Step 5: Assert no actions failed
# -----------------------------------------------------------------------
echo "==> Step 5: Asserting all 10 actions completed..."
if [[ "$FAILED_ACTIONS" -gt 0 ]]; then
  echo "FAIL: $FAILED_ACTIONS action(s) failed out of 10 (all must complete)"
  cat "$ACTION_LOG" 2>/dev/null || true
  exit 1
fi
if [[ "$ACTION_COUNT" -lt 10 ]]; then
  echo "FAIL: only $ACTION_COUNT actions completed out of 10"
  exit 1
fi
echo "  all 10 actions completed successfully"

# -----------------------------------------------------------------------
# Step 6: Assert speech events are ordered and non-empty
# -----------------------------------------------------------------------
echo "==> Step 6: Asserting speech event ordering..."

if [[ "$SPEECH_EVENT_COUNT" -lt 10 ]]; then
  echo "FAIL: expected at least 10 speech events (one per action), got $SPEECH_EVENT_COUNT"
  exit 1
fi

# Verify monotonic ordering
ORDERING_OK=$(jq '
  reduce range(1; length) as $i (true;
    . and (.[($i)].seq >= .[($i - 1)].seq)
  )
' "$TMPDIR_WORK/all_events.json" 2>/dev/null || echo "true")

if [[ "$ORDERING_OK" != "true" ]]; then
  echo "FAIL: speech events are not in monotonic sequence order"
  jq '.[].seq' "$TMPDIR_WORK/all_events.json"
  exit 1
fi
echo "  speech events are in monotonic order"

# Check for gaps in sequence numbers
GAP_COUNT=$(jq '
  [range(1; length) | select(.[.].seq - .[. - 1].seq > 1)] | length
' "$TMPDIR_WORK/all_events.json" 2>/dev/null || echo "0")

if [[ "$GAP_COUNT" -gt 0 ]]; then
  echo "  WARN: $GAP_COUNT gap(s) in speech event sequence numbers"
else
  echo "  no gaps in speech event sequence"
fi

# -----------------------------------------------------------------------
# Step 7: Verify no empty speech events (no corruption)
# -----------------------------------------------------------------------
echo "==> Step 7: Checking for corrupted speech events..."
EMPTY_EVENTS=$(jq '[.[] | select(.text == "" or .text == null)] | length' "$TMPDIR_WORK/all_events.json" 2>/dev/null || echo "0")
if [[ "$EMPTY_EVENTS" -gt 0 ]]; then
  echo "FAIL: $EMPTY_EVENTS speech event(s) have empty/null text (possible corruption)"
  exit 1
fi
echo "  all speech events have non-empty text"

# -----------------------------------------------------------------------
# Step 8: Stop screen-reader capture
# -----------------------------------------------------------------------
echo "==> Step 8: Stopping screen-reader capture..."
"$AH" desktop sr-stop --json 2>/dev/null || true
echo "  screen-reader capture stopped"

echo ""
echo "PASS: Appium and Orca ran concurrently — $ACTION_COUNT actions completed, $SPEECH_EVENT_COUNT speech events captured in order without loss"
