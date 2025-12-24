#!/usr/bin/env bash
# Copyright 2025 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

set -euo pipefail

if [ "${1:-}" = "-h" ] || [ "${1:-}" = "--help" ]; then
  cat <<'USAGE'
Reproduce “publishable” CoW vs git worktrees results on Linux/ZFS:
  - Uses a dedicated ZFS dataset (isolates host write noise).
  - Ensures AgentFS HostFS backstore + workspace_bench tmp roots live on that dataset.
  - Runs multiple trials and reports median/p95 for:
      - first_test_ms (median per run)
      - ZFS used delta (physical bytes, before cleanup)

Prereqs:
  - Host filesystem is ZFS and `sudo zfs create` works (script creates a temporary dataset).
  - `jq`, `python3` installed.

Environment overrides:
  WSBENCH_COMMIT=<git rev>                 (default: HEAD)
  WSBENCH_INSTANCES=5                      (default: 5)
  WSBENCH_TRIALS=5                         (default: 5)
  WSBENCH_PRIME_FRACTION=0.5               (default: 0.5)
  WSBENCH_ZFS_PARENT_PATH=/                (default: /)
  WSBENCH_ZFS_PARENT_DATASET=<dataset>     (default: derived from df of parent path)
  WSBENCH_ZFS_DATASET=<dataset>            (default: <parent>/wsbench-<timestamp>-<commit12>)
  WSBENCH_ZFS_MOUNTPOINT=/tmp/<dir>        (default: /tmp/wsbench-zfs-<timestamp>)

Cleanup:
  WSBENCH_DESTROY_DATASET=1  (optional) destroys the dataset at exit (removes run artifacts).

Outputs:
  Prints summary stats and writes all artifacts under the dataset mountpoint, including:
    - agentfs-fuse-host.log
    - agentfs-prime0.5/
    - trials/trial-XX/{agentfs-iN,git-iN}/
    - results.jsonl + summary.txt
USAGE
  exit 0
fi

need() {
  if ! command -v "$1" >/dev/null 2>&1; then
    echo "missing dependency: $1" >&2
    exit 1
  fi
}

need df
need git
need jq
need python3
need sudo
need fusermount3
need zfs

REPO_ROOT="$(git rev-parse --show-toplevel)"
RUNNER="$REPO_ROOT/target/debug/workspace_bench"
AGENTFS_FUSE_HOST="$REPO_ROOT/target/debug/agentfs-fuse-host"

COMMIT_RAW="${WSBENCH_COMMIT:-HEAD}"
COMMIT="$(git -C "$REPO_ROOT" rev-parse "$COMMIT_RAW")"
COMMIT_SHORT="${COMMIT:0:12}"

INSTANCES="${WSBENCH_INSTANCES:-5}"
TRIALS="${WSBENCH_TRIALS:-5}"
PRIME_FRACTION="${WSBENCH_PRIME_FRACTION:-0.5}"

if [ ! -x "$RUNNER" ]; then
  echo "workspace_bench binary not found at $RUNNER" >&2
  echo "build it with: cargo build -p ah-cli --features agentfs --bin workspace_bench" >&2
  exit 1
fi

if [ ! -x "$AGENTFS_FUSE_HOST" ]; then
  echo "agentfs-fuse-host binary not found at $AGENTFS_FUSE_HOST" >&2
  echo "build it with: cargo build -p agentfs-fuse-host --features fuse --bin agentfs-fuse-host" >&2
  exit 1
fi

RUN_ID="$(date -u +%Y%m%d-%H%M%S)"
ZFS_PARENT_PATH="${WSBENCH_ZFS_PARENT_PATH:-/}"

PARENT_DATASET="${WSBENCH_ZFS_PARENT_DATASET:-}"
if [ -z "$PARENT_DATASET" ]; then
  PARENT_FSTYPE="$(df -PT "$ZFS_PARENT_PATH" | awk 'NR==2 {print $2}')"
  if [ "$PARENT_FSTYPE" != "zfs" ]; then
    echo "Parent path is not on ZFS: path=$ZFS_PARENT_PATH fstype=$PARENT_FSTYPE" >&2
    echo "Set WSBENCH_ZFS_PARENT_PATH or WSBENCH_ZFS_PARENT_DATASET explicitly." >&2
    exit 1
  fi
  PARENT_DATASET="$(df -PT "$ZFS_PARENT_PATH" | awk 'NR==2 {print $1}')"
