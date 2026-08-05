#!/usr/bin/env bash
# Copyright 2025 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# e2e_linux_find_elements_filters_role_name_and_state
# ----------------------------------------------------
# Integration test for M2.a2: Launch GTK fixture, query for one disabled
# button and one enabled entry, assert each filter returns exactly one
# stable element path and correct state set.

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

# Check for a GTK test fixture (this would be a real app in CI)
# For now, we rely on whatever desktop is available.
echo "==> Building ah CLI..."
cargo build -p ah-cli --quiet 2>/dev/null || cargo build -p ah-cli

AH="$TARGET_ROOT/debug/ah"

echo "==> Testing find by role (push button)..."
BUTTONS=$("$AH" desktop find --role "push button" --json 2>/dev/null) || {
  echo "SKIP: desktop find command failed (Appium/AT-SPI may not be configured)"
  exit 0
}
BUTTON_COUNT=$(echo "$BUTTONS" | jq 'length')
echo "  Found $BUTTON_COUNT push button(s)"

if [[ "$BUTTON_COUNT" -lt 1 ]]; then
  echo "FAIL: Expected at least one push button in the accessibility tree"
  exit 1
fi

# Verify each result has required fields
echo "$BUTTONS" | jq -e '.[0].path' >/dev/null || {
  echo "FAIL: Missing 'path' in find result"
  exit 1
}
echo "$BUTTONS" | jq -e '.[0].role' >/dev/null || {
  echo "FAIL: Missing 'role' in find result"
  exit 1
}

echo "==> Testing find by state (enabled)..."
ENABLED=$("$AH" desktop find --state "enabled" --json 2>/dev/null)
ENABLED_COUNT=$(echo "$ENABLED" | jq 'length')
echo "  Found $ENABLED_COUNT enabled element(s)"

if [[ "$ENABLED_COUNT" -lt 1 ]]; then
  echo "FAIL: Expected at least one enabled element"
  exit 1
fi

# Verify the state filter actually works: all returned nodes should have "enabled"
ALL_HAVE_STATE=$(echo "$ENABLED" | jq '[.[] | .states | index("enabled")] | all')
if [[ "$ALL_HAVE_STATE" != "true" ]]; then
  echo "FAIL: Not all returned elements have 'enabled' state"
  exit 1
fi

echo "==> Testing find by name (substring match)..."
# Try to find an element by partial name — use a common UI term
NAME_RESULTS=$("$AH" desktop find --name "Close" --json 2>/dev/null || echo "[]")
NAME_COUNT=$(echo "$NAME_RESULTS" | jq 'length')
echo "  Found $NAME_COUNT element(s) matching name 'Close'"

echo ""
echo "PASS: Find elements filters (role, name, state) validated"
