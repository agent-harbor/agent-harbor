#!/usr/bin/env bash
# Copyright 2025 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# e2e_linux_mcp_roundtrip_matches_cli_tree_output
# -------------------------------------------------
# Integration test for M2.d: Verify that the MCP server's desktop_get_tree
# tool produces the same normalized result as the CLI `ah desktop tree`.
#
# Substrate-aware (support/linux_desktop_lib.sh). On the GuiAssert substrate,
# the Linux default, both run against a private GuiAssert session with Agent
# Harbor's GTK fixture (the MCP server over GuiAssert's serve transport, the
# CLI over its CLI transport), the MCP tree is the tool result's text content
# (MCP `tools/call`: `result.content[0].text`), and it must equal the CLI
# tree after normalization and contain the fixture; a failing step is a
# FAIL. On the native substrate (AH_DESKTOP_SUBSTRATE=native) the script
# keeps its Appium precondition and comparison, as before (native-only; the
# native MCP server only describes a call unless an isolated route is set).

set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd "$SCRIPT_DIR/../.." && pwd)"
# shellcheck source=support/linux_desktop_lib.sh
source "$SCRIPT_DIR/support/linux_desktop_lib.sh"

echo "=== e2e_linux_mcp_roundtrip_matches_cli_tree_output ==="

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
cu_detect_substrate || {
  echo "FAIL: could not determine the selected desktop substrate"
  exit 1
}

# -----------------------------------------------------------------------
# Cleanup
# -----------------------------------------------------------------------
TMPDIR_WORK="$(mktemp -d)"
cleanup() {
  local status=$?
  trap - EXIT
  if cu_guiassert && ! cu_ga_session_end >>"$CU_RUN_DIR/teardown.log" 2>&1; then
    echo "FAIL: the GuiAssert session left resources behind (see $CU_RUN_DIR/teardown.log)"
    status=1
  fi
  rm -rf "$TMPDIR_WORK"
  exit "$status"
}
trap cleanup EXIT

if cu_native; then
  # Native-only precondition: the native tree backend is Appium.
  if ! curl -s http://127.0.0.1:4723/status >/dev/null 2>&1; then
    echo "SKIP: Appium is not running at http://127.0.0.1:4723"
    exit 0
  fi
else
  cu_run_dir mcp || {
    echo "FAIL: could not create a run directory"
    exit 1
  }
  echo "==> Starting a private GuiAssert session with the GTK fixture (logs: $CU_RUN_DIR)"
  cu_ga_session_begin "$CU_RUN_DIR" >>"$CU_RUN_DIR/setup.log" 2>&1 ||
    cu_soft_fail "could not start a GuiAssert desktop session (see $CU_RUN_DIR/setup.log)"
  cu_ga_launch_fixture "$CU_RUN_DIR/launch.json" >>"$CU_RUN_DIR/setup.log" 2>&1 ||
    cu_soft_fail "the GTK fixture did not come up in the session (see $CU_RUN_DIR/setup.log)"
fi

# -----------------------------------------------------------------------
# Step 1: Get tree via CLI
# -----------------------------------------------------------------------
echo "==> Step 1: Getting tree via CLI..."
CLI_OUTPUT=$("$AH" desktop tree --json 2>&1) ||
  cu_soft_fail "CLI tree command failed (infrastructure may not be ready)"

if ! echo "$CLI_OUTPUT" | jq . >/dev/null 2>&1; then
  echo "FAIL: CLI tree output is not valid JSON"
  echo "$CLI_OUTPUT"
  exit 1
fi
echo "  CLI tree output is valid JSON"

# Normalize CLI output: sort keys, strip volatile fields (timestamps, sessionId)
echo "$CLI_OUTPUT" | jq -S 'del(.sessionId, .timestamp, .elapsed)' \
  >"$TMPDIR_WORK/cli_tree.json"

# -----------------------------------------------------------------------
# Step 2: Get tree via MCP transport
# -----------------------------------------------------------------------
echo "==> Step 2: Getting tree via MCP transport..."

# Construct an MCP tool call request for desktop_get_tree
MCP_REQUEST='{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"desktop_get_tree","arguments":{}}}'

# Try MCP server via stdio transport
MCP_OUTPUT=$(echo "$MCP_REQUEST" | "$AH" desktop mcp-server --stdio 2>/dev/null) ||
  cu_soft_fail "MCP stdio server not reachable"

if cu_guiassert; then
  # The tool result (MCP tools/call): one text content item holding the tree.
  echo "$MCP_OUTPUT" | jq -e '.result.isError != true and (.result.content[0].type == "text")' >/dev/null || {
    echo "FAIL: desktop_get_tree did not return a text result"
    echo "$MCP_OUTPUT" | head -c 2000
    exit 1
  }
  echo "$MCP_OUTPUT" | jq -S '.result.content[0].text | fromjson | del(.sessionId, .timestamp, .elapsed)' \
    >"$TMPDIR_WORK/mcp_tree.json" || {
    echo "FAIL: the desktop_get_tree text is not a JSON tree"
    exit 1
  }
  jq -e 'any(.. | objects; .role? == "frame" and .name? == "Agent Harbor Test Fixture") and
    any(.. | objects; .name? == "Login")' "$TMPDIR_WORK/mcp_tree.json" >/dev/null || {
    echo "FAIL: the MCP tree does not contain the fixture"
    exit 1
  }
  if diff -q "$TMPDIR_WORK/cli_tree.json" "$TMPDIR_WORK/mcp_tree.json" >/dev/null 2>&1; then
    echo "  CLI and MCP tree outputs match byte-for-byte after normalization"
  else
    echo "FAIL: CLI and MCP tree outputs differ after normalization"
    diff "$TMPDIR_WORK/cli_tree.json" "$TMPDIR_WORK/mcp_tree.json" | head -40 || true
    exit 1
  fi
  echo ""
  echo "PASS: MCP roundtrip matches CLI tree output"
  exit 0
fi

# If we got MCP output, normalize and compare
if echo "$MCP_OUTPUT" | jq . >/dev/null 2>&1; then
  # Extract the result from the MCP response envelope
  MCP_TREE=$(echo "$MCP_OUTPUT" | jq -S '.result // . | del(.sessionId, .timestamp, .elapsed)')
  echo "$MCP_TREE" >"$TMPDIR_WORK/mcp_tree.json"

  # Compare normalized outputs
  if diff -q "$TMPDIR_WORK/cli_tree.json" "$TMPDIR_WORK/mcp_tree.json" >/dev/null 2>&1; then
    echo "  CLI and MCP tree outputs match byte-for-byte after normalization"
  else
    echo "FAIL: CLI and MCP tree outputs differ after normalization"
    diff "$TMPDIR_WORK/cli_tree.json" "$TMPDIR_WORK/mcp_tree.json" || true
    exit 1
  fi
fi

echo ""
echo "PASS: MCP roundtrip matches CLI tree output"
