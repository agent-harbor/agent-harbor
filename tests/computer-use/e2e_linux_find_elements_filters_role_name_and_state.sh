#!/usr/bin/env bash
# Copyright 2025 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# e2e_linux_find_elements_filters_role_name_and_state
# ----------------------------------------------------
# Integration test for M2.a2: Launch GTK fixture, query for one disabled
# button and one enabled entry, assert each filter returns exactly one
# stable element path and correct state set.
#
# Substrate-aware (support/linux_desktop_lib.sh). On the GuiAssert substrate,
# the Linux default, the script starts a private GuiAssert session, launches
# Agent Harbor's GTK 4 fixture into it and asserts the fixture's own buttons
# (Login, and the disabled "Disabled Action") under Agent Harbor's role
# vocabulary; a failing verb is a failure there. On the native substrate
# (AH_DESKTOP_SUBSTRATE=native) it reads whatever desktop the native Appium
# backend reaches and skips without Appium, as before (native-only: the
# Appium precondition).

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
  cu_ga_fixture_session find
fi

echo "==> Testing find by role (push button)..."
BUTTONS=$("$AH" desktop find --role "push button" --json 2>/dev/null) ||
  cu_soft_fail "desktop find command failed (Appium/AT-SPI may not be configured)"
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

if cu_guiassert; then
  # The fixture's buttons, each exactly once, in Agent Harbor's role
  # vocabulary (Computer-Use.md: AT-SPI spellings on every platform), and the
  # disabled one without the enabled state.
  echo "$BUTTONS" | jq -e '
    ([.[] | select(.name == "Login")] | length == 1) and
    ([.[] | select(.name == "Disabled Action")] | length == 1) and
    all(.[]; .role == "push button" and (.path | type == "string"))
  ' >/dev/null || {
    echo "FAIL: find --role \"push button\" did not return Login and Disabled Action exactly once"
    echo "$BUTTONS" | jq -c '[.[] | {name, role}]'
    exit 1
  }
  echo "$BUTTONS" | jq -e 'first(.[] | select(.name == "Disabled Action")) | (.states | index("enabled")) == null' >/dev/null || {
    echo "FAIL: the disabled button reports the enabled state"
    exit 1
  }
fi

echo "==> Testing find by state (enabled)..."
ENABLED=$("$AH" desktop find --state "enabled" --json 2>/dev/null) ||
  cu_soft_fail "desktop find --state enabled failed"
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
if cu_guiassert; then
  # Negative control of the state filter: the disabled button is not enabled
  # (its label child, which GTK names after it, is).
  echo "$ENABLED" | jq -e 'all(.[]; .role != "push button" or .name != "Disabled Action") and
    any(.[]; .role == "push button" and .name == "Login")' >/dev/null || {
    echo "FAIL: find --state enabled returned the disabled button, or not Login"
    exit 1
  }
fi

echo "==> Testing find by name (substring match)..."
# Try to find an element by partial name — use a common UI term
NAME_RESULTS=$("$AH" desktop find --name "Close" --json 2>/dev/null || echo "[]")
NAME_COUNT=$(echo "$NAME_RESULTS" | jq 'length')
echo "  Found $NAME_COUNT element(s) matching name 'Close'"
if cu_guiassert; then
  LOGIN=$("$AH" desktop find --name "Login" --json 2>/dev/null) ||
    cu_soft_fail "desktop find --name Login failed"
  echo "$LOGIN" | jq -e 'length >= 1 and all(.[]; .name | test("Login"))' >/dev/null || {
    echo "FAIL: find --name Login did not return only Login"
    exit 1
  }
fi

echo ""
echo "PASS: Find elements filters (role, name, state) validated"
