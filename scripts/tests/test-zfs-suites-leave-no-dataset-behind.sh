#!/usr/bin/env bash
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

# zfs_test_suites_leave_no_dataset_behind
#
# Runs every real-ZFS test suite that used to leave branch clones and
# snapshots on the shared test dataset, each in its own bounded nextest
# invocation (`--test <binary>`, so the build stays small) through
# scripts/run-test-suite.sh, which takes the host's RunQuota lease, and
# scripts/in-delegated-cgroup.sh, which gives the sandbox suites a cgroup they
# may subdivide, twice:
#
#   1. normally: the tests must pass;
#   2. with AH_TEST_FAIL_AFTER_CREATE=1, which makes the shared ZFS guard
#      (crates/ah-cli/tests/common/host_zfs_isolation.rs, ZfsTestBranches)
#      panic right after a test creates its branch or session clone: the
#      tests fail, as intended.
#
# After each run the test tree (the dataset, its descendants, its
# `-ah_branch_*` clones and all their snapshots) must hold exactly what it
# held before. Before the fix this is red: session_run_snapshot leaves its
# clone even when it passes, and the injected failure leaves the branch_tree
# and branch_exec clones
# (issues/2026-12-06-zfs-test-suites-leave-their-branch-clones-and-snapshots-on-the-shared-test-dataset.org).
#
# It needs what the suites need: the delegated ZFS test dataset and this
# checkout's snapshot daemon (`just create-test-filesystems`,
# `just start-ah-fs-snapshots-daemon`), and a host where no other worktree is
# running ZFS tests at the same time, since another run's datasets would show
# up in the comparison (they are listed with their creation time to tell).
#
# Usage: scripts/tests/test-zfs-suites-leave-no-dataset-behind.sh [suite...]
#   A suite is a test binary name from the table below; default: all.

set -uo pipefail

# A test entry point: the suites must reach this checkout's test snapshot
# daemon, never the machine-wide one (crates/ah-cli/tests/common/host_zfs_isolation.rs).
export AH_DEV_MODE=1

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd "$SCRIPT_DIR/../.." && pwd)"
LOG_DIR="$REPO_ROOT/target/test-logs/zfs-suites-leave-no-dataset-behind"
mkdir -p "$LOG_DIR"
LOG="$LOG_DIR/run-$$.log"
: >"$LOG"

# binary;nextest filterset selecting its real-ZFS cells (for
# sandbox_repository_boundary, the Justfile's SANDBOX_REPOSITORY_BOUNDARY_ZFS_TESTS);modes (`;`, since
# a filterset can contain `|`)
# `sandbox_external_git_dir` runs normally only: its `ah sandbox` removes the
# clone it allocates itself and the test registers nothing, so there is no
# point after a create at which to inject a failure.
SUITES=(
  "session_run_snapshot;all();normal injected"
  "branch_tree;test(/_zfs$/);normal injected"
  "branch_exec;test(/zfs|branch_view|launcher|sigterm/);normal injected"
  "branch_view_live_ah_state;all();normal injected"
  "sandbox_repository_boundary;test(/^(w6f_zfs_whole_workspace_is_writable|w6f_inherited_branch_cli_preserves_launch_cwd|w6g_member_created_branch_static_workspace_commits|w6g_member_create_exec_static_workspace_commits|w6h_saved_branch_survives_source_changes)$/);normal injected"
  "sandbox_external_git_dir;all();normal"
)

DATASET="${AH_ZFS_TEST_DATASET:-}"
if [ -z "$DATASET" ]; then
  for candidate in zfs_root/AH_test_zfs/test_dataset rpool/AH_test_zfs/test_dataset; do
    if zfs list -H -o name "$candidate" >/dev/null 2>&1; then
      DATASET="$candidate"
      break
    fi
  done
fi
[ -n "$DATASET" ] || {
  echo "FAIL: no ZFS test dataset (set AH_ZFS_TEST_DATASET or run just create-test-filesystems)" >&2
  exit 1
}

inventory() {
  zfs list -H -p -t filesystem,snapshot -o name |
    awk -v d="$DATASET" '{
      n = $1; ds = n; sub(/@.*/, "", ds)
      if (ds == d || index(ds, d "/") == 1 || index(ds, d "-ah_") == 1) print n
    }' | LC_ALL=C sort
}

describe_new() {
  local name
  while IFS= read -r name; do
    [ -n "$name" ] || continue
    printf '  %s (created %s)\n' "$name" "$(zfs get -H -o value creation "$name" 2>/dev/null)"
  done
}

selected=("$@")
failures=0
for entry in "${SUITES[@]}"; do
  IFS=';' read -r binary filter modes <<<"$entry"
  if [ "${#selected[@]}" -gt 0 ] && ! printf '%s\n' "${selected[@]}" | grep -Fqx -- "$binary"; then
    continue
  fi
  for mode in $modes; do
    before="$(inventory)" || {
      echo "FAIL: cannot list the ZFS test tree" >&2
      exit 1
    }
    run_log="$LOG_DIR/$binary-$mode-$$.log"
    echo "== $binary ($mode): $run_log" | tee -a "$LOG"
    if [ "$mode" = injected ]; then
      AH_TEST_FAIL_AFTER_CREATE=1 "$REPO_ROOT/scripts/run-test-suite.sh" "$REPO_ROOT/scripts/in-delegated-cgroup.sh" cargo nextest run --locked -p ah-cli --test "$binary" \
        --no-fail-fast -E "$filter" >"$run_log" 2>&1
      status=$?
      # The injected panic must actually have fired, or this run proves nothing.
      if ! grep -q 'injected failure after creating' "$run_log"; then
        echo "FAIL: $binary: the injected failure never fired (status $status)" | tee -a "$LOG" >&2
        failures=$((failures + 1))
      fi
    else
      "$REPO_ROOT/scripts/run-test-suite.sh" "$REPO_ROOT/scripts/in-delegated-cgroup.sh" cargo nextest run --locked -p ah-cli --test "$binary" --no-fail-fast -E "$filter" >"$run_log" 2>&1
      status=$?
      if [ "$status" -ne 0 ]; then
        echo "FAIL: $binary: the suite failed (status $status)" | tee -a "$LOG" >&2
        failures=$((failures + 1))
      fi
    fi
    after="$(inventory)"
    new="$(LC_ALL=C comm -13 <(printf '%s\n' "$before") <(printf '%s\n' "$after"))"
    if [ -n "$new" ]; then
      {
        echo "FAIL: $binary ($mode) left these on the ZFS test tree:"
        printf '%s\n' "$new" | describe_new
      } | tee -a "$LOG" >&2
      failures=$((failures + 1))
    fi
  done
done

size="$(wc -c <"$LOG" | tr -d ' ')"
if [ "$failures" -gt 0 ]; then
  echo "zfs_test_suites_leave_no_dataset_behind: $failures failure(s); log: $LOG ($size bytes)" >&2
  exit 1
fi
echo "zfs_test_suites_leave_no_dataset_behind passed; log: $LOG ($size bytes)"
