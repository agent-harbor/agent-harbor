#!/usr/bin/env bash
# Copyright 2025 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# e2e_linux_ocr_extracts_text_from_canvas_fixture
# -------------------------------------------------
# Integration test for M2.f: Launch a sparse-accessibility fixture that paints
# text to a canvas, run OCR, and assert the OCR text matches the fixture contract.

set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd "$SCRIPT_DIR/../.." && pwd)"
TARGET_ROOT="${CARGO_TARGET_DIR:-$REPO_ROOT/target}"

echo "=== e2e_linux_ocr_extracts_text_from_canvas_fixture ==="

# Only run on Linux
if [[ "$(uname -s)" != "Linux" ]]; then
  echo "SKIP: This test only runs on Linux"
  exit 0
fi

# Check prerequisites
for cmd in jq tesseract python3; do
  if ! command -v "$cmd" &>/dev/null; then
    echo "SKIP: missing prerequisite: $cmd"
    exit 0
  fi
done

# Need grim for screenshots
if ! command -v grim &>/dev/null; then
  echo "SKIP: missing prerequisite: grim"
  exit 0
fi

# Check for sway or existing Wayland session
if [[ -z "${WAYLAND_DISPLAY:-}" ]] && ! command -v sway &>/dev/null; then
  echo "SKIP: No Wayland compositor and sway not available"
  exit 0
fi

# -----------------------------------------------------------------------
# Build the CLI
# -----------------------------------------------------------------------
echo "==> Building ah CLI..."
cargo build -p ah-cli --quiet 2>/dev/null || cargo build -p ah-cli
AH="$TARGET_ROOT/debug/ah"

# -----------------------------------------------------------------------
# Infrastructure setup and cleanup
# -----------------------------------------------------------------------
OUTPUT_DIR="$(mktemp -d)"
SWAY_PID=""
FIXTURE_PID=""
cleanup() {
  [ -n "$FIXTURE_PID" ] && kill "$FIXTURE_PID" 2>/dev/null || true
  [ -n "$SWAY_PID" ] && kill "$SWAY_PID" 2>/dev/null || true
  rm -rf "$OUTPUT_DIR"
}
trap cleanup EXIT

# Start headless sway if needed
if [[ -z "${WAYLAND_DISPLAY:-}" ]]; then
  echo "==> Starting headless sway..."
  WLR_BACKENDS=headless sway &
  SWAY_PID=$!
  for i in $(seq 1 30); do
    SOCK=$(find "${XDG_RUNTIME_DIR:-/run/user/$(id -u)}" -name 'wayland-*' -type s 2>/dev/null | head -1)
    if [[ -n "$SOCK" ]]; then
      WAYLAND_DISPLAY=$(basename "$SOCK")
      export WAYLAND_DISPLAY
      break
    fi
    sleep 0.5
  done
  if [[ -z "${WAYLAND_DISPLAY:-}" ]]; then
    echo "SKIP: Could not start headless sway"
    exit 0
  fi
  echo "  sway running (PID=$SWAY_PID, WAYLAND_DISPLAY=$WAYLAND_DISPLAY)"
fi

# -----------------------------------------------------------------------
# Launch a canvas fixture that paints known text
# -----------------------------------------------------------------------
echo "==> Launching canvas fixture with known text..."

# Try GTK3 first, fall back to GTK4
python3 -c "
import sys
try:
    import gi
    gi.require_version('Gtk', '3.0')
    from gi.repository import Gtk, Gdk, Pango, PangoCairo, GLib
except Exception:
    sys.exit(1)

class CanvasWindow(Gtk.Window):
    def __init__(self):
        super().__init__(title='OCR Test Canvas')
        self.set_default_size(800, 400)
        da = Gtk.DrawingArea()
        da.connect('draw', self.on_draw)
        self.add(da)
        self.show_all()

    def on_draw(self, widget, cr):
        # White background
        cr.set_source_rgb(1, 1, 1)
        cr.paint()

        # Draw known text in large font
        cr.set_source_rgb(0, 0, 0)
        layout = PangoCairo.create_layout(cr)
        font_desc = Pango.FontDescription('Sans Bold 48')
        layout.set_font_description(font_desc)
        layout.set_text('Hello OCR Test', -1)
        cr.move_to(50, 50)
        PangoCairo.show_layout(cr, layout)

        # Draw secondary text
        font_desc2 = Pango.FontDescription('Sans 32')
        layout.set_font_description(font_desc2)
        layout.set_text('Agent Harbor Canvas', -1)
        cr.move_to(50, 150)
        PangoCairo.show_layout(cr, layout)

