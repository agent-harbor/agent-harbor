#!/usr/bin/env bash
# Copyright 2025 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

set -euo pipefail

if [ "${1:-}" = "-h" ] || [ "${1:-}" = "--help" ]; then
  cat <<'USAGE'
Reproduce CoW savings with AgentFS vs git worktrees on a Linux host.

On this host the practical AgentFS benchmark path is `agentfs-interpose`, which
can provision workspaces from a normal external repo clone without first
materializing the repo inside an AgentFS FUSE branch.

Environment overrides:
  WSBENCH_COMMIT=<sha>               (default: repo HEAD)
  WSBENCH_INSTANCES=5                (default: 5)
  WSBENCH_PRIME_FRACTION=0.5         (default: 0.5)
  WSBENCH_AGENTFS_PROVIDER=agentfs-interpose
  WSBENCH_OUT_ROOT=/tmp/<dir>        (default: /tmp/wsbench-agentfs-rust-<timestamp>)
  WSBENCH_KEEP_BASE=0|1              (default: 0; keep hostfs base clone if 1)
USAGE
  exit 0
fi

SCRIPT_DIR="$(cd -- "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
# shellcheck source=bench/workspacebench/lib_agentfs_bench.sh
source "$SCRIPT_DIR/lib_agentfs_bench.sh"

wsbench_need git
wsbench_need jq
wsbench_need python3

REPO_ROOT="$(git rev-parse --show-toplevel)"
COMMIT_RAW="${WSBENCH_COMMIT:-HEAD}"
COMMIT="$(git -C "$REPO_ROOT" rev-parse "$COMMIT_RAW")"
COMMIT_SHORT="${COMMIT:0:12}"
INSTANCES="${WSBENCH_INSTANCES:-5}"
PRIME_FRACTION="${WSBENCH_PRIME_FRACTION:-0.5}"
AGENTFS_PROVIDER="${WSBENCH_AGENTFS_PROVIDER:-agentfs-interpose}"
KEEP_BASE="${WSBENCH_KEEP_BASE:-0}"
OUT_ROOT="${WSBENCH_OUT_ROOT:-/tmp/wsbench-agentfs-rust-$(date -u +%Y%m%d-%H%M%S)}"

wsbench_require_positive_int WSBENCH_INSTANCES "$INSTANCES"
wsbench_require_fraction WSBENCH_PRIME_FRACTION "$PRIME_FRACTION"
wsbench_require_flag_01 WSBENCH_KEEP_BASE "$KEEP_BASE"

mkdir -p "$OUT_ROOT"
RUNNER="${WSBENCH_RUNNER:-$(wsbench_resolve_binary "$REPO_ROOT" workspace_bench)}"
BASE_REPO="$OUT_ROOT/base-repo-hostfs-$COMMIT_SHORT"
PRIME_TAG="${PRIME_FRACTION//./_}"
RUN_PRIME="$OUT_ROOT/prime-hostfs-p${PRIME_TAG}"
RUN_AH="$OUT_ROOT/ah-${AGENTFS_PROVIDER}-i$INSTANCES"
RUN_GIT="$OUT_ROOT/git-i$INSTANCES"

cleanup() {
  if [ "${KEEP_BASE:-0}" != "1" ]; then
    rm -rf "$BASE_REPO" >/dev/null 2>&1 || true
  fi
}
trap cleanup EXIT

echo "commit=$COMMIT"
echo "out_root=$OUT_ROOT"
echo "instances=$INSTANCES"
echo "prime_fraction=$PRIME_FRACTION"
echo "agentfs_provider=$AGENTFS_PROVIDER"

wsbench_create_base_clone "$REPO_ROOT" "$COMMIT" "$BASE_REPO"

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

echo "Priming hostfs clone once with workspace_bench: $RUN_PRIME"
AH_TEST_RESOURCE_GUARD=1 CI=1 CARGO_TERM_COLOR=never "$RUNNER" \
  --no-du \
  --repo "$BASE_REPO" \
  --out-dir "$RUN_PRIME" \
  --strategy git-worktree \
  --prime-only \
  --prime-fraction "$PRIME_FRACTION" \
  -- "${WORKLOAD[@]}"

PROBE_OUT="$OUT_ROOT/.wsbench-agentfs-provider-probe"
echo "Running agentfs provider preflight probe: $PROBE_OUT"
if ! AH_ENABLE_AGENTFS_PROVIDER=1 CI=1 CARGO_TERM_COLOR=never "$RUNNER" \
  --no-du \
  --repo "$BASE_REPO" \
  --out-dir "$PROBE_OUT" \
  --strategy ah \
  --fs-snapshots "$AGENTFS_PROVIDER" \
  --working-copy cow-overlay \
  --instances 1 \
  -- bash -lc "true" >/dev/null 2>&1; then
  echo "agentfs provider preflight failed for provider=$AGENTFS_PROVIDER" >&2
  exit 1
