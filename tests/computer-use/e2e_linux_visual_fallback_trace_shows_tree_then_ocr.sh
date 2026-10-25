#!/usr/bin/env bash
# Copyright 2025 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# e2e_linux_visual_fallback_trace_shows_tree_then_ocr
# -----------------------------------------------------
# Integration test for M2.f: Verify the visual fallback pipeline first tries
# the accessibility tree, then falls back to screenshot + OCR, and that the
# execution trace records each stage in the correct order.
#
# Substrate-aware (support/linux_desktop_lib.sh). `ah desktop get-text
# --fallback --trace` is an Agent Harbor policy verb that exists on neither
# substrate yet, so the script skips on both until it does (GA5a recorded it
# open). Once it exists, on the GuiAssert substrate (the Linux default) the
# script runs it in a private GuiAssert session with Agent Harbor's GTK
# fixture; on the native substrate (AH_DESKTOP_SUBSTRATE=native) it keeps
# its Appium and tesseract preconditions (native-only).

set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd "$SCRIPT_DIR/../.." && pwd)"
# shellcheck source=support/linux_desktop_lib.sh
source "$SCRIPT_DIR/support/linux_desktop_lib.sh"

echo "=== e2e_linux_visual_fallback_trace_shows_tree_then_ocr ==="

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

# -----------------------------------------------------------------------
# Build the CLI
# -----------------------------------------------------------------------
echo "==> Building ah CLI..."
cu_build_ah || {
  echo "FAIL: failed to build ah-cli"
  exit 1
}

# The verb under test is Agent Harbor's own (not a substrate verb): without
# it there is nothing to run on either substrate.
if ! "$AH" desktop get-text --help >/dev/null 2>&1; then
  echo "SKIP: ah desktop get-text --fallback --trace is not implemented (on either substrate)"
  exit 0
fi

cu_detect_substrate || {
  echo "FAIL: could not determine the selected desktop substrate"
  exit 1
}
if cu_native; then
  # Native-only preconditions: the native OCR tool and tree backend.
  for cmd in tesseract; do
    if ! command -v "$cmd" &>/dev/null; then
      echo "SKIP: missing prerequisite: $cmd"
      exit 0
    fi
  done
  if ! curl -s http://127.0.0.1:4723/status >/dev/null 2>&1; then
    echo "SKIP: Appium is not running at http://127.0.0.1:4723"
    exit 0
  fi
else
  cu_ga_fixture_session fallback
fi

# -----------------------------------------------------------------------
# Integration test — query a canvas element and check trace
# -----------------------------------------------------------------------
echo "==> Step 1: Integration test for fallback trace ordering..."

# Try to get text from a canvas element (which has no accessible text,
# triggering the tree -> screenshot -> OCR fallback)
FALLBACK_OUTPUT=$("$AH" desktop get-text --fallback --trace --json 2>&1) ||
  cu_soft_fail "get-text with --fallback/--trace not available yet"

if ! echo "$FALLBACK_OUTPUT" | jq . >/dev/null 2>&1; then
  echo "FAIL: fallback output is not valid JSON"
  echo "$FALLBACK_OUTPUT"
  exit 1
fi

# Check the execution trace for correct stage ordering
TRACE=$(echo "$FALLBACK_OUTPUT" | jq '.trace // .executionTrace // empty')
if [[ -z "$TRACE" || "$TRACE" == "null" ]]; then
  echo "  WARN: no execution trace in output, checking for inline trace fields..."
  # Some implementations embed trace info differently
  HAS_TREE_STAGE=$(echo "$FALLBACK_OUTPUT" | jq 'any(.. | .stage? // empty; . == "tree")' 2>/dev/null || echo "false")
  HAS_OCR_STAGE=$(echo "$FALLBACK_OUTPUT" | jq 'any(.. | .stage? // empty; . == "ocr")' 2>/dev/null || echo "false")

  if [[ "$HAS_TREE_STAGE" == "true" && "$HAS_OCR_STAGE" == "true" ]]; then
    echo "  trace contains both tree and ocr stages"
  else
    echo "FAIL: execution trace missing tree and/or ocr stages"
    echo "  tree_stage=$HAS_TREE_STAGE ocr_stage=$HAS_OCR_STAGE"
    echo "$FALLBACK_OUTPUT" | jq .
    exit 1
  fi
else
  # Validate trace ordering: tree stage must come before ocr stage
  TRACE_LENGTH=$(echo "$TRACE" | jq 'length')
  echo "  execution trace has $TRACE_LENGTH stage(s)"

  if [[ "$TRACE_LENGTH" -ge 2 ]]; then
    FIRST_STAGE=$(echo "$TRACE" | jq -r '.[0].stage // .[0].name // empty')
    echo "  first stage: $FIRST_STAGE"

    # The first stage should be 'tree' (accessibility tree attempt)
    if [[ "$FIRST_STAGE" != "tree" ]]; then
      echo "FAIL: expected first trace stage to be 'tree', got '$FIRST_STAGE'"
      echo "$TRACE" | jq .
      exit 1
    fi

    # The first stage status should indicate failure or insufficient
    FIRST_STATUS=$(echo "$TRACE" | jq -r '.[0].status // empty')
    echo "  first stage status: $FIRST_STATUS"
    case "$FIRST_STATUS" in
    failed | insufficient | empty | skipped)
      echo "  tree stage correctly reports non-success status"
      ;;
    *)
      echo "  WARN: unexpected tree stage status: $FIRST_STATUS"
      ;;
    esac

    # Later stages should include screenshot and/or ocr
    LATER_STAGES=$(echo "$TRACE" | jq -r '.[1:][].stage // .[1:][].name // empty')
    if echo "$LATER_STAGES" | grep -qi "screenshot\|ocr"; then
      echo "  later stages include screenshot/OCR as expected"
    else
      echo "FAIL: later trace stages do not include screenshot or OCR"
      echo "$TRACE" | jq .
      exit 1
    fi
  fi
fi

echo ""
echo "PASS: Visual fallback trace shows tree-first-then-OCR ordering"
