#!/usr/bin/env bash
# Copyright 2025 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# e2e_linux_appium_backend_attaches_to_gtk_fixture
# -------------------------------------------------
# Integration test for M2.a1: Start Appium with AT-SPI driver, attach to a
# GTK fixture application, and verify `ah desktop tree` returns a
# valid accessibility tree.
#
# Prerequisites (all must be available for the test to run):
#   - sway (headless Wayland compositor)
#   - AT-SPI D-Bus session bus
#   - Appium server with appium-linux-driver installed
#   - A GTK fixture application (e.g., a simple GTK3/4 window)
#
# The test is skipped if any prerequisite is missing.

set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd "$SCRIPT_DIR/../.." && pwd)"

# Out of the GuiAssert desktop substrate's scope (see
# run_linux_computer_use_suite.sh): it tests the native Appium backend itself. This test exercises the
# native substrate, so it selects it; GuiAssert is the Linux default.
export AH_DESKTOP_SUBSTRATE=native

echo "=== e2e_linux_appium_backend_attaches_to_gtk_fixture ==="

# Only run on Linux
if [[ "$(uname -s)" != "Linux" ]]; then
  echo "SKIP: This test only runs on Linux"
  exit 0
fi

# Check prerequisites
for cmd in sway appium jq; do
  if ! command -v "$cmd" &>/dev/null; then
    echo "SKIP: missing prerequisite: $cmd"
    exit 0
  fi
done

# Check that AT-SPI D-Bus interface is available
if ! pkg-config --exists atspi-2 2>/dev/null; then
  echo "SKIP: AT-SPI2 (atspi-2) not found via pkg-config"
  exit 0
fi

# Check that the Appium Linux driver is installed
if ! appium driver list --installed 2>/dev/null | grep -qi "linux"; then
  echo "SKIP: Appium linux driver not installed"
  echo "  Install with: appium driver install --source=npm appium-linux-driver"
  exit 0
fi

