#!/usr/bin/env bash
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

# Check Test Environment
#
# Validates that the development environment is properly configured for running
# the full test suite. This script consolidates all prerequisite checks into a
# single command that can be run locally or in CI.
#
# This script delegates to existing check scripts where possible:
#   - check-test-filesystems.sh: ZFS/Btrfs/APFS/FSKit status
#   - check-ah-fs-snapshots-daemon.sh: Daemon status
#
# And adds additional checks for:
#   - User namespace support (sandbox tests)
#   - Required binaries
#   - Passwordless sudo
#   - sbx-helper binary
#
# Usage:
#   ./scripts/check-test-environment.sh [OPTIONS]
#
# Options:
#   --ci          CI mode: exit with error if critical checks fail
#   --quiet       Only output errors and warnings
#   --help        Show this help message
#
# Exit codes:
#   0 - All checks passed (or non-critical failures in non-CI mode)
#   1 - Critical checks failed (blocks test execution)
#   2 - Some capabilities unavailable (tests will skip affected matrix cells)

set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd "$SCRIPT_DIR/.." && pwd)"

# Options
CI_MODE=false
QUIET=false

# Parse arguments
while [[ $# -gt 0 ]]; do
  case "$1" in
  --ci)
    CI_MODE=true
    shift
    ;;
  --quiet)
    QUIET=true
    shift
    ;;
  --help | -h)
    head -n 32 "$0" | tail -n 30 | sed 's/^# \?//'
    exit 0
    ;;
  *)
    echo "Unknown option: $1" >&2
    exit 1
    ;;
  esac
done

# Tracking variables
CRITICAL_FAILURES=()
WARNINGS=()

# Helper functions
log_section() {
  if ! $QUIET; then
    echo ""
    echo "$1"
    echo "----------------------"
  fi
}

log_check() {
  local name="$1"
  local status="$2"
  local message="$3"

  if $QUIET && [[ "$status" == "ok" ]]; then
    return
  fi

  case "$status" in
  ok)
    echo "✅ $name: $message"
    ;;
  warning)
    echo "⚠️  $name: $message"
    WARNINGS+=("$name: $message")
    ;;
  error)
    echo "❌ $name: $message"
    CRITICAL_FAILURES+=("$name: $message")
    ;;
  skip)
    echo "⏭️  $name: $message"
    ;;
  esac
}

# =============================================================================
# Critical checks (required for test execution)
# =============================================================================

check_user_namespaces() {
  if [[ "$(uname -s)" != "Linux" ]]; then
    log_check "User namespaces" "skip" "Not on Linux"
    return
  fi

  if unshare -U true 2>/dev/null; then
    log_check "User namespaces" "ok" "Available (sandbox tests will run)"
  else
    log_check "User namespaces" "error" "Blocked - sandbox tests will fail"
    echo "   Fix: Enable unprivileged user namespaces on the host system"
    echo "   NixOS: security.unprivilegedUsernsClone = true"
  fi
}

