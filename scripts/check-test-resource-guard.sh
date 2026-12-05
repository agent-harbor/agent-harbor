#!/usr/bin/env bash
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

# Nextest setup script — fails fast if tests are not run through
# scripts/run-test-suite.sh, which sets up worktree-specific tmux sockets,
# the test environment and cleanup, and runs the tests under the host's
# RunQuota lease.
#
# This guard is not a CPU or memory authority (the RunQuota lease is): it
# exists for the isolation the wrapper provides, which a lease does not. See
# "Why the resource guard exists" in scripts/run-test-suite.sh.

if [[ "${AH_TEST_RESOURCE_GUARD:-}" = "1" ]]; then
  # scripts/run-test-suite.sh unsets the ambient Agent Harbor variables; a
  # hand-typed `AH_TEST_RESOURCE_GUARD=1 cargo nextest run` keeps them, and
  # then (with `AH_BIN`) tests the installed `ah` rather than this checkout's
  # build. Only the installed ones are refused; see ah_installed_vars_set.
  # shellcheck source=lib/ambient-ah-vars.sh
  source "$(dirname "${BASH_SOURCE[0]}")/lib/ambient-ah-vars.sh"
  ambient="$(ah_installed_vars_set)"
  if [[ -n "$ambient" ]]; then
    echo ""
    echo "ERROR: this test run inherits Agent Harbor variables that name an installed build:"
    printf '  %s\n' $ambient
    echo ""
    echo "  scripts/run-test-suite.sh unsets them (see scripts/lib/ambient-ah-vars.sh)."
    echo "  Use the \`just test-*\` targets, or unset them before running cargo directly."
    echo ""
    exit 1
  fi
  # Enable verbose logging in interpose shims so test failures capture
  # full traces. Write to $NEXTEST_ENV so nextest passes them to test binaries.
  if [[ -n "${NEXTEST_ENV:-}" ]]; then
    echo "AGENTHARBORFS_INTERPOSE_LOG=1" >>"$NEXTEST_ENV"
    echo "STACKABLE_HOOKS_LOG=1" >>"$NEXTEST_ENV"
    # Select the checkout's test snapshots daemon for every test process.
    # This script is the setup script of every nextest run (both nextest
    # configurations bind it to `all()`), so a hand-typed
    # `AH_TEST_RESOURCE_GUARD=1 cargo nextest run -p <crate> <filter>` selects
    # it as surely as `just test-rust`; the dev shell does not
    # (specs/FS-Snapshots/FS-Snapshots-Overview.md § "Development Mode").
    echo "AH_DEV_MODE=1" >>"$NEXTEST_ENV"
  fi
  exit 0
fi

echo ""
echo "=========================================================================="
echo "ERROR: Tests must be run through scripts/run-test-suite.sh"
echo ""
echo "  This wrapper sets up worktree-specific tmux sockets (prevents"
echo "  cross-fire between checkouts), the test environment and cleanup,"
echo "  and runs the tests under the host's RunQuota lease."
echo ""
echo "  Use:  just test-rust"
echo "  Or narrow: just test-rust-package <crate> / just test-rust-single <name>"
echo ""
echo "  Read scripts/run-test-suite.sh to understand why this guard exists."
echo "=========================================================================="
echo ""
exit 1
