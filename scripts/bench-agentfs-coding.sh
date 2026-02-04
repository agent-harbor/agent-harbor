#!/usr/bin/env bash
# Copyright 2025 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd "$SCRIPT_DIR/.." && pwd)"

AH_BINARY="${AH_BINARY:-$REPO_ROOT/target/debug/ah}"
BENCH_RUST_LOG="${BENCH_RUST_LOG:-warn}"

RUNS="${BENCH_RUNS:-5}"
WARMUP_RUNS="${BENCH_WARMUP_RUNS:-1}"
FS_SNAPSHOTS="${BENCH_FS_SNAPSHOTS:-disable}"
RUN_DIR="${BENCH_RUN_DIR:-}"

usage() {
  cat <<'EOF'
Usage:
  scripts/bench-agentfs-coding.sh [OPTIONS] -- <command> [args...]

OPTIONS:
  --runs <n>           Measured runs (default: 5)
  --warmup-runs <n>    Warm-up runs (default: 1)
  --fs-snapshots <p>   Snapshot provider: auto|zfs|btrfs|agentfs|agentfs-fuse|agentfs-interpose|agentfs-fskit|git|disable
  --run-dir <path>     Output directory (default: logs/agentfs-coding-bench-<timestamp>/)
  -h, --help           Show this help

ENV:
  AH_BINARY            Path to the `ah` binary (default: target/debug/ah)
  BENCH_RUST_LOG       RUST_LOG filter used for `ah` (default: warn)
  BENCH_RUNS           Same as --runs
  BENCH_WARMUP_RUNS    Same as --warmup-runs
  BENCH_FS_SNAPSHOTS   Same as --fs-snapshots
  BENCH_RUN_DIR        Same as --run-dir

OUTPUT:
  <run-dir>/results.jsonl  One JSON object per run (warmup + measured)
  <run-dir>/summary.json   Aggregated stats over measured runs
EOF
}

is_uint() {
  [[ "$1" =~ ^[0-9]+$ ]]
}

now_ns() {
  python3 - <<'PY'
import time
print(time.time_ns())
PY
}

COMMAND=()
while [[ $# -gt 0 ]]; do
  case "$1" in
  --runs)
    RUNS="${2:-}"
    shift 2
    ;;
  --warmup-runs)
    WARMUP_RUNS="${2:-}"
    shift 2
    ;;
  --fs-snapshots)
    FS_SNAPSHOTS="${2:-}"
    shift 2
    ;;
  --run-dir)
    RUN_DIR="${2:-}"
    shift 2
    ;;
  -h | --help)
    usage
    exit 0
    ;;
  --)
    shift
    COMMAND=("$@")
    break
    ;;
  *)
    echo "Unknown argument: $1" >&2
    usage >&2
    exit 2
    ;;
  esac
done