fi

DATASET="${WSBENCH_ZFS_DATASET:-$PARENT_DATASET/wsbench-$RUN_ID-$COMMIT_SHORT}"
MOUNTPOINT="${WSBENCH_ZFS_MOUNTPOINT:-/tmp/wsbench-zfs-$RUN_ID}"
DESTROY_DATASET="${WSBENCH_DESTROY_DATASET:-0}"

if [ -e "$MOUNTPOINT" ]; then
  echo "Refusing to use existing mountpoint path: $MOUNTPOINT" >&2
  exit 1
fi

cleanup() {
  set +e

  if [ -n "${GIT_BASE_REPO:-}" ] && [ -d "${GIT_BASE_REPO:-}" ]; then
    git -C "$REPO_ROOT" worktree remove -f "$GIT_BASE_REPO" >/dev/null 2>&1 || true
  fi
  if [ -n "${AGENTFS_BASE_REPO:-}" ] && [ -d "${AGENTFS_BASE_REPO:-}" ]; then
    git -C "$REPO_ROOT" worktree remove -f "$AGENTFS_BASE_REPO" >/dev/null 2>&1 || true
  fi

  if [ -n "${AGENTFS_PID:-}" ]; then
    kill "$AGENTFS_PID" >/dev/null 2>&1 || true
    wait "$AGENTFS_PID" >/dev/null 2>&1 || true
  fi

  if [ -n "${AGENTFS_MOUNT:-}" ]; then
    fusermount3 -u "$AGENTFS_MOUNT" >/dev/null 2>&1 || true
  fi

  if [ "$DESTROY_DATASET" = "1" ] && [ -n "${DATASET:-}" ]; then
    sudo zfs destroy -r "$DATASET" >/dev/null 2>&1 || true
  fi
}
trap cleanup EXIT

echo "Creating ZFS dataset: $DATASET (mountpoint=$MOUNTPOINT)"
sudo zfs create -o mountpoint="$MOUNTPOINT" "$DATASET"
sudo zfs mount "$DATASET" >/dev/null 2>&1 || true

if [ ! -d "$MOUNTPOINT" ]; then
  echo "Dataset mountpoint not created: $MOUNTPOINT" >&2
  exit 1
fi

got_dataset="$(df -PT "$MOUNTPOINT" | awk 'NR==2 {print $1}')"
got_fstype="$(df -PT "$MOUNTPOINT" | awk 'NR==2 {print $2}')"
if [ "$got_fstype" != "zfs" ] || [ "$got_dataset" != "$DATASET" ]; then
  echo "Dataset mount verification failed: expected dataset=$DATASET fstype=zfs, got dataset=$got_dataset fstype=$got_fstype" >&2
  df -PT "$MOUNTPOINT" >&2 || true
  exit 1
fi

sudo chown "$(id -u):$(id -g)" "$MOUNTPOINT"

OUT_ROOT="$MOUNTPOINT"
RESULTS_JSONL="$OUT_ROOT/results.jsonl"
SUMMARY_TXT="$OUT_ROOT/summary.txt"

cat >"$OUT_ROOT/meta.txt" <<META
dataset=$DATASET
mountpoint=$MOUNTPOINT
repo_root=$REPO_ROOT
git_head=$COMMIT
instances=$INSTANCES
trials=$TRIALS
prime_fraction=$PRIME_FRACTION
uname=$(uname -a)
rustc=$(rustc --version 2>/dev/null || echo "<missing>")
cargo=$(cargo --version 2>/dev/null || echo "<missing>")
META

zfs get -H -o property,value \
  atime,compression,recordsize,sync,xattr \
  "$DATASET" >>"$OUT_ROOT/meta.txt" 2>/dev/null || true

