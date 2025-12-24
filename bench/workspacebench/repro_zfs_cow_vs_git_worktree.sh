#!/usr/bin/env bash
# Copyright 2025 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

set -euo pipefail

if [ "${1:-}" = "-h" ] || [ "${1:-}" = "--help" ]; then
  cat <<'USAGE'
Reproduce “real disk” CoW savings vs git worktrees on a ZFS-backed Linux host.

Prereqs:
  - Underlying filesystem for the run output dir is ZFS (script uses `zfs list` accounting).
  - AgentFS mount already running and accessible at $WSBENCH_AGENTFS_MOUNT
    (defaults to /run/user/<uid>/agentfs-wsbench).
  - `jq` installed.

Environment overrides:
  WSBENCH_COMMIT=<sha>            (default: repo HEAD)
  WSBENCH_INSTANCES=5             (default: 5)
  WSBENCH_PRIME_FRACTION=0.5      (default: 0.5)
  WSBENCH_AGENTFS_MOUNT=/path     (default: /run/user/<uid>/agentfs-wsbench)
  WSBENCH_OUT_ROOT=/tmp/<dir>     (default: /tmp/wsbench-cow-vs-worktree-<timestamp>)

Outputs:
  Creates $WSBENCH_OUT_ROOT with:
    - agentfs-prime0.5/ (prime.log, run.json, summary.txt)
    - agentfs-iN/       (run.json, summary.txt, instance logs)
    - git-iN/           (run.json, summary.txt, instance logs)

Printed results:
  - ZFS used deltas (physical bytes) for prime-only / AgentFS i=N / git i=N
  - Setup + first-test + exit time summaries (min/median/max) for AgentFS and git runs

Example:
  WSBENCH_AGENTFS_MOUNT="/run/user/$(id -u)/agentfs-wsbench" \
    bench/workspacebench/repro_zfs_cow_vs_git_worktree.sh
USAGE
  exit 0
fi

need() {
  if ! command -v "$1" >/dev/null 2>&1; then
    echo "missing dependency: $1" >&2
    exit 1
  fi
}

need git
need df
need jq
need zfs

REPO_ROOT="$(git rev-parse --show-toplevel)"
RUNNER="$REPO_ROOT/target/debug/workspace_bench"

COMMIT_RAW="${WSBENCH_COMMIT:-HEAD}"
COMMIT="$(git -C "$REPO_ROOT" rev-parse "$COMMIT_RAW")"
COMMIT_SHORT="${COMMIT:0:12}"
INSTANCES="${WSBENCH_INSTANCES:-5}"
PRIME_FRACTION="${WSBENCH_PRIME_FRACTION:-0.5}"
AGENTFS_MOUNT="${WSBENCH_AGENTFS_MOUNT:-/run/user/$(id -u)/agentfs-wsbench}"
OUT_ROOT="${WSBENCH_OUT_ROOT:-/tmp/wsbench-cow-vs-worktree-$(date -u +%Y%m%d-%H%M%S)}"

mkdir -p "$OUT_ROOT"

if [ ! -x "$RUNNER" ]; then
  echo "workspace_bench binary not found at $RUNNER" >&2
  echo "build it with: cargo build -p ah-cli --features agentfs --bin workspace_bench" >&2
  exit 1
fi

if [ ! -e "$AGENTFS_MOUNT/.agentfs/control" ]; then
  echo "AgentFS mount not found (missing $AGENTFS_MOUNT/.agentfs/control)" >&2
  echo "Start the snapshots daemon first; see bench/workspacebench/WorkspaceBench-CoW-vs-GitWorktrees.spec.md" >&2
  exit 1
fi

FSTYPE="$(df -PT "$OUT_ROOT" | awk 'NR==2 {print $2}')"
if [ "$FSTYPE" != "zfs" ]; then
  echo "OUT_ROOT is not on ZFS: OUT_ROOT=$OUT_ROOT fstype=$FSTYPE" >&2
  echo "df -PT $OUT_ROOT:" >&2
  df -PT "$OUT_ROOT" >&2 || true
  exit 1
