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
  # Check if daemonctl binary exists first
  local daemonctl_bin="$REPO_ROOT/target/release/ah-fs-snapshots-daemonctl"

  if [[ ! -x "$daemonctl_bin" ]]; then
    log_check "FS snapshots daemon" "warning" "daemonctl not built"
    echo "   Fix: Run 'cargo build --release -p ah-fs-snapshots-daemon'"
    return
  fi

  # Delegate to the existing check script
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

check_sbx_helper() {
  local sbx_helper="$REPO_ROOT/target/release/sbx-helper"

  if [[ -x "$sbx_helper" ]]; then
    log_check "sbx-helper" "ok" "Built at $sbx_helper"
  else
    log_check "sbx-helper" "warning" "Not built (some sandbox tests may fail)"
    if ! $QUIET; then
      echo "   Fix: Run 'just build-sbx-helper-release'"
    fi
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
  check_sbx_helper
  check_test_filesystems
  check_daemon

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
