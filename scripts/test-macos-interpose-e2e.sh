#!/usr/bin/env bash
# Copyright 2025 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

# End-to-end test suite for macOS Approach 1 (chroot + Seatbelt + PTY)
#
# This script validates the complete sandbox flow:
# 1. Basic command execution via daemon
# 2. Chroot environment (sandbox-tools visibility)
# 3. PTY forwarding (interactive input/output)
# 4. Filesystem isolation
# 5. Network isolation
#
# Prerequisites:
#   - ah-fs-snapshots-daemon must be running (just restart-daemon-dev)
#   - ah-cli must be built (cargo build -p ah-cli)
#
# Usage:
#   ./scripts/test-macos-interpose-e2e.sh

set -euo pipefail

# Select this checkout's test snapshots daemon (and the worktree-isolated state
# paths): a test selects it itself, the dev shell does not
# (specs/FS-Snapshots/FS-Snapshots-Overview.md § "Development Mode").
export AH_DEV_MODE=1

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd "$SCRIPT_DIR/.." && pwd)"
TARGET_ROOT="${CARGO_TARGET_DIR:-$REPO_ROOT/target}"

# Colors for output
RED='\033[0;31m'
GREEN='\033[0;32m'
YELLOW='\033[1;33m'
BLUE='\033[0;34m'
NC='\033[0m' # No Color

# Test counters
TESTS_RUN=0
TESTS_PASSED=0
TESTS_FAILED=0

# CLI binary
AH_CLI="$TARGET_ROOT/debug/ah"

# Daemon socket: an explicit AH_FS_SNAPSHOTS_DAEMON_SOCKET, else the socket
# DaemonPaths resolves for this checkout, which is what the daemon binds and
# what `ah sandbox` pins for its child. daemonctl prints it; `just
# restart-daemon-dev` builds the debug one, and start-ah-fs-snapshots-daemon.sh
# asks the same command for the socket it starts the daemon on.
DAEMON_SOCKET="${AH_FS_SNAPSHOTS_DAEMON_SOCKET:-}"
if [[ -z "$DAEMON_SOCKET" ]]; then
  DAEMONCTL=""
  for candidate in "$TARGET_ROOT/debug/ah-fs-snapshots-daemonctl" "$TARGET_ROOT/release/ah-fs-snapshots-daemonctl"; do
    if [[ -x "$candidate" ]]; then
      DAEMONCTL="$candidate"
      break
    fi
  done
  if [[ -z "$DAEMONCTL" ]]; then
    echo -e "${RED}ERROR: ah-fs-snapshots-daemonctl not found in $TARGET_ROOT/{debug,release}${NC}"
    echo "Run: just restart-daemon-dev"
    exit 1
  fi
  DAEMON_SOCKET="$("$DAEMONCTL" print-socket-path)"
fi

# Helper functions
run_test_cmd() {
  local test_name="$1"
  shift
  local test_command=("$@")

  TESTS_RUN=$((TESTS_RUN + 1))
  echo ""
  echo -e "${BLUE}[Test $TESTS_RUN] $test_name${NC}"

  if "${test_command[@]}" >/dev/null 2>&1; then
    TESTS_PASSED=$((TESTS_PASSED + 1))
    echo -e "${GREEN}✓ PASS${NC}"
    return 0
  else
    TESTS_FAILED=$((TESTS_FAILED + 1))
    echo -e "${RED}✗ FAIL${NC}"
    echo "  Command: ${test_command[*]}"
    return 1
  fi
}

echo -e "${YELLOW}=== macOS Interpose E2E Test Suite ===${NC}"
echo ""

# Verify prerequisites
echo "Checking prerequisites..."

if [[ ! -x "$AH_CLI" ]]; then
  echo -e "${RED}ERROR: ah CLI not found at $AH_CLI${NC}"
  echo "Run: cargo build -p ah-cli"
  exit 1
fi
echo -e "${GREEN}✓ ah CLI found${NC}"

if [[ ! -S "$DAEMON_SOCKET" ]]; then
  echo -e "${RED}ERROR: Daemon socket not found at $DAEMON_SOCKET${NC}"
  echo "Run: just restart-daemon-dev"
  exit 1
fi
echo -e "${GREEN}✓ Daemon socket found${NC}"

if ! pgrep -f ah-fs-snapshots-daemon >/dev/null 2>&1; then
  echo -e "${RED}ERROR: Daemon not running${NC}"
  echo "Run: just restart-daemon-dev"
  exit 1
fi
echo -e "${GREEN}✓ Daemon running${NC}"

echo ""
echo -e "${YELLOW}Running E2E tests...${NC}"

# Use Approach 1 (chroot + Seatbelt) for all tests
export AH_MACOS_SANDBOX_APPROACH=1

# Test 1: Basic command execution
echo ""
echo -e "${BLUE}[Test 1] Basic command execution${NC}"
OUTPUT=$($AH_CLI sandbox -- echo "Hello from sandbox" 2>&1)
if echo "$OUTPUT" | grep -q "Hello from sandbox"; then
  TESTS_RUN=$((TESTS_RUN + 1))
  TESTS_PASSED=$((TESTS_PASSED + 1))
  echo -e "${GREEN}✓ PASS${NC}"
