#!/usr/bin/env bash
# Copyright 2025 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# e2e_linux_run_script_stdin_roundtrip_with_artifacts
# ----------------------------------------------------
# Integration test for M2.c: Pipe a script to `ah desktop run-script`,
# assert exit zero, stdout is valid JSON, and declared artifacts exist on disk.
#
# The script uses the documented `desktop` API of `ah desktop run-script`
# (specs/Computer-Use/Computer-Use.md: `desktop.getTree()`;
# `desktop.screenshot(filename)` writes the file into --output-dir), on both
# substrates.
#
# Substrate-aware (support/linux_desktop_lib.sh). On the GuiAssert substrate,
# the Linux default, it runs against a private GuiAssert session with Agent
# Harbor's GTK fixture (the script's calls reach GuiAssert's serve
# transport), and the tree it reads must be the fixture's; a failing step is
# a FAIL. On the native substrate (AH_DESKTOP_SUBSTRATE=native) it keeps its
# Appium precondition, as before (native-only).

set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd "$SCRIPT_DIR/../.." && pwd)"
# shellcheck source=support/linux_desktop_lib.sh
source "$SCRIPT_DIR/support/linux_desktop_lib.sh"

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

# -----------------------------------------------------------------------
# Set up output directory and cleanup
# -----------------------------------------------------------------------
OUTPUT_DIR="$(mktemp -d)"
cleanup() {
  local status=$?
  trap - EXIT
  if cu_guiassert && ! cu_ga_session_end >>"$CU_RUN_DIR/teardown.log" 2>&1; then
    echo "FAIL: the GuiAssert session left resources behind (see $CU_RUN_DIR/teardown.log)"
    status=1
  fi
  rm -rf "$OUTPUT_DIR"
  exit "$status"
}
trap cleanup EXIT

if cu_native; then
  # Native-only precondition: the native script runner drives Appium.
  if ! curl -s http://127.0.0.1:4723/status >/dev/null 2>&1; then
    echo "SKIP: Appium is not running at http://127.0.0.1:4723"
    exit 0
  fi
else
  cu_run_dir run-script || {
    echo "FAIL: could not create a run directory"
    exit 1
  }
  echo "==> Starting a private GuiAssert session with the GTK fixture (logs: $CU_RUN_DIR)"
  cu_ga_session_begin "$CU_RUN_DIR" >>"$CU_RUN_DIR/setup.log" 2>&1 ||
    cu_soft_fail "could not start a GuiAssert desktop session (see $CU_RUN_DIR/setup.log)"
  cu_ga_launch_fixture "$CU_RUN_DIR/launch.json" >>"$CU_RUN_DIR/setup.log" 2>&1 ||
    cu_soft_fail "the GTK fixture did not come up in the session (see $CU_RUN_DIR/setup.log)"
fi

echo "==> Output directory: $OUTPUT_DIR"

# -----------------------------------------------------------------------
# Pipe a script via stdin that uses the desktop API and writes an artifact
# -----------------------------------------------------------------------
echo "==> Running script via stdin..."

SCRIPT_CONTENT='
// Fetch the accessibility tree
const tree = await desktop.getTree();

// Take a screenshot into the artifact directory — this creates an artifact
const screenshot = await desktop.screenshot("test-artifact.png");

// Return structured JSON result
const names = [];
(function walk(node) {
  if (!node) return;
  if (node.name) names.push(node.name);
  for (const child of node.children || []) walk(child);
})(tree);
return {
  treeRole: tree.role || "unknown",
  hasFixture: names.includes("Agent Harbor Test Fixture") && names.includes("Login"),
  screenshotPath: screenshot.path || "test-artifact.png",
  success: true
};
'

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
# The script's own result is under `output`; `success` is the runner's.
SUCCESS=$(echo "$OUTPUT" | jq -r '.output.success // .success // .data.success // empty')
if [[ "$SUCCESS" != "true" ]]; then
  echo "FAIL: script did not report success=true (got '$SUCCESS')"
  echo "$OUTPUT" | jq .
  exit 1
fi
echo "  script execution succeeded (success=true)"

if cu_guiassert; then
  # The tree the script read is the fixture's, in the session.
  HAS_FIXTURE=$(echo "$OUTPUT" | jq -r '.output.hasFixture // .hasFixture // .data.hasFixture // empty')
  if [[ "$HAS_FIXTURE" != "true" ]]; then
    echo "FAIL: desktop.getTree() in the script did not read the fixture's tree"
    echo "$OUTPUT" | jq .
    exit 1
  fi
  echo "  the script read the fixture's tree"
fi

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
REPORTED_PATH=$(echo "$OUTPUT" | jq -r '.output.screenshotPath // .screenshotPath // .data.screenshotPath // .artifactPath // .data.artifactPath // empty')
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