fi

DATASET="$(df -PT "$OUT_ROOT" | awk 'NR==2 {print $1}')"
echo "zfs_dataset=$DATASET"

AGENTFS_BASE_REPO="$AGENTFS_MOUNT/agent-harbor-wsbench-base-$COMMIT_SHORT"
if [ ! -d "$AGENTFS_BASE_REPO" ]; then
  echo "Creating AgentFS base worktree: $AGENTFS_BASE_REPO"
  git -C "$REPO_ROOT" -c core.symlinks=false worktree add --detach "$AGENTFS_BASE_REPO" "$COMMIT"
fi

BASE_HEAD="$(git -C "$AGENTFS_BASE_REPO" rev-parse HEAD)"
if [ "$BASE_HEAD" != "$COMMIT" ]; then
  echo "AgentFS base HEAD mismatch: $AGENTFS_BASE_REPO is at $BASE_HEAD, expected $COMMIT" >&2
  exit 1
fi

GIT_BASE_REPO="$OUT_ROOT/git-base-repo-$COMMIT_SHORT"
if [ -d "$GIT_BASE_REPO" ]; then
  echo "Refusing to overwrite existing $GIT_BASE_REPO" >&2
  exit 1
fi

cleanup() {
  git -C "$REPO_ROOT" worktree remove -f "$GIT_BASE_REPO" >/dev/null 2>&1 || true
}
trap cleanup EXIT

echo "Creating git base worktree: $GIT_BASE_REPO"
git -C "$REPO_ROOT" worktree add --detach "$GIT_BASE_REPO" "$COMMIT"

WORKLOAD=(
  cargo
  test
  -j
  1
  -p
  agentfs-core
  -p
  ah-agents
  -p
  agent-browser-profiles
  --lib
  --tests
  --bins
  --
  --test-threads=1
)

RUN_PRIME="$OUT_ROOT/agentfs-prime0.5"
RUN_AGENTFS="$OUT_ROOT/agentfs-i$INSTANCES"
RUN_GIT="$OUT_ROOT/git-i$INSTANCES"

echo "Running prime-only (agentfs base, fraction=$PRIME_FRACTION): $RUN_PRIME"
CI=1 CARGO_TERM_COLOR=never "$RUNNER" --no-du --repo "$AGENTFS_BASE_REPO" --out-dir "$RUN_PRIME" \
  --strategy ah --fs-snapshots agentfs --working-copy cow-overlay \
  --prime-only --prime-fraction "$PRIME_FRACTION" -- "${WORKLOAD[@]}"

echo "Running AgentFS CoW i=$INSTANCES: $RUN_AGENTFS"
CI=1 CARGO_TERM_COLOR=never "$RUNNER" --no-du --repo "$AGENTFS_BASE_REPO" --out-dir "$RUN_AGENTFS" \
  --strategy ah --fs-snapshots agentfs --working-copy cow-overlay \
  --instances "$INSTANCES" -- "${WORKLOAD[@]}"

echo "Running git worktree i=$INSTANCES: $RUN_GIT"
CI=1 CARGO_TERM_COLOR=never "$RUNNER" --no-du --repo "$GIT_BASE_REPO" --out-dir "$RUN_GIT" \
  --strategy git-worktree --instances "$INSTANCES" -- "${WORKLOAD[@]}"

for run_dir in "$RUN_PRIME" "$RUN_AGENTFS" "$RUN_GIT"; do
  got_head="$(jq -r '.git_head // empty' "$run_dir/run.json")"
  if [ "$got_head" != "$COMMIT" ]; then
    echo "git_head mismatch for $run_dir: got $got_head expected $COMMIT" >&2
    exit 1
  fi
  got_dataset="$(jq -r '.zfs_dataset // empty' "$run_dir/run.json")"
  if [ "$got_dataset" != "$DATASET" ]; then
    echo "zfs_dataset mismatch for $run_dir: got $got_dataset expected $DATASET" >&2
    exit 1
  fi