win = CanvasWindow()
GLib.timeout_add_seconds(120, Gtk.main_quit)
Gtk.main()
" &
FIXTURE_PID=$!
sleep 3
echo "  canvas fixture running (PID=$FIXTURE_PID)"

# -----------------------------------------------------------------------
# Step 1: Take a screenshot to verify the fixture is visible
# -----------------------------------------------------------------------
echo "==> Step 1: Taking screenshot of canvas fixture..."
SCREENSHOT_PATH="$OUTPUT_DIR/canvas-screenshot.png"
grim "$SCREENSHOT_PATH" 2>/dev/null || {
  echo "SKIP: grim screenshot failed"
  exit 0
}

if [[ ! -f "$SCREENSHOT_PATH" ]]; then
  echo "FAIL: screenshot not created"
  exit 1
fi

SCREENSHOT_SIZE=$(stat -c%s "$SCREENSHOT_PATH" 2>/dev/null || stat -f%z "$SCREENSHOT_PATH" 2>/dev/null)
echo "  screenshot captured ($SCREENSHOT_SIZE bytes)"

# -----------------------------------------------------------------------
# Step 2: Run OCR via the CLI
# -----------------------------------------------------------------------
echo "==> Step 2: Running OCR..."
OCR_OUTPUT=$("$AH" desktop ocr --json 2>&1) || {
  echo "FAIL: OCR command exited with error"
  echo "$OCR_OUTPUT"
  exit 1
}

# Validate JSON
if ! echo "$OCR_OUTPUT" | jq . >/dev/null 2>&1; then
  echo "FAIL: OCR output is not valid JSON"
  echo "$OCR_OUTPUT"
  exit 1
fi
echo "  OCR output is valid JSON"

# Extract text from OCR result
OCR_TEXT=$(echo "$OCR_OUTPUT" | jq -r '.text // .data.text // .fullText // .data.fullText // empty')
if [[ -z "$OCR_TEXT" ]]; then
  # Try extracting from words array
  OCR_TEXT=$(echo "$OCR_OUTPUT" | jq -r '[.words[]?.text // empty] | join(" ")' 2>/dev/null || echo "")
fi

if [[ -z "$OCR_TEXT" ]]; then
  echo "FAIL: OCR returned no text"
  echo "$OCR_OUTPUT" | jq .
  exit 1
fi

echo "  OCR text: $(echo "$OCR_TEXT" | head -3)"

# -----------------------------------------------------------------------
# Step 3: Assert OCR text contains expected content
# -----------------------------------------------------------------------
echo "==> Step 3: Asserting OCR text matches fixture contract..."

# The fixture paints "Hello OCR Test" and "Agent Harbor Canvas".
# Assert specific words from both lines are recognized.
EXPECTED_WORDS="Hello OCR Test Agent Harbor"
MATCH_COUNT=0
TOTAL_EXPECTED=0
for word in $EXPECTED_WORDS; do
  TOTAL_EXPECTED=$((TOTAL_EXPECTED + 1))
  if echo "$OCR_TEXT" | grep -qi "$word"; then
    echo "  found expected word: '$word'"
    MATCH_COUNT=$((MATCH_COUNT + 1))
  else
    echo "  MISSING expected word: '$word'"
  fi
done

# Require at least 4 of 5 expected words (allowing minor OCR imperfection)
if [[ "$MATCH_COUNT" -lt 4 ]]; then
  echo "FAIL: OCR recognized only $MATCH_COUNT of $TOTAL_EXPECTED expected words (threshold: 4)"
  echo "  full OCR text: $OCR_TEXT"
  exit 1
fi
echo "  $MATCH_COUNT/$TOTAL_EXPECTED expected words found (threshold: 4)"

echo ""
echo "PASS: OCR extracted expected text from canvas fixture"
