#!/usr/bin/env bash
# Copyright 2025 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# e2e_linux_ocr_extracts_text_from_canvas_fixture
# -------------------------------------------------
# Integration test for M2.f: Launch a sparse-accessibility fixture that paints
# text to a canvas, run OCR, and assert the OCR text matches the fixture contract.
#
# Substrate-aware (support/linux_desktop_lib.sh). On the GuiAssert substrate,
# the Linux default, the canvas is launched into a private GuiAssert session
# the script starts, the screenshot is `ah desktop screenshot` (Agent
# Harbor's capture verb), OCR before the canvas must not read its words
# (negative control), and every word box must lie inside the session's
# display (desktop coordinates); a failing step is a FAIL. On the native
# substrate (AH_DESKTOP_SUBSTRATE=native) the script starts its own headless
# sway when there is no display, screenshots with grim and skips without
# grim, tesseract or sway, as before (native-only: those tools are the
# native implementation's).

set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd "$SCRIPT_DIR/../.." && pwd)"
# shellcheck source=support/linux_desktop_lib.sh
source "$SCRIPT_DIR/support/linux_desktop_lib.sh"

echo "=== e2e_linux_ocr_extracts_text_from_canvas_fixture ==="

# Only run on Linux
if [[ "$(uname -s)" != "Linux" ]]; then
  echo "SKIP: This test only runs on Linux"
  exit 0
fi

# Check prerequisites
for cmd in jq python3; do
  if ! command -v "$cmd" &>/dev/null; then
    echo "SKIP: missing prerequisite: $cmd"
    exit 0
  fi
done

# -----------------------------------------------------------------------
# Build the CLI
# -----------------------------------------------------------------------
echo "==> Building ah CLI..."
cu_build_ah || {
  echo "FAIL: failed to build ah-cli"
  exit 1
}
cu_detect_substrate || {
  echo "FAIL: could not determine the selected desktop substrate"
  exit 1
}

# The canvas fixture: a GTK 3 window that paints known text and exposes no
# accessible text for it.
CANVAS_PY=$(
  cat <<'PY'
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
PY
)

# ocr_text FILE: the recognised text of an `ah desktop ocr --json` result.
ocr_text() {
  local text
  text=$(jq -r '.text // .data.text // .fullText // .data.fullText // empty' "$1" 2>/dev/null)
  if [[ -z "$text" ]]; then
    # Try extracting from words array
    text=$(jq -r '[.words[]?.text // empty] | join(" ")' "$1" 2>/dev/null || echo "")
  fi
  printf '%s\n' "$text"
}

# -----------------------------------------------------------------------
# Infrastructure setup and cleanup
# -----------------------------------------------------------------------
OUTPUT_DIR="$(mktemp -d)"
SWAY_PID=""
FIXTURE_PID=""
cleanup() {
  local status=$?
  trap - EXIT
  [ -n "$FIXTURE_PID" ] && kill "$FIXTURE_PID" 2>/dev/null || true
  [ -n "$SWAY_PID" ] && kill "$SWAY_PID" 2>/dev/null || true
  if cu_guiassert && ! cu_ga_session_end >>"$CU_RUN_DIR/teardown.log" 2>&1; then
    echo "FAIL: the GuiAssert session left resources behind (see $CU_RUN_DIR/teardown.log)"
    status=1
  fi
  rm -rf "$OUTPUT_DIR"
  exit "$status"
}
trap cleanup EXIT

SCREENSHOT_PATH="$OUTPUT_DIR/canvas-screenshot.png"
if cu_guiassert; then
  cu_run_dir ocr || {
    echo "FAIL: could not create a run directory"
    exit 1
  }
  echo "==> Starting a private GuiAssert session (logs: $CU_RUN_DIR)"
  cu_ga_session_begin "$CU_RUN_DIR" >>"$CU_RUN_DIR/setup.log" 2>&1 ||
    cu_soft_fail "could not start a GuiAssert desktop session (see $CU_RUN_DIR/setup.log)"
  # Negative control: before the canvas is up, OCR does not read its words.
  "$AH" desktop ocr --json >"$CU_RUN_DIR/ocr-before.json" 2>"$CU_RUN_DIR/ocr-before.err" ||
    cu_soft_fail "desktop ocr failed on the empty session"
  if ocr_text "$CU_RUN_DIR/ocr-before.json" | grep -qi "Hello"; then
    echo "FAIL: OCR read the canvas words before the canvas existed"
    exit 1
  fi
  echo "==> Launching canvas fixture with known text..."
  cu_ga_launch "$CU_RUN_DIR/launch.json" -- python3 -c "$CANVAS_PY" >>"$CU_RUN_DIR/setup.log" 2>&1 ||
    cu_soft_fail "the canvas fixture did not come up in the session (see $CU_RUN_DIR/setup.log)"
  # `desktop launch` returns once the window is mapped; its first draw can
  # still be pending (a missed draw fails the word check, it cannot pass it).
  sleep 1
  echo "  canvas fixture running (PID=$CU_LAST_PID)"
  echo "==> Step 1: Taking screenshot of canvas fixture..."
  "$AH" desktop screenshot --json --output "$SCREENSHOT_PATH" >"$CU_RUN_DIR/screenshot.json" ||
    cu_soft_fail "desktop screenshot failed"
else
  # Native-only prerequisites: the native OCR, capture and session tools.
  for cmd in tesseract grim; do
    if ! command -v "$cmd" &>/dev/null; then
      echo "SKIP: missing prerequisite: $cmd"
      exit 0
    fi
  done
  # Check for sway or existing Wayland session
  if [[ -z "${WAYLAND_DISPLAY:-}" ]] && ! command -v sway &>/dev/null; then
    echo "SKIP: No Wayland compositor and sway not available"
    exit 0
  fi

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

  echo "==> Launching canvas fixture with known text..."
  python3 -c "$CANVAS_PY" &
  FIXTURE_PID=$!
  sleep 3
  echo "  canvas fixture running (PID=$FIXTURE_PID)"

  echo "==> Step 1: Taking screenshot of canvas fixture..."
  grim "$SCREENSHOT_PATH" 2>/dev/null || {
    echo "SKIP: grim screenshot failed"
    exit 0
  }
fi

# -----------------------------------------------------------------------
# Step 1: the screenshot shows the fixture
# -----------------------------------------------------------------------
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
OCR_JSON="$OUTPUT_DIR/ocr.json"
"$AH" desktop ocr --json >"$OCR_JSON" 2>&1 || {
  echo "FAIL: OCR command exited with error"
  cat "$OCR_JSON"
  exit 1
}

# Validate JSON
if ! jq . "$OCR_JSON" >/dev/null 2>&1; then
  echo "FAIL: OCR output is not valid JSON"
  cat "$OCR_JSON"
  exit 1
fi
echo "  OCR output is valid JSON"

OCR_TEXT=$(ocr_text "$OCR_JSON")
if [[ -z "$OCR_TEXT" ]]; then
  echo "FAIL: OCR returned no text"
  jq . "$OCR_JSON"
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

if cu_guiassert; then
  # Every word box is in desktop coordinates, inside the session's display.
  jq -e '(.words | length) > 0 and ([.words[] | .bbox |
    .[0] >= 0 and .[1] >= 0 and .[0] + .[2] <= 1280 and .[1] + .[3] <= 800] | all)' "$OCR_JSON" >/dev/null || {
    echo "FAIL: OCR word boxes are not inside the session's 1280x800 display"
    exit 1
  }
fi

echo ""
echo "PASS: OCR extracted expected text from canvas fixture"