done

prime_used="$(jq -r '.zfs_used_bytes_delta_before_cleanup // empty' "$RUN_PRIME/run.json")"
agentfs_used="$(jq -r '.zfs_used_bytes_delta_before_cleanup // empty' "$RUN_AGENTFS/run.json")"
git_used="$(jq -r '.zfs_used_bytes_delta_before_cleanup // empty' "$RUN_GIT/run.json")"

echo
echo "=== Results (ZFS used bytes delta, before cleanup) ==="
echo "prime_only_used_delta=$prime_used"
echo "agentfs_used_delta=$agentfs_used"
echo "git_worktree_used_delta=$git_used"

python3 - <<PY
agentfs = int("$agentfs_used")
git = int("$git_used")
ratio = (git / agentfs) if agentfs else float("inf")
print(f"git/agentfs_ratio={ratio:.2f}")
print(f"agentfs_kib={agentfs/1024:.1f}")
print(f"git_gib={git/1024**3:.3f}")
PY

echo
echo "=== Timings (ms, min/median/max) ==="

python3 - <<PY
import json
from pathlib import Path

def stats(instance_results, field):
    vals = [r.get(field) for r in instance_results]
    vals = [v for v in vals if v is not None]
    vals.sort()
    if not vals:
        return None
    return (vals[0], vals[len(vals) // 2], vals[-1])

def fmt(s):
    return "-" if s is None else f"{s[0]}/{s[1]}/{s[2]}"

def load(path):
    with open(path, "r", encoding="utf-8") as f:
        return json.load(f)

agentfs_run = load(Path("$RUN_AGENTFS") / "run.json")
git_run = load(Path("$RUN_GIT") / "run.json")

agentfs_instances = agentfs_run.get("instance_results", [])
git_instances = git_run.get("instance_results", [])

a_setup = stats(agentfs_instances, "t_setup_ms")
a_first_test = stats(agentfs_instances, "t_first_test_ms")
a_first_test_since_cargo = stats(agentfs_instances, "t_first_test_since_cargo_ms")
a_exit = stats(agentfs_instances, "t_exit_ms")

g_setup = stats(git_instances, "t_setup_ms")
g_first_test = stats(git_instances, "t_first_test_ms")
g_first_test_since_cargo = stats(git_instances, "t_first_test_since_cargo_ms")
g_exit = stats(git_instances, "t_exit_ms")

print(f"agentfs_setup_ms_min_med_max={fmt(a_setup)}")
print(f"agentfs_first_test_ms_min_med_max={fmt(a_first_test)}")
print(f"agentfs_first_test_since_cargo_ms_min_med_max={fmt(a_first_test_since_cargo)}")
print(f"agentfs_exit_ms_min_med_max={fmt(a_exit)}")
print(f"git_worktree_setup_ms_min_med_max={fmt(g_setup)}")
print(f"git_worktree_first_test_ms_min_med_max={fmt(g_first_test)}")
print(f"git_worktree_first_test_since_cargo_ms_min_med_max={fmt(g_first_test_since_cargo)}")
print(f"git_worktree_exit_ms_min_med_max={fmt(g_exit)}")

if a_first_test is not None and g_first_test is not None and a_first_test[1] != 0:
    print(f"first_test_ms_git/agentfs_ratio={g_first_test[1] / a_first_test[1]:.2f}")
if a_exit is not None and g_exit is not None and a_exit[1] != 0:
    print(f"exit_ms_git/agentfs_ratio={g_exit[1] / a_exit[1]:.2f}")
PY

echo
echo "Run dirs:"
echo "  prime=$RUN_PRIME"
echo "  agentfs=$RUN_AGENTFS"
echo "  git=$RUN_GIT"