if [[ ${#COMMAND[@]} -eq 0 ]]; then
  COMMAND=(bash -lc 'echo "agentfs-coding-bench" >/dev/null')
fi

if ! is_uint "$RUNS"; then
  echo "--runs must be an integer, got: $RUNS" >&2
  exit 2
fi
if ! is_uint "$WARMUP_RUNS"; then
  echo "--warmup-runs must be an integer, got: $WARMUP_RUNS" >&2
  exit 2
fi

case "$FS_SNAPSHOTS" in
auto | zfs | btrfs | agentfs | agentfs-fuse | agentfs-interpose | agentfs-fskit | git | disable) ;;
*)
  echo "Invalid --fs-snapshots: $FS_SNAPSHOTS" >&2
  exit 2
  ;;
esac

if [[ ! -x "$AH_BINARY" ]]; then
  echo "AH_BINARY is not executable: $AH_BINARY" >&2
  echo "Build it with: cargo build -p ah-cli" >&2
  exit 127
fi

TS="$(date +%Y%m%d-%H%M%S)"
if [[ -z "$RUN_DIR" ]]; then
  RUN_DIR="$REPO_ROOT/logs/agentfs-coding-bench-$TS"
fi
mkdir -p "$RUN_DIR"

RESULTS_FILE="$RUN_DIR/results.jsonl"
SUMMARY_FILE="$RUN_DIR/summary.json"
rm -f "$RESULTS_FILE" "$SUMMARY_FILE"

GIT_SHA="$(git -C "$REPO_ROOT" rev-parse HEAD 2>/dev/null || echo "unknown")"
GIT_DIRTY="false"
if [[ -n "$(git -C "$REPO_ROOT" status --porcelain --untracked-files=no 2>/dev/null || true)" ]]; then
  GIT_DIRTY="true"
fi
OS_NAME="$(uname -s)"
OS_ARCH="$(uname -m)"
OS_RELEASE="$(uname -r)"

run_one() {
  local phase="$1"
  local iteration="$2"
  local log_file="$RUN_DIR/run-${phase}-$(printf '%04d' "$iteration").log"
  local log_base
  log_base="$(basename "$log_file")"

  local start_ns end_ns duration_ms start_unix_ms
  start_ns="$(now_ns)"

  set +e
  RUST_LOG="$BENCH_RUST_LOG" "$AH_BINARY" --fs-snapshots "$FS_SNAPSHOTS" agent sandbox -- "${COMMAND[@]}" >"$log_file" 2>&1
  local rc=$?
  set -e

  end_ns="$(now_ns)"
  duration_ms=$(((end_ns - start_ns) / 1000000))
  start_unix_ms=$((start_ns / 1000000))

  python3 - "$RESULTS_FILE" "$phase" "$iteration" "$FS_SNAPSHOTS" "$start_unix_ms" "$duration_ms" "$rc" "$log_base" "${COMMAND[@]}" <<'PY'
import json
import sys

results_path = sys.argv[1]
phase = sys.argv[2]
iteration = int(sys.argv[3])
provider = sys.argv[4]
start_unix_ms = int(sys.argv[5])
duration_ms = int(sys.argv[6])
exit_code = int(sys.argv[7])
log_file = sys.argv[8]
cmd = sys.argv[9:]

obj = {
    "schema": "agentfs-coding-bench/run-v1",
    "phase": phase,
    "iteration": iteration,
    "provider": provider,
    "command": cmd,
    "start_unix_ms": start_unix_ms,
    "duration_ms": duration_ms,
    "exit_code": exit_code,
    "success": exit_code == 0,
    "log_file": log_file,
}

with open(results_path, "a", encoding="utf-8") as f:
    f.write(json.dumps(obj, sort_keys=True) + "\n")
PY

  return "$rc"
}

echo "AgentFS coding benchmark"
echo "  run_dir: $RUN_DIR"
echo "  provider: $FS_SNAPSHOTS"
echo "  warmup_runs: $WARMUP_RUNS"
echo "  runs: $RUNS"

warmup_failures=0
for ((i = 0; i < WARMUP_RUNS; i++)); do
  if ! run_one "warmup" "$i"; then
    warmup_failures=$((warmup_failures + 1))
  fi
done

measured_failures=0
for ((i = 0; i < RUNS; i++)); do
  if ! run_one "measure" "$i"; then
    measured_failures=$((measured_failures + 1))
  fi
done

python3 - "$RESULTS_FILE" "$SUMMARY_FILE" "$GIT_SHA" "$GIT_DIRTY" "$OS_NAME" "$OS_ARCH" "$OS_RELEASE" "$FS_SNAPSHOTS" "$RUNS" "$WARMUP_RUNS" "$warmup_failures" "$measured_failures" "${COMMAND[@]}" <<'PY'
import json
import math
import sys
from pathlib import Path

results_path = Path(sys.argv[1])
summary_path = Path(sys.argv[2])
git_sha = sys.argv[3]
git_dirty = sys.argv[4] == "true"
os_name = sys.argv[5]
os_arch = sys.argv[6]
os_release = sys.argv[7]
provider = sys.argv[8]
measured_runs = int(sys.argv[9])
warmup_runs = int(sys.argv[10])
warmup_failures = int(sys.argv[11])
measured_failures = int(sys.argv[12])
cmd = sys.argv[13:]

def percentile_nearest(sorted_vals: list[int], p: int) -> int | None:
    if not sorted_vals:
        return None
    if p <= 0:
        return sorted_vals[0]
    if p >= 100:
        return sorted_vals[-1]
    k = math.ceil((p / 100) * len(sorted_vals)) - 1
    return sorted_vals[max(0, min(k, len(sorted_vals) - 1))]

runs = []
for line in results_path.read_text(encoding="utf-8").splitlines():
    if not line.strip():
        continue
    runs.append(json.loads(line))

measured = [r for r in runs if r.get("phase") == "measure"]
durations_ok = sorted([int(r["duration_ms"]) for r in measured if int(r.get("exit_code", 1)) == 0])

stats = None
if durations_ok:
    stats = {
        "min": durations_ok[0],
        "max": durations_ok[-1],
        "mean": round(sum(durations_ok) / len(durations_ok), 3),
        "p50": percentile_nearest(durations_ok, 50),
        "p90": percentile_nearest(durations_ok, 90),
        "p99": percentile_nearest(durations_ok, 99),
    }

summary = {
    "schema": "agentfs-coding-bench/summary-v1",
    "git": {"commit": git_sha, "dirty": git_dirty},
    "platform": {"os": os_name, "arch": os_arch, "release": os_release},
    "config": {
        "provider": provider,
        "warmup_runs": warmup_runs,
        "measured_runs": measured_runs,
        "command": cmd,
    },
    "results": {
        "warmup_failures": warmup_failures,
        "measured_failures": measured_failures,
        "measured_successes": len(durations_ok),
        "duration_ms": stats,
    },
    "paths": {
        "results_jsonl": str(results_path),
        "summary_json": str(summary_path),
    },
}

summary_path.write_text(json.dumps(summary, indent=2, sort_keys=True) + "\n", encoding="utf-8")
PY

echo "Wrote:"
echo "  $RESULTS_FILE"
echo "  $SUMMARY_FILE"

if [[ "$measured_failures" -ne 0 ]]; then
  exit 1
fi
