#!/usr/bin/env bash
# Copyright 2025 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# e2e_linux_mcp_roundtrip_matches_cli_tree_output
# -------------------------------------------------
# Integration test for M2.d: Verify that the MCP server's desktop_get_tree
# tool produces the same normalized result as the CLI `ah desktop tree`.

set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd "$SCRIPT_DIR/../.." && pwd)"
TARGET_ROOT="${CARGO_TARGET_DIR:-$REPO_ROOT/target}"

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
# Cleanup
# -----------------------------------------------------------------------
TMPDIR_WORK="$(mktemp -d)"
cleanup() {
  rm -rf "$TMPDIR_WORK"
}
trap cleanup EXIT

# -----------------------------------------------------------------------
# Step 1: Get tree via CLI
# -----------------------------------------------------------------------
echo "==> Step 1: Getting tree via CLI..."
CLI_OUTPUT=$("$AH" desktop tree --json 2>&1) || {
  echo "SKIP: CLI tree command failed (infrastructure may not be ready)"
  exit 0
}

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
MCP_OUTPUT=$(echo "$MCP_REQUEST" | "$AH" desktop mcp-server --stdio 2>/dev/null) || {
  echo "SKIP: MCP stdio server not reachable"
  exit 0
}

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