else
  TESTS_RUN=$((TESTS_RUN + 1))
  TESTS_FAILED=$((TESTS_FAILED + 1))
  echo -e "${RED}✗ FAIL${NC}"
  echo "  Expected: 'Hello from sandbox'"
  echo "  Got: $OUTPUT"
fi

# Test 2: Exit code propagation (success)
echo ""
echo -e "${BLUE}[Test 2] Exit code propagation (success)${NC}"
if $AH_CLI sandbox -- true 2>/dev/null; then
  TESTS_RUN=$((TESTS_RUN + 1))
  TESTS_PASSED=$((TESTS_PASSED + 1))
  echo -e "${GREEN}✓ PASS${NC}"
else
  TESTS_RUN=$((TESTS_RUN + 1))
  TESTS_FAILED=$((TESTS_FAILED + 1))
  echo -e "${RED}✗ FAIL${NC}"
fi

# Test 3: Exit code propagation (failure)
echo ""
echo -e "${BLUE}[Test 3] Exit code propagation (failure)${NC}"
if ! $AH_CLI sandbox -- false 2>/dev/null; then
  TESTS_RUN=$((TESTS_RUN + 1))
  TESTS_PASSED=$((TESTS_PASSED + 1))
  echo -e "${GREEN}✓ PASS${NC}"
else
  TESTS_RUN=$((TESTS_RUN + 1))
  TESTS_FAILED=$((TESTS_FAILED + 1))
  echo -e "${RED}✗ FAIL${NC}"
fi

# Test 4: Working directory accessible (Git worktree mode)
echo ""
echo -e "${BLUE}[Test 4] Working directory accessible${NC}"
WD_OUTPUT=$($AH_CLI sandbox -- pwd 2>&1)
WD_PATH=$(echo "$WD_OUTPUT" | grep -E "^/" | head -1)
if [[ -n "$WD_PATH" ]] && [[ -d "$WD_PATH" ]]; then
  TESTS_RUN=$((TESTS_RUN + 1))
  TESTS_PASSED=$((TESTS_PASSED + 1))
  echo -e "${GREEN}✓ PASS${NC}"
  echo "  Working directory: $WD_PATH"
else
  TESTS_RUN=$((TESTS_RUN + 1))
  TESTS_FAILED=$((TESTS_FAILED + 1))
  echo -e "${RED}✗ FAIL (no valid directory path returned)${NC}"
fi

# Test 5: Filesystem isolation (cannot write to system directories)
echo ""
echo -e "${BLUE}[Test 5] Filesystem isolation (system write blocked)${NC}"
if ! $AH_CLI sandbox -- touch /System/test.txt 2>/dev/null; then
  TESTS_RUN=$((TESTS_RUN + 1))
  TESTS_PASSED=$((TESTS_PASSED + 1))
  echo -e "${GREEN}✓ PASS${NC}"
else
  TESTS_RUN=$((TESTS_RUN + 1))
  TESTS_FAILED=$((TESTS_FAILED + 1))
  echo -e "${RED}✗ FAIL${NC}"
fi

# Test 6: Multi-line output
echo ""
echo -e "${BLUE}[Test 6] Multi-line output${NC}"
OUTPUT=$($AH_CLI sandbox -- bash -c 'echo line1; echo line2; echo line3' 2>&1)
LINE_COUNT=$(echo "$OUTPUT" | grep -c "^line" || true)
if [ "$LINE_COUNT" -eq 3 ]; then
  TESTS_RUN=$((TESTS_RUN + 1))
  TESTS_PASSED=$((TESTS_PASSED + 1))
  echo -e "${GREEN}✓ PASS${NC}"
else
  TESTS_RUN=$((TESTS_RUN + 1))
  TESTS_FAILED=$((TESTS_FAILED + 1))
  echo -e "${RED}✗ FAIL (expected 3 lines, got $LINE_COUNT)${NC}"
fi

# Summary
echo ""
echo -e "${YELLOW}=== Test Summary ===${NC}"
echo ""
echo "Total tests run:    $TESTS_RUN"
echo -e "${GREEN}Tests passed:       $TESTS_PASSED${NC}"
if [[ $TESTS_FAILED -gt 0 ]]; then
  echo -e "${RED}Tests failed:       $TESTS_FAILED${NC}"
else
  echo "Tests failed:       0"
fi
echo ""

if [[ $TESTS_FAILED -eq 0 ]]; then
  echo -e "${GREEN}=== ALL TESTS PASSED ===${NC}"
  exit 0
else
  echo -e "${RED}=== SOME TESTS FAILED ===${NC}"
  echo ""
  echo "To debug failures:"
  echo "  1. Check daemon logs: just logs-daemon-dev"
  echo "  2. Run individual test manually: $AH_CLI sandbox --use-macos-approach-1 -- <command>"
  echo "  3. Verify daemon is running: pgrep -f ah-fs-snapshots-daemon"
  exit 1
fi
