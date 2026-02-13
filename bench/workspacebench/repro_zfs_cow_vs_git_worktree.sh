#!/usr/bin/env bash
# Copyright 2025 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

set -euo pipefail

if [ "${1:-}" = "-h" ] || [ "${1:-}" = "--help" ]; then
  cat <<'USAGE'
Reproduce “real disk” CoW savings vs git worktrees on a ZFS-backed Linux host.

Prereqs:
  - Underlying filesystem for the run output dir is ZFS (script uses `zfs list` accounting).
  - AH snapshots daemon is running and reachable.
  - `jq` installed.

Environment overrides:
  WSBENCH_COMMIT=<sha>            (default: repo HEAD)
  WSBENCH_INSTANCES=5             (default: 5)
  WSBENCH_PRIME_FRACTION=0.5      (default: 0.5)
  WSBENCH_OUT_ROOT=/tmp/<dir>     (default: /tmp/wsbench-cow-vs-worktree-<timestamp>)

Outputs:
  Creates $WSBENCH_OUT_ROOT with:
    - ah-zfs-prime*/    (prime.log, run.json, summary.txt)
    - ah-zfs-cow-iN/    (run.json, summary.txt, instance logs)
    - git-iN/           (run.json, summary.txt, instance logs)

Printed results:
  - ZFS used deltas (physical bytes) for prime-only / AH(zfs+cow) i=N / git i=N
  - Setup + first-test + exit time summaries (min/median/max) for AH and git runs

Example:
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
need python3

REPO_ROOT="$(git rev-parse --show-toplevel)"
RUNNER="$REPO_ROOT/target/debug/workspace_bench"
DAEMONCTL="$REPO_ROOT/target/release/ah-fs-snapshots-daemonctl"

COMMIT_RAW="${WSBENCH_COMMIT:-HEAD}"
COMMIT="$(git -C "$REPO_ROOT" rev-parse "$COMMIT_RAW")"
COMMIT_SHORT="${COMMIT:0:12}"
INSTANCES="${WSBENCH_INSTANCES:-5}"
PRIME_FRACTION="${WSBENCH_PRIME_FRACTION:-0.5}"
OUT_ROOT="${WSBENCH_OUT_ROOT:-/tmp/wsbench-cow-vs-worktree-$(date -u +%Y%m%d-%H%M%S)}"

mkdir -p "$OUT_ROOT"

if [ ! -x "$RUNNER" ]; then
  echo "workspace_bench binary not found at $RUNNER" >&2
  echo "build it with: cargo build -p ah-cli --features \"agentfs zfs\" --bin workspace_bench" >&2
  exit 1
fi

if [ -x "$DAEMONCTL" ]; then
  SOCKET_PATH="${AH_FS_SNAPSHOTS_DAEMON_SOCKET:-$("$DAEMONCTL" print-socket-path)}"
  if ! "$DAEMONCTL" --socket-path "$SOCKET_PATH" ping >/dev/null 2>&1; then
    cat >&2 <<EOF
AH snapshots daemon is not reachable at:
  $SOCKET_PATH

Start it with:
  AGENTFS_FUSE_AUTOMOUNT=0 just start-ah-fs-snapshots-daemon
EOF
    exit 1
  fi
  export AH_FS_SNAPSHOTS_DAEMON_SOCKET="$SOCKET_PATH"
else
  echo "warning: daemonctl not found at $DAEMONCTL; proceeding without explicit socket validation" >&2
fi

if ! [[ "$INSTANCES" =~ ^[1-9][0-9]*$ ]]; then
  echo "WSBENCH_INSTANCES must be a positive integer, got: $INSTANCES" >&2
  exit 1
fi
if ! [[ "$PRIME_FRACTION" =~ ^([0-9]+([.][0-9]+)?|[.][0-9]+)$ ]]; then
  echo "WSBENCH_PRIME_FRACTION must be numeric in [0,1], got: $PRIME_FRACTION" >&2
  exit 1
fi
if ! python3 - "$PRIME_FRACTION" <<'PY'; then
import sys
v = float(sys.argv[1])
sys.exit(0 if 0.0 <= v <= 1.0 else 1)
PY
  echo "WSBENCH_PRIME_FRACTION must be within [0,1], got: $PRIME_FRACTION" >&2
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

BASE_REPO="$OUT_ROOT/base-repo-$COMMIT_SHORT"
if [ -d "$BASE_REPO" ]; then
  echo "Refusing to overwrite existing $BASE_REPO" >&2
  exit 1
fi

cleanup() {
  git -C "$REPO_ROOT" worktree remove -f "$BASE_REPO" >/dev/null 2>&1 || true
}
trap cleanup EXIT

echo "Creating base worktree: $BASE_REPO"
git -C "$REPO_ROOT" -c core.symlinks=false worktree add --detach "$BASE_REPO" "$COMMIT"

BASE_HEAD="$(git -C "$BASE_REPO" rev-parse HEAD)"
if [ "$BASE_HEAD" != "$COMMIT" ]; then
  echo "Base HEAD mismatch: $BASE_REPO is at $BASE_HEAD, expected $COMMIT" >&2
  exit 1
fi

