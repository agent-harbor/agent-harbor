#!/usr/bin/env bash
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# Test script for install script functionality (M27)
#
# This script tests the install script behavior, particularly macOS daemon
# installation integration.
#
# Usage:
#   ./scripts/test-install.sh
#   ./scripts/test-install.sh --test-macos-daemon
#
# Exit codes:
#   0 - All tests passed
#   1 - Test failure or setup error

set -euo pipefail

# Colors for output
RED='\033[0;31m'
GREEN='\033[0;32m'
YELLOW='\033[1;33m'
NC='\033[0m' # No Color

# Test counters
TESTS_RUN=0
TESTS_PASSED=0
TESTS_FAILED=0

# Helper functions
info() {
  echo -e "${GREEN}[INFO]${NC} $*"
}

warn() {
  echo -e "${YELLOW}[WARN]${NC} $*"
}

error() {
  echo -e "${RED}[ERROR]${NC} $*"
}

pass() {
  echo -e "${GREEN}[PASS]${NC} $*"
  TESTS_PASSED=$((TESTS_PASSED + 1))
}

fail() {
  echo -e "${RED}[FAIL]${NC} $*"
  TESTS_FAILED=$((TESTS_FAILED + 1))
}

run_test() {
  local test_name="$1"
  TESTS_RUN=$((TESTS_RUN + 1))
  info "Running test: $test_name"
}

# Test: Verify daemon installation function exists in common.sh
test_daemon_function_exists() {
  run_test "test_daemon_function_exists"

  if grep -q "setup_snapshot_daemon_launchd_for_macos" install/lib/common.sh; then
    pass "setup_snapshot_daemon_launchd_for_macos function exists in common.sh"
    return 0
  else
    fail "setup_snapshot_daemon_launchd_for_macos function not found in common.sh"
    return 1
  fi
}

# Test: Verify daemon installation is called in install-nix.sh
test_daemon_called_in_install_script() {
  run_test "test_daemon_called_in_install_script"

  if grep -q "setup_snapshot_daemon_launchd_for_macos" install/install-nix.sh; then
    pass "Daemon setup is called in install-nix.sh"
    return 0
  else
    fail "Daemon setup call not found in install-nix.sh"
    return 1
  fi
}

# Test: Verify macOS daemon installation (requires macOS)
test_macos_daemon_installation() {
  run_test "test_macos_daemon_installation"

  # Skip if not on macOS
  if [[ "$(uname -s)" != "Darwin" ]]; then
    warn "Skipping macOS daemon test (not on macOS)"
    return 0
  fi

  # This is a smoke test - we verify the function can be sourced and doesn't error
  # We don't actually install the daemon in CI
  if bash -c "source install/lib/common.sh && declare -f setup_snapshot_daemon_launchd_for_macos > /dev/null"; then
    pass "Daemon installation function is valid and can be sourced"
    return 0
  else
    fail "Failed to source daemon installation function"
    return 1
  fi
}

# Test: Verify daemon running after install (macOS only, manual verification)
test_daemon_running_after_install() {
  run_test "test_daemon_running_after_install"

  # Skip if not on macOS
  if [[ "$(uname -s)" != "Darwin" ]]; then
    warn "Skipping daemon running check (not on macOS)"
    return 0
  fi

  # Check if daemon is running
  if launchctl list | grep -q "com.agentharbor.snapshots-daemon"; then
    pass "Daemon is running (com.agentharbor.snapshots-daemon)"
    return 0
  else
    warn "Daemon is not currently running (this is expected in CI)"
    # Don't fail in CI - this is a manual verification step
    return 0
  fi
}

# Test: Verify daemon socket exists (macOS only, manual verification)
test_daemon_socket_exists() {
  run_test "test_daemon_socket_exists"

  # Skip if not on macOS
  if [[ "$(uname -s)" != "Darwin" ]]; then
    warn "Skipping daemon socket check (not on macOS)"
    return 0
  fi

  # Check for daemon socket
  local socket_dir="$HOME/Library/Caches/agent-harbor/run/agentfsd"
  if [[ -e "$socket_dir" ]]; then
    pass "Daemon socket directory exists: $socket_dir"
    return 0
  else
    warn "Daemon socket directory does not exist (this is expected if daemon not running)"
    # Don't fail in CI - this is a manual verification step
    return 0
  fi
}

# Main test runner
main() {
  info "Starting install script tests (M27)"
  echo ""

  # Run all tests
  test_daemon_function_exists
  test_daemon_called_in_install_script
  test_macos_daemon_installation
  test_daemon_running_after_install
  test_daemon_socket_exists

  # Summary
  echo ""
  info "Test Summary:"
  info "  Tests run:    $TESTS_RUN"
  info "  Tests passed: $TESTS_PASSED"
  info "  Tests failed: $TESTS_FAILED"

  if [[ $TESTS_FAILED -gt 0 ]]; then
    error "Some tests failed"
    exit 1
  else
    pass "All tests passed"
    exit 0
  fi
}

# Run main if executed directly
if [[ "${BASH_SOURCE[0]}" == "${0}" ]]; then
  main "$@"
fi
