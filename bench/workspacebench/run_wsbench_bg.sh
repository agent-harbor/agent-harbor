#!/usr/bin/env bash
# Copyright 2025 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

set -euo pipefail

if [ $# -lt 2 ]; then
  cat <<'USAGE'
Usage:
  bench/workspacebench/run_wsbench_bg.sh <run_name> <workspace_bench_args...>

Example (AgentFS + CoW, 2 instances):
  bench/workspacebench/run_wsbench_bg.sh stabletests-agentfs-cow-ci1-i2 \
    --repo /run/user/$(id -u)/agentfs/agent-harbor-base \
    --strategy ah --fs-snapshots agentfs --working-copy cow-overlay --instances 2 \
    -- cargo test -j 1 -- --test-threads=1

Example (git worktrees, 2 instances):
  bench/workspacebench/run_wsbench_bg.sh stabletests-git-worktree-ci1-i2 \
    --repo "$(pwd)" \
    --strategy git-worktree --instances 2 \
    -- cargo test -j 1 -- --test-threads=1

Notes:
  - Sets CI=1 and CARGO_TERM_COLOR=never for determinism/headless stability.
  - Writes logs/results under test-runs/workspacebench/<run_name>-<timestamp>/.
  - Starts the run in the background and prints the out_dir + PID.
USAGE
  exit 2
fi

RUN_NAME="$1"
shift

REPO_ROOT="$(git rev-parse --show-toplevel)"
RUNNER="$REPO_ROOT/target/debug/workspace_bench"

if [ ! -x "$RUNNER" ]; then
  echo "workspace_bench binary not found at $RUNNER"
  echo "Build it with: cargo build -p ah-cli --features agentfs --bin workspace_bench"
  exit 1
fi

TS="$(date -u +%Y%m%d-%H%M%S)"
OUT_DIR="$REPO_ROOT/test-runs/workspacebench/${RUN_NAME}-${TS}"
mkdir -p "$OUT_DIR"

CI=1 CARGO_TERM_COLOR=never "$RUNNER" --out-dir "$OUT_DIR" "$@" >"$OUT_DIR/runner.log" 2>&1 &
PID=$!

echo "$PID" >"$OUT_DIR/runner.pid"
echo "out_dir=$OUT_DIR"
echo "pid=$PID"
echo "tail -n 50 \"$OUT_DIR/runner.log\""