# Fail fast before expensive prime step if zfs provider is unavailable.
PROBE_OUT="$OUT_ROOT/.wsbench-zfs-provider-probe"
echo "Running zfs provider preflight probe: $PROBE_OUT"
if ! CI=1 CARGO_TERM_COLOR=never "$RUNNER" --no-du --repo "$BASE_REPO" --out-dir "$PROBE_OUT" \
  --strategy ah --fs-snapshots zfs --working-copy cow-overlay \
  --instances 1 -- bash -lc "true" >/dev/null 2>&1; then
  echo "zfs provider preflight failed (workspace_bench cannot run --fs-snapshots zfs here)" >&2
  echo "build with: cargo build -p ah-cli --features \"agentfs zfs\" --bin workspace_bench" >&2
  echo "check daemon status with: target/release/ah-fs-snapshots-daemonctl ping" >&2
  exit 1
fi
rm -rf "$PROBE_OUT"

WORKLOAD=(
  cargo
  test
  -j
  1
  -p
  agentfs-core
  -p
  agent-browser-profiles
  --lib
  --tests
  --
  --test-threads=1
)

PRIME_TAG="${PRIME_FRACTION//./_}"
RUN_PRIME="$OUT_ROOT/ah-zfs-prime${PRIME_TAG}"
RUN_AH="$OUT_ROOT/ah-zfs-cow-i$INSTANCES"
RUN_GIT="$OUT_ROOT/git-i$INSTANCES"

echo "Running prime-only (AH zfs+cow base, fraction=$PRIME_FRACTION): $RUN_PRIME"
CI=1 CARGO_TERM_COLOR=never "$RUNNER" --no-du --repo "$BASE_REPO" --out-dir "$RUN_PRIME" \
  --strategy ah --fs-snapshots zfs --working-copy cow-overlay \
  --prime-only --prime-fraction "$PRIME_FRACTION" -- "${WORKLOAD[@]}"

echo "Running AH zfs+cow-overlay i=$INSTANCES: $RUN_AH"
CI=1 CARGO_TERM_COLOR=never "$RUNNER" --no-du --repo "$BASE_REPO" --out-dir "$RUN_AH" \
  --strategy ah --fs-snapshots zfs --working-copy cow-overlay \
  --instances "$INSTANCES" -- "${WORKLOAD[@]}"

echo "Running git worktree i=$INSTANCES: $RUN_GIT"
CI=1 CARGO_TERM_COLOR=never "$RUNNER" --no-du --repo "$BASE_REPO" --out-dir "$RUN_GIT" \
  --strategy git-worktree --instances "$INSTANCES" -- "${WORKLOAD[@]}"

for run_dir in "$RUN_PRIME" "$RUN_AH" "$RUN_GIT"; do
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
ah_used="$(jq -r '.zfs_used_bytes_delta_before_cleanup // empty' "$RUN_AH/run.json")"
git_used="$(jq -r '.zfs_used_bytes_delta_before_cleanup // empty' "$RUN_GIT/run.json")"

echo
echo "=== Results (ZFS used bytes delta, before cleanup) ==="
echo "prime_only_used_delta=$prime_used"
echo "ah_zfs_cow_used_delta=$ah_used"
echo "git_worktree_used_delta=$git_used"

python3 - <<PY
ah = int("$ah_used")
git = int("$git_used")
ratio = (git / ah) if ah else float("inf")
print(f"git/ah_ratio={ratio:.2f}")
print(f"ah_kib={ah/1024:.1f}")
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

ah_run = load(Path("$RUN_AH") / "run.json")
git_run = load(Path("$RUN_GIT") / "run.json")

ah_instances = ah_run.get("instance_results", [])
git_instances = git_run.get("instance_results", [])

a_setup = stats(ah_instances, "t_setup_ms")
a_first_test = stats(ah_instances, "t_first_test_ms")
a_first_test_since_cargo = stats(ah_instances, "t_first_test_since_cargo_ms")
a_exit = stats(ah_instances, "t_exit_ms")

g_setup = stats(git_instances, "t_setup_ms")
g_first_test = stats(git_instances, "t_first_test_ms")
g_first_test_since_cargo = stats(git_instances, "t_first_test_since_cargo_ms")
g_exit = stats(git_instances, "t_exit_ms")

print(f"ah_setup_ms_min_med_max={fmt(a_setup)}")
print(f"ah_first_test_ms_min_med_max={fmt(a_first_test)}")
print(f"ah_first_test_since_cargo_ms_min_med_max={fmt(a_first_test_since_cargo)}")
print(f"ah_exit_ms_min_med_max={fmt(a_exit)}")
print(f"git_worktree_setup_ms_min_med_max={fmt(g_setup)}")
print(f"git_worktree_first_test_ms_min_med_max={fmt(g_first_test)}")
print(f"git_worktree_first_test_since_cargo_ms_min_med_max={fmt(g_first_test_since_cargo)}")
print(f"git_worktree_exit_ms_min_med_max={fmt(g_exit)}")

if a_first_test is not None and g_first_test is not None and a_first_test[1] != 0:
    print(f"first_test_ms_git/ah_ratio={g_first_test[1] / a_first_test[1]:.2f}")
if a_exit is not None and g_exit is not None and a_exit[1] != 0:
    print(f"exit_ms_git/ah_ratio={g_exit[1] / a_exit[1]:.2f}")
PY

echo
echo "Run dirs:"
echo "  prime=$RUN_PRIME"
echo "  ah=$RUN_AH"
echo "  git=$RUN_GIT"
