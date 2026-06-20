#!/usr/bin/env bash
# Copyright 2025 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# e2e_linux_doctor_reports_capabilities
# -------------------------------------
# Integration test for M0.b: Run `ah desktop doctor --json` and validate
# the output against the provisional capability schema.

set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd "$SCRIPT_DIR/../.." && pwd)"

# Only run on Linux
if [[ "$(uname -s)" != "Linux" ]]; then
  echo "SKIP: This test only runs on Linux"
  exit 0
fi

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

echo "==> Running 'ah desktop doctor --json'..."
if ! OUTPUT=$("$AH" desktop doctor --json 2>&1); then
  echo "FAIL: ah desktop doctor failed:"
  echo "$OUTPUT"
  exit 1
fi

echo "==> Validating JSON structure..."

# Check that jq is available
if ! command -v jq &>/dev/null; then
  echo "FAIL: missing required Nix-managed command: jq"
  exit 1
fi

# Validate top-level fields
HOST=$(echo "$OUTPUT" | jq -r '.host')
EXEC_MODE=$(echo "$OUTPUT" | jq -r '.executionMode')
CAP_COUNT=$(echo "$OUTPUT" | jq '.capabilities | length')

if [[ -z "$HOST" || "$HOST" == "null" ]]; then
  echo "FAIL: missing 'host' field"
  echo "$OUTPUT" | jq .
  exit 1
fi

if [[ -z "$EXEC_MODE" || "$EXEC_MODE" == "null" ]]; then
  echo "FAIL: missing 'executionMode' field"
  echo "$OUTPUT" | jq .
  exit 1
fi

echo "  host=$HOST executionMode=$EXEC_MODE capabilities=$CAP_COUNT"

if [[ "$CAP_COUNT" -lt 1 ]]; then
  echo "FAIL: no capabilities reported"
  exit 1
fi

# Required feature keys
REQUIRED_FEATURES=("tree.read" "tree.write" "screenshot" "recording" "ocr" "screen_reader" "remote_view")

for feat in "${REQUIRED_FEATURES[@]}"; do
  ENTRY=$(echo "$OUTPUT" | jq -r --arg f "$feat" '.capabilities[] | select(.feature == $f)')
  if [[ -z "$ENTRY" ]]; then
    echo "FAIL: missing capability entry for feature '$feat'"
    exit 1
  fi

  STATE=$(echo "$ENTRY" | jq -r '.state')
  case "$STATE" in
  supported | available | degraded | unavailable) ;;
  *)
    echo "FAIL: feature '$feat' has invalid state '$STATE'"
    exit 1
    ;;
  esac

  # Verify 'requires' is an array
  REQ_TYPE=$(echo "$ENTRY" | jq -r '.requires | type')
  if [[ "$REQ_TYPE" != "array" ]]; then
    echo "FAIL: feature '$feat' has non-array 'requires' field (got $REQ_TYPE)"
    exit 1
  fi

  echo "  $feat: state=$STATE"
done

echo ""
echo "PASS: All capability schema validations succeeded"
