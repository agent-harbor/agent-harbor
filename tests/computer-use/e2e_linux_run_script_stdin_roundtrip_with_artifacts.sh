#!/usr/bin/env bash
# Copyright 2025 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# e2e_linux_run_script_stdin_roundtrip_with_artifacts
# ----------------------------------------------------
# Integration test for M2.c: Pipe a script to `ah desktop run-script`,
# assert exit zero, stdout is valid JSON, and declared artifacts exist on disk.

set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd "$SCRIPT_DIR/../.." && pwd)"
TARGET_ROOT="${CARGO_TARGET_DIR:-$REPO_ROOT/target}"

echo "=== e2e_linux_run_script_stdin_roundtrip_with_artifacts ==="

# Only run on Linux
if [[ "$(uname -s)" != "Linux" ]]; then
  echo "SKIP: This test only runs on Linux"
  exit 0
fi

# Check prerequisites
for cmd in jq node; do
  if ! command -v "$cmd" &>/dev/null; then
    echo "SKIP: missing prerequisite: $cmd"
    exit 0
  fi
done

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
# Set up output directory and cleanup
# -----------------------------------------------------------------------
OUTPUT_DIR="$(mktemp -d)"
cleanup() {
  rm -rf "$OUTPUT_DIR"
}
trap cleanup EXIT

echo "==> Output directory: $OUTPUT_DIR"

# -----------------------------------------------------------------------
# Pipe a script via stdin that uses the desktop API and writes an artifact
# -----------------------------------------------------------------------
echo "==> Running script via stdin..."

SCRIPT_CONTENT='
// Fetch the accessibility tree
const tree = await desktop.tree();

// Take a screenshot — this creates an artifact
const screenshot = await desktop.screenshot({ output: "__OUTPUT_DIR__/test-artifact.png" });

// Return structured JSON result
return {
  treeRole: tree.role || "unknown",
  screenshotPath: screenshot.path || "__OUTPUT_DIR__/test-artifact.png",
  success: true
};
'
# Replace output dir placeholder
SCRIPT_CONTENT="${SCRIPT_CONTENT//__OUTPUT_DIR__/$OUTPUT_DIR}"

OUTPUT=$(echo "$SCRIPT_CONTENT" | "$AH" desktop run-script --output-dir "$OUTPUT_DIR" --json 2>&1) || {
  echo "FAIL: run-script exited with non-zero status"
  echo "$OUTPUT"
  exit 1
}

echo "==> Validating output..."

# Must be valid JSON
if ! echo "$OUTPUT" | jq . >/dev/null 2>&1; then
  echo "FAIL: stdout is not valid JSON"
  echo "$OUTPUT"
  exit 1
fi
echo "  stdout is valid JSON"

# Check that the output contains a success indicator
SUCCESS=$(echo "$OUTPUT" | jq -r '.success // .data.success // empty')
if [[ "$SUCCESS" != "true" ]]; then
  echo "FAIL: script did not report success=true (got '$SUCCESS')"
  echo "$OUTPUT" | jq .
  exit 1
fi
echo "  script execution succeeded (success=true)"

# Verify the specific artifact file declared in the script exists
EXPECTED_ARTIFACT="$OUTPUT_DIR/test-artifact.png"
if [[ ! -f "$EXPECTED_ARTIFACT" ]]; then
  echo "FAIL: expected artifact not found at $EXPECTED_ARTIFACT"
  ls -la "$OUTPUT_DIR"
  exit 1
fi
echo "  expected artifact exists: test-artifact.png"

# Verify the artifact has non-trivial size (real PNG, not empty)
ARTIFACT_SIZE=$(stat -c%s "$EXPECTED_ARTIFACT" 2>/dev/null || stat -f%z "$EXPECTED_ARTIFACT" 2>/dev/null)
if [[ "$ARTIFACT_SIZE" -lt 100 ]]; then
  echo "FAIL: artifact test-artifact.png is suspiciously small ($ARTIFACT_SIZE bytes)"
  exit 1
fi
echo "  artifact size: $ARTIFACT_SIZE bytes"

# Verify the JSON output references the artifact path
REPORTED_PATH=$(echo "$OUTPUT" | jq -r '.screenshotPath // .data.screenshotPath // .artifactPath // .data.artifactPath // empty')
if [[ -n "$REPORTED_PATH" ]]; then
  if [[ "$REPORTED_PATH" != *"test-artifact.png"* ]]; then
    echo "FAIL: output JSON screenshotPath does not reference test-artifact.png"
    echo "  reported path: $REPORTED_PATH"
    exit 1
  fi
  echo "  output JSON references correct artifact path"
fi

# Verify the artifact is the only PNG (no duplicates)
PNG_COUNT=$(find "$OUTPUT_DIR" -name '*.png' -type f | wc -l)
if [[ "$PNG_COUNT" -ne 1 ]]; then
  echo "FAIL: expected exactly 1 PNG artifact, found $PNG_COUNT"
  find "$OUTPUT_DIR" -name '*.png' -type f
  exit 1
fi
echo "  exactly 1 PNG artifact (no duplicates)"

echo ""
echo "PASS: Script stdin roundtrip produced valid JSON and artifacts on disk"