fi
rm -rf "$PROBE_OUT"

echo "Running git worktree i=$INSTANCES: $RUN_GIT"
AH_TEST_RESOURCE_GUARD=1 CI=1 CARGO_TERM_COLOR=never "$RUNNER" \
  --no-du \
  --repo "$BASE_REPO" \
  --out-dir "$RUN_GIT" \
  --strategy git-worktree \
  --instances "$INSTANCES" \
  -- "${WORKLOAD[@]}"

echo "Running AH $AGENTFS_PROVIDER+cow-overlay i=$INSTANCES: $RUN_AH"
AH_ENABLE_AGENTFS_PROVIDER=1 AH_TEST_RESOURCE_GUARD=1 CI=1 CARGO_TERM_COLOR=never "$RUNNER" \
  --no-du \
  --repo "$BASE_REPO" \
  --out-dir "$RUN_AH" \
  --strategy ah \
  --fs-snapshots "$AGENTFS_PROVIDER" \
  --working-copy cow-overlay \
  --instances "$INSTANCES" \
  -- "${WORKLOAD[@]}"

for run_dir in "$RUN_PRIME" "$RUN_AH" "$RUN_GIT"; do
  got_head="$(jq -r '.git_head // empty' "$run_dir/run.json")"
  if [ "$got_head" != "$COMMIT" ]; then
    echo "git_head mismatch for $run_dir: got $got_head expected $COMMIT" >&2
    exit 1
  fi
done

echo
echo "=== Prime summary ==="
cat "$RUN_PRIME/summary.txt"
echo
echo "=== AH summary ==="
cat "$RUN_AH/summary.txt"
echo
echo "=== Git summary ==="
cat "$RUN_GIT/summary.txt"
echo
echo "=== Comparison ==="
python3 - <<PY
import json
from pathlib import Path

def load(path):
    return json.loads(Path(path).read_text(encoding="utf-8"))

def stats(instance_results, field):
    vals = [r.get(field) for r in instance_results]
    vals = [v for v in vals if v is not None]
    vals.sort()
    if not vals:
        return None
    return (vals[0], vals[len(vals) // 2], vals[-1])

def fmt(s):
    return "-" if s is None else f"{s[0]}/{s[1]}/{s[2]}"

prime = load("$RUN_PRIME/run.json")
ah_run = load("$RUN_AH/run.json")
git_run = load("$RUN_GIT/run.json")

ah_instances = ah_run.get("instance_results", [])
git_instances = git_run.get("instance_results", [])

prime_fs = prime.get("fs_used_bytes_delta_before_cleanup")
prime_zfs = prime.get("zfs_used_bytes_delta_before_cleanup")
ah_fs = ah_run.get("fs_used_bytes_delta_before_cleanup")
ah_zfs = ah_run.get("zfs_used_bytes_delta_before_cleanup")
git_fs = git_run.get("fs_used_bytes_delta_before_cleanup")
git_zfs = git_run.get("zfs_used_bytes_delta_before_cleanup")

disk_name = "zfs_used_bytes_delta_before_cleanup" if ah_zfs is not None and git_zfs is not None else "fs_used_bytes_delta_before_cleanup"
ah_disk = ah_zfs if disk_name.startswith("zfs") else ah_fs
git_disk = git_zfs if disk_name.startswith("zfs") else git_fs

print(f"prime_fs_used_delta_before_cleanup={prime_fs}")
print(f"prime_zfs_used_delta_before_cleanup={prime_zfs}")
print(f"disk_metric={disk_name}")
print(f"ah_disk_used_delta_before_cleanup={ah_disk}")
print(f"git_disk_used_delta_before_cleanup={git_disk}")
if ah_disk is not None and git_disk is not None:
    if ah_disk == 0:
        print("disk_used_delta_git/ah_ratio=inf")
    else:
        print(f"disk_used_delta_git/ah_ratio={git_disk/ah_disk:.2f}")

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

if a_first_test and g_first_test and a_first_test[1]:
    print(f"first_test_ms_git/ah_ratio={g_first_test[1]/a_first_test[1]:.2f}")
if a_exit and g_exit and a_exit[1]:
    print(f"exit_ms_git/ah_ratio={g_exit[1]/a_exit[1]:.2f}")
PY

echo
echo "Run directories:"
echo "  prime=$RUN_PRIME"
echo "  ah=$RUN_AH"
echo "  git=$RUN_GIT"