# -----------------------------------------------------------------------
# Build the CLI
# -----------------------------------------------------------------------
echo "==> Building ah CLI..."
cargo build -p ah-cli --quiet 2>/dev/null || cargo build -p ah-cli
if [[ -n "${CARGO_TARGET_DIR:-}" ]]; then
  if [[ "$CARGO_TARGET_DIR" = /* ]]; then
    TARGET_DIR="$CARGO_TARGET_DIR"
  else
    TARGET_DIR="$REPO_ROOT/$CARGO_TARGET_DIR"
  fi
else
  TARGET_DIR="$REPO_ROOT/target"
fi
AH="$TARGET_DIR/debug/ah"

# -----------------------------------------------------------------------
# Start headless sway (if not already running under one)
# -----------------------------------------------------------------------
SWAY_PID=""
APPIUM_PID=""
FIXTURE_PID=""
cleanup() {
  [ -n "$FIXTURE_PID" ] && kill "$FIXTURE_PID" 2>/dev/null || true
  [ -n "$APPIUM_PID" ] && kill "$APPIUM_PID" 2>/dev/null || true
  [ -n "$SWAY_PID" ] && kill "$SWAY_PID" 2>/dev/null || true
}
trap cleanup EXIT

if [[ -z "${WAYLAND_DISPLAY:-}" ]]; then
  echo "==> Starting headless sway..."
  WLR_BACKENDS=headless sway &
  SWAY_PID=$!
  # Wait for sway to create its socket
  for i in $(seq 1 30); do
    if [[ -n "$(find "${XDG_RUNTIME_DIR:-/run/user/$(id -u)}" -name 'wayland-*' -type s 2>/dev/null | head -1)" ]]; then
      WAYLAND_DISPLAY=$(basename "$(find "${XDG_RUNTIME_DIR:-/run/user/$(id -u)}" -name 'wayland-*' -type s 2>/dev/null | head -1)")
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
# Start Appium server
# -----------------------------------------------------------------------
echo "==> Starting Appium server..."
appium --port 4723 --log-level error &
APPIUM_PID=$!

# Wait for Appium to be ready
for i in $(seq 1 30); do
  if curl -s -o /dev/null -w "%{http_code}" http://127.0.0.1:4723/status 2>/dev/null | grep -q "200"; then
    break
  fi
  sleep 0.5
done

if ! curl -s -o /dev/null -w "%{http_code}" http://127.0.0.1:4723/status 2>/dev/null | grep -q "200"; then
  echo "SKIP: Appium server did not start in time"
  exit 0
fi
echo "  Appium running (PID=$APPIUM_PID)"

# -----------------------------------------------------------------------
# Launch a GTK fixture application
# -----------------------------------------------------------------------
# Use a simple GTK3 window via Python as the fixture.
echo "==> Launching GTK fixture..."
if command -v python3 &>/dev/null; then
  python3 -c "
import gi
gi.require_version('Gtk', '3.0')
from gi.repository import Gtk, GLib

win = Gtk.Window(title='GTK Test Fixture')
win.set_default_size(400, 300)
box = Gtk.Box(orientation=Gtk.Orientation.VERTICAL, spacing=6)
box.set_margin_top(10)
box.set_margin_start(10)
label = Gtk.Label(label='Username')
entry = Gtk.Entry()
entry.set_text('admin')
button = Gtk.Button(label='Submit')
box.pack_start(label, False, False, 0)
box.pack_start(entry, False, False, 0)
box.pack_start(button, False, False, 0)
win.add(box)
win.show_all()

# Keep running for 60 seconds then quit
GLib.timeout_add_seconds(60, Gtk.main_quit)
Gtk.main()
" &
  FIXTURE_PID=$!
  sleep 2
  echo "  GTK fixture running (PID=$FIXTURE_PID)"
else
  echo "SKIP: python3 not available for GTK fixture"
  exit 0
fi

# -----------------------------------------------------------------------
# Run the tree command and validate
# -----------------------------------------------------------------------
echo "==> Running 'ah desktop tree --json'..."
OUTPUT=$("$AH" desktop tree --json 2>&1) || {
  echo "FAIL: tree command exited with error:"
  echo "$OUTPUT"
  exit 1
}

echo "==> Validating tree output..."

# Must be valid JSON
if ! echo "$OUTPUT" | jq . >/dev/null 2>&1; then
  echo "FAIL: output is not valid JSON"
  echo "$OUTPUT"
  exit 1
fi

# Must have required top-level fields
for field in path role name states actions; do
  VAL=$(echo "$OUTPUT" | jq -r ".$field // empty")
  if [[ -z "$VAL" ]]; then
    echo "FAIL: missing required field '$field' in root node"
    echo "$OUTPUT" | jq .
    exit 1
  fi
done

ROLE=$(echo "$OUTPUT" | jq -r '.role')
echo "  root role=$ROLE"

# The tree should have at least one node (the root)
echo "  Tree structure valid"

# ---------------------------------------------------------------------------
# Golden contract comparison
# ---------------------------------------------------------------------------
echo "==> Comparing tree against golden contract..."

GOLDEN="$REPO_ROOT/fixtures/computer-use/gtk/golden-contract.json"
if [[ ! -f "$GOLDEN" ]]; then
  echo "FAIL: Golden contract not found at $GOLDEN"
  exit 1
fi

# Extract required roles from the golden contract
REQUIRED_ROLES=$(jq -r '.requiredRoles[]' "$GOLDEN")
echo "  Required roles: $(echo $REQUIRED_ROLES | tr '\n' ', ')"

# Check that each required role appears somewhere in the actual tree
# Walk the tree recursively to collect all roles
ALL_ROLES=$(echo "$OUTPUT" | jq -r '.. | .role? // empty' | sort -u)

MISSING_ROLES=""
for role in $REQUIRED_ROLES; do
  if ! echo "$ALL_ROLES" | grep -qi "^${role}$"; then
    MISSING_ROLES="$MISSING_ROLES $role"
  fi
done

if [[ -n "$MISSING_ROLES" ]]; then
  echo "FAIL: Missing required roles from golden contract:$MISSING_ROLES"
  echo "  Actual roles found: $(echo $ALL_ROLES | tr '\n' ', ')"
  exit 1
fi
echo "  All required roles present in tree"

# Check that required states appear somewhere in the tree
REQUIRED_STATES=$(jq -r '.requiredStates[]' "$GOLDEN")
ALL_STATES=$(echo "$OUTPUT" | jq -r '.. | .states? // empty | .[]?' | sort -u)

MISSING_STATES=""
for state in $REQUIRED_STATES; do
  if ! echo "$ALL_STATES" | grep -qi "^${state}$"; then
    MISSING_STATES="$MISSING_STATES $state"
  fi
done

if [[ -n "$MISSING_STATES" ]]; then
  echo "FAIL: Missing required states from golden contract:$MISSING_STATES"
  echo "  Actual states found: $(echo $ALL_STATES | tr '\n' ', ')"
  exit 1
fi
echo "  All required states present in tree"

# Check that the fixture's expected top-level elements are present
# (e.g., there should be elements named "Username", "Password", "Login", etc.)
GOLDEN_NAMES=$(jq -r '.. | .name? // empty' "$GOLDEN" | sort -u)
TREE_NAMES=$(echo "$OUTPUT" | jq -r '.. | .name? // empty' | sort -u)

MATCHED_NAMES=0
TOTAL_GOLDEN_NAMES=$(echo "$GOLDEN_NAMES" | wc -w)
for name in $GOLDEN_NAMES; do
  if echo "$TREE_NAMES" | grep -qi "$name"; then
    MATCHED_NAMES=$((MATCHED_NAMES + 1))
  fi
done

echo "  Golden contract names matched: $MATCHED_NAMES / $TOTAL_GOLDEN_NAMES"
if [[ "$MATCHED_NAMES" -lt 2 ]]; then
  echo "FAIL: Too few golden contract element names found in tree"
  exit 1
fi

echo ""
echo "PASS: Appium AT-SPI backend attached to GTK fixture and returned valid tree"
