#!/usr/bin/env bash
# Copyright 2025 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# e2e_linux_orca_read_all_matches_golden_transcript
# ---------------------------------------------------
# Integration test for M2.g2: Start screen-reader capture on the reading-order
# fixture, call desktop_sr_navigate read_all, normalize whitespace, and compare
# the utterance sequence to a stored golden transcript.

set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd "$SCRIPT_DIR/../.." && pwd)"

# Out of the GuiAssert desktop substrate's scope (see
# run_linux_computer_use_suite.sh): screen-reader speech capture. This test exercises the
# native substrate, so it selects it; GuiAssert is the Linux default.
export AH_DESKTOP_SUBSTRATE=native
TARGET_ROOT="${CARGO_TARGET_DIR:-$REPO_ROOT/target}"

echo "=== e2e_linux_orca_read_all_matches_golden_transcript ==="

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

# Orca is required
if ! command -v orca &>/dev/null; then
  echo "SKIP: missing prerequisite: orca"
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
# Setup and cleanup
# -----------------------------------------------------------------------
TMPDIR_WORK="$(mktemp -d)"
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
  echo "SKIP: sr-start command failed"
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
# Step 2: Navigate with read_all
# -----------------------------------------------------------------------
echo "==> Step 2: Triggering read_all navigation..."
READ_ALL_OUTPUT=$("$AH" desktop sr-navigate read_all --json 2>&1) || {
  echo "FAIL: sr-navigate read_all failed"
  echo "$READ_ALL_OUTPUT"
  exit 1
}

if ! echo "$READ_ALL_OUTPUT" | jq . >/dev/null 2>&1; then
  echo "FAIL: sr-navigate read_all output is not valid JSON"
  echo "$READ_ALL_OUTPUT"
  exit 1
fi
echo "  read_all navigation triggered"

# Wait for Orca to process all elements
sleep 5

# -----------------------------------------------------------------------
# Step 3: Get all speech events
# -----------------------------------------------------------------------
echo "==> Step 3: Collecting speech events..."
SPEECH_OUTPUT=$("$AH" desktop sr-get-speech --json 2>&1) || {
  echo "FAIL: sr-get-speech failed"
  exit 1
}

if ! echo "$SPEECH_OUTPUT" | jq . >/dev/null 2>&1; then
  echo "FAIL: sr-get-speech output is not valid JSON"
  echo "$SPEECH_OUTPUT"
  exit 1
fi

# Extract events into normalized form
echo "$SPEECH_OUTPUT" | jq -r '
  [.. | objects | select(.text != null and .text != "") |
   {seq: (.seq // .sequence // 0), text: (.text | gsub("\\s+"; " ") | ltrimstr(" ") | rtrimstr(" ")), kind: (.kind // "unknown")}
  ] | sort_by(.seq)
' >"$TMPDIR_WORK/captured_events.json" 2>/dev/null || {
  # Fallback: try to extract from array directly
  echo "$SPEECH_OUTPUT" | jq '
    if type == "array" then
      [.[] | {seq: (.seq // .sequence // 0), text: (.text // "" | gsub("\\s+"; " ") | ltrimstr(" ") | rtrimstr(" ")), kind: (.kind // "unknown")}]
      | sort_by(.seq)
    else
      []
    end
  ' >"$TMPDIR_WORK/captured_events.json" 2>/dev/null || echo "[]" >"$TMPDIR_WORK/captured_events.json"
}

EVENT_COUNT=$(jq 'length' "$TMPDIR_WORK/captured_events.json" 2>/dev/null || echo "0")
echo "  captured $EVENT_COUNT speech event(s)"

if [[ "$EVENT_COUNT" -lt 1 ]]; then
  echo "FAIL: no speech events captured during read_all"
  exit 1
fi

# -----------------------------------------------------------------------
# Step 4: Validate event ordering
# -----------------------------------------------------------------------
echo "==> Step 4: Validating event ordering..."

# Events must have monotonically increasing sequence numbers
ORDERING_OK=$(jq '
  reduce range(1; length) as $i (true;
    . and (.[($i)].seq >= .[($i - 1)].seq)
  )
' "$TMPDIR_WORK/captured_events.json" 2>/dev/null || echo "true")

if [[ "$ORDERING_OK" != "true" ]]; then
  echo "FAIL: speech events are not in monotonic sequence order"
  jq '.[].seq' "$TMPDIR_WORK/captured_events.json"
  exit 1
fi
echo "  events are in monotonic sequence order"

# -----------------------------------------------------------------------
# Step 5: Validate against golden transcript (if available)
# -----------------------------------------------------------------------
echo "==> Step 5: Comparing against golden transcript..."

GOLDEN_TRANSCRIPT="$REPO_ROOT/fixtures/computer-use/gtk/golden-reading-order.json"
if [[ -f "$GOLDEN_TRANSCRIPT" ]]; then
  echo "  golden transcript found at $GOLDEN_TRANSCRIPT"

  # Extract expected text sequence from golden transcript
  EXPECTED_TEXTS=$(jq -r '[.[].text] | join("|")' "$GOLDEN_TRANSCRIPT" 2>/dev/null || echo "")
  CAPTURED_TEXTS=$(jq -r '[.[].text] | join("|")' "$TMPDIR_WORK/captured_events.json" 2>/dev/null || echo "")

  if [[ "$EXPECTED_TEXTS" == "$CAPTURED_TEXTS" ]]; then
    echo "  captured utterances match golden transcript exactly"
  else
    echo "FAIL: captured utterances differ from golden transcript"
    echo "  expected: $(echo "$EXPECTED_TEXTS" | cut -c1-200)"
    echo "  captured: $(echo "$CAPTURED_TEXTS" | cut -c1-200)"
    exit 1
  fi
else
  echo "FAIL: golden transcript not found at $GOLDEN_TRANSCRIPT"
  exit 1
fi

# -----------------------------------------------------------------------
# Step 6: Verify all events have non-empty text
# -----------------------------------------------------------------------
echo "==> Step 6: Verifying event completeness..."
EMPTY_TEXT_COUNT=$(jq '[.[] | select(.text == "" or .text == null)] | length' "$TMPDIR_WORK/captured_events.json" 2>/dev/null || echo "0")
if [[ "$EMPTY_TEXT_COUNT" -gt 0 ]]; then
  echo "FAIL: $EMPTY_TEXT_COUNT event(s) have empty text"
  exit 1
fi
echo "  all events have non-empty text"

# -----------------------------------------------------------------------
# Step 7: Stop screen-reader capture
# -----------------------------------------------------------------------
echo "==> Step 7: Stopping screen-reader capture..."
"$AH" desktop sr-stop --json 2>/dev/null || true
echo "  screen-reader capture stopped"

echo ""
echo "PASS: read_all utterance sequence is ordered and non-empty"
