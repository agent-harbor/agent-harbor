#!/usr/bin/env bash
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# Keep confirming what the ledger still lists: every pass cuts the `unchecked` findings, then the `edit-pending`
# findings that name no question, into confirmation batches (make_ledger_batches.py) and runs a deferred_driver over
# each set until its batches are collected. Nothing runs while a pass has no findings left. One set at a time, so
# the host that runs the sessions is never loaded beyond --max-running.
#
#   ledger_sweep.sh [pipeline-root]      (run from a directory whose electron-app has the built ask fix)
set -u
here=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)
data=$(cd "$here/.." && pwd)
root=${1:-$HOME/spec-review-run-pipeline}
n=0
while true; do
  for state in unchecked edit-pending; do
    n=$((n + 1))
    out=$HOME/spec-review-run-sweep$n
    extra=()
    [ "$state" = edit-pending ] && extra=(--skip-question-refs)
    summary=$(python3 "$here/make_ledger_batches.py" --ledger "$data/ledgers/finding-states" --rounds-org "$root/rounds.org" \
      --tables "$HOME"/spec-review-run*/table.json --out "$out" --state "$state" "${extra[@]}" 2>&1 | tail -1)
    echo "$(date +%FT%T) $state: $summary" >>"$root/sweep.log"
    case "$summary" in "0 findings"*) continue ;; esac
    ln -s "$HOME/spec-review-run-deferred/reports" "$out/reports"
    python3 "$here/deferred_driver.py" --root "$out" --prefix "s$n" --max-running 3 --per-project 2 >>"$out/driver.log" 2>&1
  done
  sleep 1800
done