AGENTFS_HOSTFS="$OUT_ROOT/agentfs-hostfs"
AGENTFS_MOUNT="$OUT_ROOT/agentfs-mount"
AGENTFS_CONFIG="$OUT_ROOT/agentfs-fs-config.json"
AGENTFS_LOG="$OUT_ROOT/agentfs-fuse-host.log"

mkdir -p "$AGENTFS_HOSTFS" "$AGENTFS_MOUNT"

cat >"$AGENTFS_CONFIG" <<EOF
{
  "case_sensitivity": "Sensitive",
  "memory": { "max_bytes_in_memory": 1073741824, "spill_directory": null },
  "limits": { "max_open_handles": 10000, "max_branches": 1000, "max_snapshots": 10000 },
  "cache": {
    "attr_ttl_ms": 0,
    "entry_ttl_ms": 0,
    "negative_ttl_ms": 0,
    "enable_readdir_plus": true,
    "auto_cache": true,
    "writeback_cache": false
  },
  "enable_xattrs": true,
  "enable_ads": false,
  "track_events": false,
  "security": {
    "enforce_posix_permissions": false,
    "default_uid": 0,
    "default_gid": 0,
    "enable_windows_acl_compat": false,
    "root_bypass_permissions": false
  },
  "backstore": { "HostFs": { "root": "$AGENTFS_HOSTFS", "prefer_native_snapshots": false } },
  "overlay": {
    "enabled": false,
    "lower_root": null,
    "copyup_mode": "Lazy",
    "visible_subdir": null,
    "materialization": "Lazy",
    "require_clone_support": false
  },
  "interpose": { "enabled": false, "max_copy_bytes": 67108864, "require_reflink": false, "allow_windows_reparse": false }
}
EOF

echo "Starting AgentFS mount: $AGENTFS_MOUNT (hostfs_root=$AGENTFS_HOSTFS)"
"$AGENTFS_FUSE_HOST" --config "$AGENTFS_CONFIG" "$AGENTFS_MOUNT" >"$AGENTFS_LOG" 2>&1 &
AGENTFS_PID="$!"

for _ in $(seq 1 200); do
  if [ -e "$AGENTFS_MOUNT/.agentfs/control" ]; then
    break
  fi
  sleep 0.05
done

if [ ! -e "$AGENTFS_MOUNT/.agentfs/control" ]; then
  echo "AgentFS mount did not become ready: missing $AGENTFS_MOUNT/.agentfs/control" >&2
  tail -200 "$AGENTFS_LOG" >&2 || true
  exit 1
fi

hostfs_dataset="$(df -PT "$AGENTFS_HOSTFS" | awk 'NR==2 {print $1}')"
hostfs_fstype="$(df -PT "$AGENTFS_HOSTFS" | awk 'NR==2 {print $2}')"
if [ "$hostfs_fstype" != "zfs" ] || [ "$hostfs_dataset" != "$DATASET" ]; then
  echo "AgentFS HostFS root is not on the benchmark dataset: expected dataset=$DATASET, got dataset=$hostfs_dataset fstype=$hostfs_fstype root=$AGENTFS_HOSTFS" >&2
  df -PT "$AGENTFS_HOSTFS" >&2 || true
  exit 1
fi

AGENTFS_BASE_REPO="$AGENTFS_MOUNT/agent-harbor-wsbench-base-$COMMIT_SHORT"
echo "Creating AgentFS base worktree: $AGENTFS_BASE_REPO"
git -C "$REPO_ROOT" -c core.symlinks=false worktree add --detach "$AGENTFS_BASE_REPO" "$COMMIT"

BASE_HEAD="$(git -C "$AGENTFS_BASE_REPO" rev-parse HEAD)"
if [ "$BASE_HEAD" != "$COMMIT" ]; then
  echo "AgentFS base HEAD mismatch: got=$BASE_HEAD expected=$COMMIT" >&2
  exit 1
fi

GIT_BASE_REPO="$OUT_ROOT/git-base-repo-$COMMIT_SHORT"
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

