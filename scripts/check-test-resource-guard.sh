#!/usr/bin/env bash
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

# Nextest setup script — fails fast if tests are not run through
# scripts/run-test-suite.sh, which sets up cgroup memory limits and
# worktree-specific tmux sockets.

if [[ "${AH_TEST_RESOURCE_GUARD:-}" = "1" ]]; then
  # Enable verbose logging in interpose shims so test failures capture
  # full traces. Write to $NEXTEST_ENV so nextest passes them to test binaries.
  if [[ -n "${NEXTEST_ENV:-}" ]]; then
    echo "AGENTFS_INTERPOSE_LOG=1" >>"$NEXTEST_ENV"
    echo "STACKABLE_HOOKS_LOG=1" >>"$NEXTEST_ENV"
  fi
  exit 0
fi

echo ""
echo "=========================================================================="
echo "ERROR: Tests must be run through scripts/run-test-suite.sh"
echo ""
echo "  This wrapper sets up cgroup memory limits (prevents OOM) and"
echo "  worktree-specific tmux sockets (prevents cross-fire)."
echo ""
echo "  Use:  just test-rust"
echo "  Or narrow: just test-rust-package <crate> / just test-rust-single <name>"
echo ""
echo "  Read scripts/run-test-suite.sh to understand why this guard exists"
echo "  and how it can be bypassed (only when you know it is safe)."
echo "=========================================================================="
echo ""
exit 1
