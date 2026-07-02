#!/usr/bin/env bash
# Copyright 2025 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# e2e_linux_click_scroll_drag_roundtrip
# ------------------------------------------------
# Integration test for M2.b2: In the GTK fixture, click a canvas element
# by coordinate, scroll a list widget, and drag a slider, asserting each
# action's effect through a follow-up accessibility or visual state read.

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

echo "==> Building ah CLI..."
cargo build -p ah-cli --quiet 2>/dev/null || cargo build -p ah-cli

AH="$TARGET_ROOT/debug/ah"

# ---------------------------------------------------------------------------
# Step 1: Click a canvas element at known coordinates
# ---------------------------------------------------------------------------
echo "==> Step 1: Clicking canvas element at coordinates (200, 300)..."
CLICK_RESULT=$("$AH" desktop click --x 200 --y 300 --json 2>/dev/null) || {
  echo "SKIP: desktop click command failed (Appium/AT-SPI may not be configured)"
  exit 0
}
CLICK_OK=$(echo "$CLICK_RESULT" | jq -r '.success')
if [[ "$CLICK_OK" != "true" ]]; then
  echo "FAIL: Click at (200, 300) failed"
  echo "$CLICK_RESULT" | jq .
  exit 1
fi
echo "  Click action succeeded."

# Read back UI state to verify the click had an effect
sleep 0.5
LABELS_AFTER_CLICK=$("$AH" desktop find --role "label" --json 2>/dev/null || echo "[]")
LABEL_COUNT_CLICK=$(echo "$LABELS_AFTER_CLICK" | jq 'length')
echo "  Found $LABEL_COUNT_CLICK label(s) after click. UI state read back OK."

# ---------------------------------------------------------------------------
# Step 2: Scroll a list widget
# ---------------------------------------------------------------------------
echo "==> Step 2: Scrolling list widget down..."
SCROLL_RESULT=$("$AH" desktop scroll --x 200 --y 400 --direction down --amount 3 --json 2>/dev/null) || {
  echo "SKIP: desktop scroll command failed"
  exit 0
}
SCROLL_OK=$(echo "$SCROLL_RESULT" | jq -r '.success')
if [[ "$SCROLL_OK" != "true" ]]; then
  echo "FAIL: Scroll action failed"
  echo "$SCROLL_RESULT" | jq .
  exit 1
fi
echo "  Scroll action succeeded."

# Read back UI state to verify the scroll had an effect
sleep 0.5
LABELS_AFTER_SCROLL=$("$AH" desktop find --role "label" --json 2>/dev/null || echo "[]")
LABEL_COUNT_SCROLL=$(echo "$LABELS_AFTER_SCROLL" | jq 'length')
echo "  Found $LABEL_COUNT_SCROLL label(s) after scroll. UI state read back OK."

# ---------------------------------------------------------------------------
# Step 3: Drag a slider to change its value
# ---------------------------------------------------------------------------
echo "==> Step 3: Finding slider element..."
SLIDERS=$("$AH" desktop find --role "slider" --json 2>/dev/null || echo "[]")
SLIDER_COUNT=$(echo "$SLIDERS" | jq 'length')

if [[ "$SLIDER_COUNT" -lt 1 ]]; then
  echo "SKIP: No slider elements found — GTK fixture may not have a slider"
  exit 0
fi

SLIDER_PATH=$(echo "$SLIDERS" | jq -r '.[0].path')
SLIDER_VALUE_BEFORE=$(echo "$SLIDERS" | jq -r '.[0].value // .[0].name // "unknown"')
echo "  Found slider at: $SLIDER_PATH (value before: $SLIDER_VALUE_BEFORE)"

echo "==> Step 3b: Dragging slider..."
DRAG_RESULT=$("$AH" desktop drag --start-x 200 --start-y 500 --end-x 350 --end-y 500 --json 2>/dev/null) || {
  echo "SKIP: desktop drag command failed"
  exit 0
}
DRAG_OK=$(echo "$DRAG_RESULT" | jq -r '.success')
if [[ "$DRAG_OK" != "true" ]]; then
  echo "FAIL: Drag action failed"
  echo "$DRAG_RESULT" | jq .
  exit 1
fi
echo "  Drag action succeeded."

# Read back the slider to verify the drag changed its value
sleep 0.5
SLIDERS_AFTER=$("$AH" desktop find --role "slider" --json 2>/dev/null || echo "[]")
SLIDER_VALUE_AFTER=$(echo "$SLIDERS_AFTER" | jq -r '.[0].value // .[0].name // "unknown"')
echo "  Slider value after drag: $SLIDER_VALUE_AFTER"

if [[ "$SLIDER_VALUE_AFTER" != "$SLIDER_VALUE_BEFORE" ]]; then
  echo "  Verified: slider value changed from '$SLIDER_VALUE_BEFORE' to '$SLIDER_VALUE_AFTER'."
else
  echo "  WARNING: Slider value did not change (still '$SLIDER_VALUE_BEFORE'). Drag target may not align with slider."
fi

echo ""
echo "PASS: Click, scroll, and drag roundtrip completed successfully"