check_required_binaries() {
  local missing=()

  for bin in git cargo rustc; do
    if ! command -v "$bin" >/dev/null 2>&1; then
      missing+=("$bin")
    fi
  done

  if [[ ${#missing[@]} -gt 0 ]]; then
    log_check "Required binaries" "error" "Missing: ${missing[*]}"
  else
    log_check "Required binaries" "ok" "All present (git, cargo, rustc)"
  fi
}

# =============================================================================
# Capability checks (tests will skip if unavailable)
# =============================================================================

check_sudo() {
  if sudo -n true 2>/dev/null; then
    log_check "Passwordless sudo" "ok" "Available"
  else
    log_check "Passwordless sudo" "warning" "Not available (some setup commands need sudo)"
  fi
}

check_test_filesystems() {
  if [[ "$(uname -s)" != "Linux" ]]; then
    log_check "Test filesystems" "skip" "ZFS/Btrfs checks skipped on non-Linux"
    return
  fi

  # Delegate to the existing check script
  local check_script="$SCRIPT_DIR/check-test-filesystems.sh"
  if [[ ! -x "$check_script" ]]; then
    log_check "Test filesystems" "warning" "check-test-filesystems.sh not found"
    return
  fi

  # Run the check and capture exit code
  if $QUIET; then
    if "$check_script" >/dev/null 2>&1; then
      log_check "Test filesystems" "ok" "Ready (run check-test-filesystems for details)"
    else
      log_check "Test filesystems" "warning" "Not fully configured (snapshot tests may skip)"
      echo "   Fix: Run 'just create-test-filesystems' to set up test filesystems"
    fi
  else
    echo ""
    echo "--- Delegating to check-test-filesystems.sh ---"
    if "$check_script"; then
      log_check "Test filesystems" "ok" "Ready"
    else
      log_check "Test filesystems" "warning" "Not fully configured (snapshot tests may skip)"
      echo "   Fix: Run 'just create-test-filesystems' to set up test filesystems"
    fi
    echo "--- End check-test-filesystems.sh ---"
  fi
}

check_daemon() {
  # Delegate to the existing check script (which handles daemonctl binary check)
  local check_script="$SCRIPT_DIR/check-ah-fs-snapshots-daemon.sh"
  if [[ ! -x "$check_script" ]]; then
    log_check "FS snapshots daemon" "warning" "check-ah-fs-snapshots-daemon.sh not found"
    return
  fi

  # Run the check and capture exit code
  if $QUIET; then
    if "$check_script" >/dev/null 2>&1; then
      log_check "FS snapshots daemon" "ok" "Running"
    else
      log_check "FS snapshots daemon" "warning" "Not running"
      echo "   Fix: Run 'just start-ah-fs-snapshots-daemon'"
    fi
  else
    echo ""
    echo "--- Delegating to check-ah-fs-snapshots-daemon.sh ---"
    if "$check_script"; then
      log_check "FS snapshots daemon" "ok" "Running"
    else
      log_check "FS snapshots daemon" "warning" "Not running"
      echo "   Fix: Run 'just start-ah-fs-snapshots-daemon'"
    fi
    echo "--- End check-ah-fs-snapshots-daemon.sh ---"
  fi
}

# Xvfb availability marker file path (used by tests to skip if Xvfb is unavailable)
XVFB_AVAILABLE_MARKER="${REPO_ROOT}/.ci-xvfb-available"

check_xvfb() {
  # Xvfb is only available/needed on Linux
  if [[ "$(uname -s)" != "Linux" ]]; then
    log_check "Xvfb" "skip" "Not on Linux (X11 not needed)"
    return
  fi

  # Check if Xvfb binary is available in PATH
  if ! command -v Xvfb >/dev/null 2>&1; then
    log_check "Xvfb" "warning" "Binary not found in PATH"
    echo "   Fix: Ensure xorg.xorgserver is in your nix dev shell"
    rm -f "$XVFB_AVAILABLE_MARKER"
    return
  fi

  # Try to actually start Xvfb briefly to verify it works
  # This catches cases where the binary exists but can't run (e.g., missing libraries,
  # kernel features, or permissions in MicroVM environments)
  local test_display=":99"
  local xvfb_pid=""
  local xvfb_works=false

  # Find an unused display number (start from 99)
  local display_num=99
  while [ -e "/tmp/.X${display_num}-lock" ] || [ -e "/tmp/.X11-unix/X${display_num}" ]; do
    display_num=$((display_num + 1))
    if [[ $display_num -gt 150 ]]; then
      log_check "Xvfb" "warning" "Could not find free display number"
      rm -f "$XVFB_AVAILABLE_MARKER"
      return
    fi
  done
  test_display=":${display_num}"

  # Try to start Xvfb
  if Xvfb "$test_display" -screen 0 640x480x24 -nolisten tcp &>/dev/null & then
    xvfb_pid=$!
    # Give it a moment to start
    sleep 0.5

    # Check if the process is still running (didn't crash immediately)
    if kill -0 "$xvfb_pid" 2>/dev/null; then
      # Try to verify with xdpyinfo if available
      if command -v xdpyinfo >/dev/null 2>&1; then
        if DISPLAY="$test_display" xdpyinfo >/dev/null 2>&1; then
          xvfb_works=true
        fi
      else
        # No xdpyinfo, but Xvfb started and is running - assume it works
        xvfb_works=true
      fi
    fi

    # Clean up the test Xvfb instance
    kill "$xvfb_pid" 2>/dev/null || true
    wait "$xvfb_pid" 2>/dev/null || true
  fi

  if $xvfb_works; then
    log_check "Xvfb" "ok" "Available and working (GUI tests will run)"
    # Create marker file that tests can check
    touch "$XVFB_AVAILABLE_MARKER"
    # Also export environment variable for the current shell
    export AH_XVFB_AVAILABLE=1
  else
    log_check "Xvfb" "warning" "Binary found but failed to start (GUI tests will skip)"
    echo "   Note: This may be expected in MicroVM or containerized environments"
    rm -f "$XVFB_AVAILABLE_MARKER"
    export AH_XVFB_AVAILABLE=0
  fi
}

# =============================================================================
# Main execution
# =============================================================================

main() {
  if ! $QUIET; then
    echo "============================================================"
    echo "Agent Harbor Test Environment Check"
    echo "============================================================"
  fi

  log_section "Critical Requirements:"
  check_user_namespaces
  check_required_binaries

  log_section "Optional Capabilities:"
  check_sudo
  check_test_filesystems
  check_daemon
  check_xvfb

  if ! $QUIET; then
    echo ""
    echo "============================================================"
    echo "Summary"
    echo "============================================================"
  fi

  if [[ ${#CRITICAL_FAILURES[@]} -gt 0 ]]; then
    echo ""
    echo "❌ Critical failures (${#CRITICAL_FAILURES[@]}):"
    for failure in "${CRITICAL_FAILURES[@]}"; do
      echo "   - $failure"
    done
  fi

  if [[ ${#WARNINGS[@]} -gt 0 ]]; then
    echo ""
    echo "⚠️  Warnings (${#WARNINGS[@]}):"
    for warning in "${WARNINGS[@]}"; do
      echo "   - $warning"
    done
    echo ""
    echo "Tests will skip unavailable capabilities. To enable all tests:"
    echo "  1. Run 'just create-test-filesystems' (requires sudo)"
    echo "  2. Run 'just start-ah-fs-snapshots-daemon'"
  fi

  if [[ ${#CRITICAL_FAILURES[@]} -eq 0 ]] && [[ ${#WARNINGS[@]} -eq 0 ]]; then
    echo ""
    echo "✅ All checks passed! Test environment is fully configured."
  elif [[ ${#CRITICAL_FAILURES[@]} -eq 0 ]]; then
    echo ""
    echo "✅ Critical checks passed. Tests can run (some may skip)."
  fi

  # Exit codes
  if [[ ${#CRITICAL_FAILURES[@]} -gt 0 ]]; then
    if $CI_MODE; then
      exit 1
    fi
  fi

  if [[ ${#WARNINGS[@]} -gt 0 ]]; then
    exit 2
  fi

  exit 0
}

main