RUN_PRIME="$OUT_ROOT/agentfs-prime$PRIME_FRACTION"
echo "Running prime-only (fraction=$PRIME_FRACTION): $RUN_PRIME"
CI=1 CARGO_TERM_COLOR=never "$RUNNER" --no-du --repo "$AGENTFS_BASE_REPO" --out-dir "$RUN_PRIME" \
  --strategy ah --fs-snapshots agentfs --working-copy cow-overlay \
  --prime-only --prime-fraction "$PRIME_FRACTION" -- "${WORKLOAD[@]}"

baseline_used="$(jq -r '.zfs_used_bytes_before_cleanup // empty' "$RUN_PRIME/run.json")"
if [ -z "$baseline_used" ]; then
  echo "missing zfs_used_bytes_before_cleanup in $RUN_PRIME/run.json" >&2
  exit 1
fi

rm -f "$RESULTS_JSONL"

for t in $(seq 1 "$TRIALS"); do
  trial_id="$(printf "%02d" "$t")"
  trial_root="$OUT_ROOT/trials/trial-$trial_id"
  run_agentfs="$trial_root/agentfs-i$INSTANCES"
  run_git="$trial_root/git-i$INSTANCES"
  mkdir -p "$trial_root"

  echo
  echo "=== Trial $trial_id/$TRIALS ==="
  echo "AgentFS i=$INSTANCES: $run_agentfs"
  CI=1 CARGO_TERM_COLOR=never "$RUNNER" --no-du --repo "$AGENTFS_BASE_REPO" --out-dir "$run_agentfs" \
    --strategy ah --fs-snapshots agentfs --working-copy cow-overlay \
    --instances "$INSTANCES" -- "${WORKLOAD[@]}"

  echo "git worktree i=$INSTANCES: $run_git"
  CI=1 CARGO_TERM_COLOR=never "$RUNNER" --no-du --repo "$GIT_BASE_REPO" --out-dir "$run_git" \
    --strategy git-worktree --instances "$INSTANCES" -- "${WORKLOAD[@]}"

  for run_dir in "$run_agentfs" "$run_git"; do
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

    tmp_root="$(jq -r '.tmp_root // empty' "$run_dir/run.json")"
    if [ -z "$tmp_root" ]; then
      echo "missing tmp_root in $run_dir/run.json" >&2
      exit 1
    fi
    tmp_ds="$(df -PT "$tmp_root" | awk 'NR==2 {print $1}')"
    tmp_fs="$(df -PT "$tmp_root" | awk 'NR==2 {print $2}')"
    if [ "$tmp_fs" != "zfs" ] || [ "$tmp_ds" != "$DATASET" ]; then
      echo "tmp_root is not on benchmark dataset: run_dir=$run_dir tmp_root=$tmp_root dataset=$tmp_ds fstype=$tmp_fs expected_dataset=$DATASET" >&2
      exit 1
    fi
  done

  agentfs_used_before_cleanup="$(jq -r '.zfs_used_bytes_before_cleanup // empty' "$run_agentfs/run.json")"
  git_used_before_cleanup="$(jq -r '.zfs_used_bytes_before_cleanup // empty' "$run_git/run.json")"
  if [ -z "$agentfs_used_before_cleanup" ] || [ -z "$git_used_before_cleanup" ]; then
    echo "missing zfs_used_bytes_before_cleanup (agentfs=$agentfs_used_before_cleanup git=$git_used_before_cleanup)" >&2
    exit 1
  fi
  agentfs_used="$((agentfs_used_before_cleanup - baseline_used))"
  git_used="$((git_used_before_cleanup - baseline_used))"

  agentfs_first_test_med="$(
    jq -r '.instance_results | map(.t_first_test_ms) | map(select(. != null)) | sort | .[(length/2|floor)]' \
      "$run_agentfs/run.json"
  )"
  git_first_test_med="$(
    jq -r '.instance_results | map(.t_first_test_ms) | map(select(. != null)) | sort | .[(length/2|floor)]' \
      "$run_git/run.json"
  )"

  python3 - <<PY >>"$RESULTS_JSONL"
import json

