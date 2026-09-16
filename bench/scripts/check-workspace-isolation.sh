#!/usr/bin/env bash
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# Standalone "did the sandbox leak writes to the host?" checker.
#
# The bench harness's `bench/ah_bench.py` already runs `check_workspace_clean`
# after every `--run-script` cell (see `run_sandboxed_script` ~ line 1283),
# so any cell driven through `just bench-chromium-multi` / `bench-ah-run`
# gets the post-run integrity check for free.
#
# This script is for the bypass case: when a user runs
#
#     ah agent sandbox --fs-snapshots agentharborfs-winfsp -- bash some-workload.sh
#
# directly (without the harness), no Python wrapper is in the loop and no
# integrity check fires. Wrap that pattern with:
#
#     ./bench/scripts/check-workspace-isolation.sh before <workspace>
#     ah agent sandbox --fs-snapshots agentharborfs-winfsp \
#         -- bash some-workload.sh
#     ./bench/scripts/check-workspace-isolation.sh after <workspace>
#
# The "after" invocation diffs the live `git status --porcelain --ignored`
# against the recorded "before" snapshot and exits non-zero if anything
# changed.  A correctly-isolating sandbox produces empty output.
#
# Why git-status rather than mtime / hashes?
#   - Works on any repo (the bench scripts are all git repos)
#   - Catches new files (untracked), modifications (tracked), and
#     ignored-but-present files (build artifacts, fetched submodules,
#     out/Release/, .chromium-bench-workspace/, etc. — the exact things
#     a leaky sandbox would dump)
#   - Matches the bench harness's own check verbatim, so manual + harness
#     runs report leaks identically
#
# Verified against the AgentHarborFS passthrough write-leak regression (first
# seen on the WinFsp transport): this script would have caught the Chromium
# chrome.exe / out/Release leak in 2 seconds.  Note the leak class is not
# WinFsp-specific -- do not use "WinFSP" as shorthand for "AgentHarborFS"; see
# specs/Public/Sandboxing/Local-Sandboxing-on-Windows.md section 1.1.

set -euo pipefail

usage() {
  cat >&2 <<'EOF'
Usage:
  check-workspace-isolation.sh before <workspace>
  check-workspace-isolation.sh after  <workspace>
  check-workspace-isolation.sh both   <workspace> -- <sandbox cmd...>

Modes:
  before   Record the current `git status --porcelain --ignored` of <workspace>
           to <workspace>/.ah-isolation-baseline.txt
  after    Re-run `git status` and diff against the baseline. Exit 0 on no
           change; exit 1 + print the leak diff if any path was created or
           modified.
  both     One-shot wrapper: records baseline, executes the sandbox command
           passed after `--`, then runs the post-check. Exit code is the
           sandbox command's rc UNLESS the post-check fails, in which case
           it's that.
EOF
  exit 2
}

BASELINE_NAME=".ah-isolation-baseline.txt"

cmd_status() {
  local ws="$1"
  if [ ! -d "$ws/.git" ] && ! git -C "$ws" rev-parse --git-dir >/dev/null 2>&1; then
    echo "FATAL: $ws is not a git repository — this checker requires git status to define the post-run integrity surface." >&2
    return 3
  fi
  git -C "$ws" status --porcelain --ignored
}

cmd_before() {
  local ws="$1"
  cmd_status "$ws" >"$ws/$BASELINE_NAME"
  echo "Recorded baseline at $ws/$BASELINE_NAME ($(wc -l <"$ws/$BASELINE_NAME") lines)"
}

cmd_after() {
  local ws="$1"
  local baseline="$ws/$BASELINE_NAME"
  if [ ! -f "$baseline" ]; then
    echo "FATAL: missing baseline at $baseline — run 'before' first." >&2
    return 4
  fi
  local now
  now=$(mktemp)
  # `set -u` + an EXIT trap that references `$now` is fine on this function
  # exit but the same trap fires again when the SCRIPT exits — by then `now`
  # has gone out of scope. Inline the cleanup instead.
  cmd_status "$ws" >"$now" || {
    rm -f "$now"
    return $?
  }
  if diff -q "$baseline" "$now" >/dev/null; then
    echo "Isolation OK — workspace at $ws is byte-identical to the pre-sandbox baseline."
    rm -f "$baseline" "$now"
    return 0
  fi
  echo "Isolation LEAK detected — sandbox writes reached the host workspace." >&2
  echo >&2
  echo "  workspace : $ws" >&2
  echo "  baseline  : $baseline" >&2
  echo "  post-run  : <git status --porcelain --ignored>" >&2
  echo >&2
  echo "Diff (lines starting + are new leaks; - are pre-existing entries that disappeared):" >&2
  diff -u "$baseline" "$now" | tail -50 >&2 || true
  rm -f "$now"
  return 1
}

cmd_both() {
  local ws="$1"
  shift
  if [ "${1:-}" != "--" ]; then
    echo "FATAL: 'both' mode requires '--' followed by the sandbox command." >&2
    usage
  fi
  shift
  cmd_before "$ws"
  set +e
  "$@"
  local rc=$?
  set -e
  set +e
  cmd_after "$ws"
  local check_rc=$?
  set -e
  if [ $check_rc -ne 0 ]; then
    return $check_rc
  fi
  return $rc
}

if [ $# -lt 2 ]; then
  usage
fi

case "$1" in
before)
  shift
  cmd_before "$@"
  ;;
after)
  shift
  cmd_after "$@"
  ;;
both)
  shift
  cmd_both "$@"
  ;;
-h | --help) usage ;;
*)
  echo "Unknown mode: $1" >&2
  usage
  ;;
esac