t = int("$t")
print(json.dumps({"trial": t, "strategy": "agentfs", "zfs_used_delta": int("$agentfs_used"), "first_test_ms_median": int("$agentfs_first_test_med")}))
print(json.dumps({"trial": t, "strategy": "git-worktree", "zfs_used_delta": int("$git_used"), "first_test_ms_median": int("$git_first_test_med")}))
PY
done

python3 - <<PY | tee "$SUMMARY_TXT"
import json
import math
from pathlib import Path

path = Path("$RESULTS_JSONL")
rows = [json.loads(line) for line in path.read_text(encoding="utf-8").splitlines() if line.strip()]

def percentile_nearest_rank(values, p):
    if not values:
        return None
    values = sorted(values)
    n = len(values)
    rank = int(math.ceil((p / 100.0) * n))
    rank = max(1, min(rank, n))
    return values[rank - 1]

def median(values):
    if not values:
        return None
    values = sorted(values)
    return values[len(values) // 2]

def summarize(strategy):
    vals_used = [r["zfs_used_delta"] for r in rows if r["strategy"] == strategy]
    vals_first = [r["first_test_ms_median"] for r in rows if r["strategy"] == strategy]
    return {
        "n": len(vals_used),
        "used_median": median(vals_used),
        "used_p95": percentile_nearest_rank(vals_used, 95),
        "first_test_median": median(vals_first),
        "first_test_p95": percentile_nearest_rank(vals_first, 95),
        "used_min": min(vals_used) if vals_used else None,
        "used_max": max(vals_used) if vals_used else None,
        "first_test_min": min(vals_first) if vals_first else None,
        "first_test_max": max(vals_first) if vals_first else None,
    }

agentfs = summarize("agentfs")
git = summarize("git-worktree")

def ratio(a, b):
    return (a / b) if (a is not None and b not in (None, 0)) else None

DATASET = "$DATASET"
MOUNTPOINT = "$MOUNTPOINT"
COMMIT = "$COMMIT"
INSTANCES = "$INSTANCES"
TRIALS = "$TRIALS"
BASELINE_USED = int("$baseline_used")

print("WorkspaceBench publishable summary")
print(f"dataset={DATASET}")
print(f"mountpoint={MOUNTPOINT}")
print(f"git_head={COMMIT}")
print(f"instances={INSTANCES}")
print(f"trials={TRIALS}")
print(f"baseline_used_bytes_after_prime={BASELINE_USED}")
print()

print("AgentFS (cow-overlay)")
print("  zfs_used_delta_bytes_since_prime (before cleanup)")
print(f"    median={agentfs['used_median']} p95={agentfs['used_p95']} min={agentfs['used_min']} max={agentfs['used_max']}")
print(f"  first_test_ms median={agentfs['first_test_median']} p95={agentfs['first_test_p95']} min={agentfs['first_test_min']} max={agentfs['first_test_max']}")
print()

print("git worktree")
print("  zfs_used_delta_bytes_since_prime (before cleanup)")
print(f"    median={git['used_median']} p95={git['used_p95']} min={git['used_min']} max={git['used_max']}")
print(f"  first_test_ms median={git['first_test_median']} p95={git['first_test_p95']} min={git['first_test_min']} max={git['first_test_max']}")
print()

print("Ratios (git / AgentFS)")
used_ratio = ratio(git["used_median"], agentfs["used_median"])
first_ratio = ratio(git["first_test_median"], agentfs["first_test_median"])
print(f"  used_delta_bytes_ratio={used_ratio:.2f}" if used_ratio is not None else "  used_delta_bytes_ratio=<n/a>")
print(f"  first_test_ms_ratio={first_ratio:.2f}" if first_ratio is not None else "  first_test_ms_ratio=<n/a>")
PY

echo
echo "Artifacts:"
echo "  dataset=$DATASET"
echo "  mountpoint=$MOUNTPOINT"
echo "  results=$RESULTS_JSONL"
echo "  summary=$SUMMARY_TXT"
echo "  trials_dir=$OUT_ROOT/trials/"

if [ "$DESTROY_DATASET" != "1" ]; then
  echo
  echo "To remove everything:"
  echo "  sudo zfs destroy -r $DATASET"
fi
