#!/usr/bin/env bash
# Copyright 2025 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

set -euo pipefail

if [ "${1:-}" = "-h" ] || [ "${1:-}" = "--help" ]; then
  cat <<'USAGE'
Run the WorkspaceBench provider matrix on Linux/ZFS in a dedicated dataset and print comparable
ZFS used deltas + timing medians per provider.

What it does:
  - Creates a temporary ZFS parent dataset with an explicit mountpoint (default: /tmp/wsbench-matrix-<ts>/).
  - Creates a child dataset mounted at <parent>/host-repo with an inherited mountpoint (critical: enables
    ZFS clone mountpoints to be unique, so AH/ZFS snapshots can mount clones).
  - Checks out the repo worktree at <parent>/host-repo (dataset root == repo root).
  - Starts:
      - ah-fs-snapshots-daemon (for AH/ZFS)
      - agentfs-fuse-host (for AH/AgentFS)
  - Runs prime-only for the AgentFS base + host base, then runs:
      - AH/agentfs (cow-overlay)
      - AH/auto on AgentFS path
      - AH/zfs (cow-overlay)
      - AH/auto on HostFS path
      - AH/git (worktree)
      - git-worktree baseline
      - AH/disable (in-place, instances=1)
  - Prints a small summary table.

Prereqs:
  - Host filesystem is ZFS and `sudo zfs create` works.
  - `jq`, `python3`, `fusermount3` installed.

Environment overrides:
  WSBENCH_COMMIT=<git rev>              (default: HEAD)
  WSBENCH_INSTANCES=5                   (default: 5)
  WSBENCH_PRIME_FRACTION=0.001          (default: 0.001)
  WSBENCH_ZFS_PARENT_PATH=/             (default: /)
  WSBENCH_ZFS_PARENT_DATASET=<dataset>  (default: derived from df of parent path)
  WSBENCH_DESTROY_DATASET=0|1           (default: 0)

Outputs:
  Prints summary and writes artifacts under the parent dataset mountpoint:
    - meta.txt
    - prime-agentfs/ + prime-host/
    - runs/<variant>/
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
DAEMON_BIN="$REPO_ROOT/target/debug/ah-fs-snapshots-daemon"

COMMIT_RAW="${WSBENCH_COMMIT:-HEAD}"
COMMIT="$(git -C "$REPO_ROOT" rev-parse "$COMMIT_RAW")"
COMMIT_SHORT="${COMMIT:0:12}"

INSTANCES="${WSBENCH_INSTANCES:-5}"
PRIME_FRACTION="${WSBENCH_PRIME_FRACTION:-0.001}"
DESTROY_DATASET="${WSBENCH_DESTROY_DATASET:-0}"

if [ ! -x "$RUNNER" ]; then
  echo "workspace_bench binary not found at $RUNNER" >&2
  echo "build it with: cargo build -p ah-cli --features agentfs,zfs,btrfs --bin workspace_bench" >&2
  exit 1
fi
if [ ! -x "$AGENTFS_FUSE_HOST" ]; then
  echo "agentfs-fuse-host binary not found at $AGENTFS_FUSE_HOST" >&2
  echo "build it with: cargo build -p agentfs-fuse-host --features fuse --bin agentfs-fuse-host" >&2
  exit 1
fi
if [ ! -x "$DAEMON_BIN" ]; then
  echo "ah-fs-snapshots-daemon binary not found at $DAEMON_BIN" >&2
  echo "build it with: cargo build -p ah-fs-snapshots-daemon --bin ah-fs-snapshots-daemon" >&2
  exit 1
fi

if ! python3 -c 'import sys; sys.exit(0)' >/dev/null 2>&1; then
  echo "python3 not usable" >&2
  exit 1
fi

RUN_ID="$(date -u +%Y%m%d-%H%M%S)"
ZFS_PARENT_PATH="${WSBENCH_ZFS_PARENT_PATH:-/}"

PARENT_BASE_DATASET="${WSBENCH_ZFS_PARENT_DATASET:-}"
if [ -z "$PARENT_BASE_DATASET" ]; then
  parent_fstype="$(df -PT "$ZFS_PARENT_PATH" | awk 'NR==2 {print $2}')"
  if [ "$parent_fstype" != "zfs" ]; then
    echo "Parent path is not on ZFS: path=$ZFS_PARENT_PATH fstype=$parent_fstype" >&2
    echo "Set WSBENCH_ZFS_PARENT_PATH or WSBENCH_ZFS_PARENT_DATASET explicitly." >&2
    exit 1
  fi
  PARENT_BASE_DATASET="$(df -PT "$ZFS_PARENT_PATH" | awk 'NR==2 {print $1}')"
fi

PARENT_DATASET="${PARENT_BASE_DATASET}/wsbench-matrix-${RUN_ID}-${COMMIT_SHORT}-parent"
PARENT_MOUNTPOINT="/tmp/wsbench-matrix-${RUN_ID}"
HOST_REPO_DATASET="${PARENT_DATASET}/host-repo"
HOST_REPO="$PARENT_MOUNTPOINT/host-repo"
HOST_BASE_REPO="$HOST_REPO"
AGENTFS_HOSTFS="$PARENT_MOUNTPOINT/agentfs-hostfs"
AGENTFS_MOUNT="$PARENT_MOUNTPOINT/agentfs-mount"
AGENTFS_BASE_REPO="$AGENTFS_MOUNT/agent-harbor-wsbench-agentfs-${COMMIT_SHORT}"
DAEMON_SOCKET="$PARENT_MOUNTPOINT/ah-fs-snapshots-daemon.sock"
DAEMON_LOG="$PARENT_MOUNTPOINT/ah-fs-snapshots-daemon.log"
AGENTFS_CONFIG="$PARENT_MOUNTPOINT/agentfs-fs-config.json"
AGENTFS_LOG="$PARENT_MOUNTPOINT/agentfs-fuse-host.log"
RESULTS_JSONL="$PARENT_MOUNTPOINT/results.jsonl"
SUMMARY_TXT="$PARENT_MOUNTPOINT/summary.txt"

cleanup() {
  set +e

  if [ -n "${HOST_BASE_REPO:-}" ]; then
    git -C "$REPO_ROOT" worktree remove -f "$HOST_BASE_REPO" >/dev/null 2>&1 || true
  fi
  if [ -n "${AGENTFS_BASE_REPO:-}" ]; then
    git -C "$REPO_ROOT" worktree remove -f "$AGENTFS_BASE_REPO" >/dev/null 2>&1 || true
  fi

  if [ -n "${AGENTFS_PID:-}" ]; then
    kill "$AGENTFS_PID" >/dev/null 2>&1 || true
    wait "$AGENTFS_PID" >/dev/null 2>&1 || true
  fi
  if [ -n "${AGENTFS_MOUNT:-}" ]; then
    fusermount3 -u "$AGENTFS_MOUNT" >/dev/null 2>&1 || true
  fi
  if [ -n "${DAEMON_PID:-}" ]; then
    kill "$DAEMON_PID" >/dev/null 2>&1 || true
    wait "$DAEMON_PID" >/dev/null 2>&1 || true
  fi

  if [ "$DESTROY_DATASET" = "1" ] && [ -n "${PARENT_DATASET:-}" ]; then
    sudo zfs destroy -r "$PARENT_DATASET" >/dev/null 2>&1 || true
  fi
}
trap cleanup EXIT

if [ -e "$PARENT_MOUNTPOINT" ]; then
  echo "Refusing to use existing mountpoint path: $PARENT_MOUNTPOINT" >&2
  exit 1
fi

echo "Creating ZFS datasets:"
echo "  parent=$PARENT_DATASET (mountpoint=$PARENT_MOUNTPOINT)"
echo "  host_repo=$HOST_REPO_DATASET (mountpoint inherits -> $HOST_REPO)"
sudo zfs create -o mountpoint="$PARENT_MOUNTPOINT" "$PARENT_DATASET"
sudo zfs create "$HOST_REPO_DATASET"
sudo zfs mount "$PARENT_DATASET" >/dev/null 2>&1 || true
sudo zfs mount "$HOST_REPO_DATASET" >/dev/null 2>&1 || true

if [ ! -d "$PARENT_MOUNTPOINT" ] || [ ! -d "$HOST_REPO" ]; then
  echo "Dataset mountpoints not created: parent=$PARENT_MOUNTPOINT host_repo=$HOST_REPO" >&2
  exit 1
fi

got_parent_ds="$(df -PT "$PARENT_MOUNTPOINT" | awk 'NR==2 {print $1}')"
got_parent_fs="$(df -PT "$PARENT_MOUNTPOINT" | awk 'NR==2 {print $2}')"
if [ "$got_parent_fs" != "zfs" ] || [ "$got_parent_ds" != "$PARENT_DATASET" ]; then
  echo "Parent dataset mount verification failed: expected ds=$PARENT_DATASET fs=zfs, got ds=$got_parent_ds fs=$got_parent_fs" >&2
  df -PT "$PARENT_MOUNTPOINT" >&2 || true
  exit 1
fi

got_repo_ds="$(df -PT "$HOST_REPO" | awk 'NR==2 {print $1}')"
got_repo_fs="$(df -PT "$HOST_REPO" | awk 'NR==2 {print $2}')"
if [ "$got_repo_fs" != "zfs" ] || [ "$got_repo_ds" != "$HOST_REPO_DATASET" ]; then
  echo "Host repo dataset mount verification failed: expected ds=$HOST_REPO_DATASET fs=zfs, got ds=$got_repo_ds fs=$got_repo_fs" >&2
  df -PT "$HOST_REPO" >&2 || true
  exit 1
fi

sudo chown "$(id -u):$(id -g)" "$PARENT_MOUNTPOINT" "$HOST_REPO"

export XDG_CACHE_HOME="$PARENT_MOUNTPOINT/xdg-cache"
mkdir -p "$XDG_CACHE_HOME"

cat >"$PARENT_MOUNTPOINT/meta.txt" <<META
dataset_parent=$PARENT_DATASET
dataset_host_repo=$HOST_REPO_DATASET
mountpoint_parent=$PARENT_MOUNTPOINT
host_repo=$HOST_REPO
agentfs_hostfs=$AGENTFS_HOSTFS
repo_root=$REPO_ROOT
git_head=$COMMIT
instances=$INSTANCES
prime_fraction=$PRIME_FRACTION
uname=$(uname -a)
rustc=$(rustc --version 2>/dev/null || echo "<missing>")
cargo=$(cargo --version 2>/dev/null || echo "<missing>")
xdg_cache_home=$XDG_CACHE_HOME
META

echo "Creating host base repo worktree: $HOST_BASE_REPO"
git -C "$REPO_ROOT" worktree add --detach "$HOST_BASE_REPO" "$COMMIT" >/dev/null

base_head="$(git -C "$HOST_BASE_REPO" rev-parse HEAD)"
if [ "$base_head" != "$COMMIT" ]; then
  echo "Host base repo HEAD mismatch: got=$base_head expected=$COMMIT" >&2
  exit 1
fi

echo "Starting ah-fs-snapshots-daemon: socket=$DAEMON_SOCKET"
mkdir -p "$(dirname "$DAEMON_SOCKET")"
"$DAEMON_BIN" --socket-path "$DAEMON_SOCKET" --log-level info >"$DAEMON_LOG" 2>&1 &
DAEMON_PID="$!"

for _ in $(seq 1 200); do
  if [ -S "$DAEMON_SOCKET" ]; then
    break
  fi
  sleep 0.05
done
if [ ! -S "$DAEMON_SOCKET" ]; then
  echo "Daemon socket did not appear: $DAEMON_SOCKET" >&2
  tail -200 "$DAEMON_LOG" >&2 || true
  exit 1
fi

export AH_FS_SNAPSHOTS_DAEMON_SOCKET="$DAEMON_SOCKET"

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

mkdir -p "$AGENTFS_HOSTFS" "$AGENTFS_MOUNT"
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

echo "Creating AgentFS base repo worktree: $AGENTFS_BASE_REPO"
git -C "$REPO_ROOT" -c core.symlinks=false worktree add --detach "$AGENTFS_BASE_REPO" "$COMMIT" >/dev/null

agentfs_head="$(git -C "$AGENTFS_BASE_REPO" rev-parse HEAD)"
if [ "$agentfs_head" != "$COMMIT" ]; then
  echo "AgentFS base repo HEAD mismatch: got=$agentfs_head expected=$COMMIT" >&2
  exit 1
fi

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

RUN_PRIME_AGENTFS="$PARENT_MOUNTPOINT/prime-agentfs"
echo "Running prime-only (agentfs base, fraction=$PRIME_FRACTION): $RUN_PRIME_AGENTFS"
CI=1 CARGO_TERM_COLOR=never "$RUNNER" --no-du --repo "$AGENTFS_BASE_REPO" --out-dir "$RUN_PRIME_AGENTFS" \
  --strategy ah --fs-snapshots agentfs --working-copy cow-overlay \
  --prime-only --prime-fraction "$PRIME_FRACTION" -- "${WORKLOAD[@]}"

baseline_used_agentfs="$(jq -r '.zfs_used_bytes_before_cleanup // empty' "$RUN_PRIME_AGENTFS/run.json")"
if [ -z "$baseline_used_agentfs" ]; then
  echo "missing zfs_used_bytes_before_cleanup in $RUN_PRIME_AGENTFS/run.json" >&2
  exit 1
fi

rm -f "$RESULTS_JSONL"

run_variant() {
  local name="$1"
  local repo_path="$2"
  local baseline_used="$3"
  shift
  shift
  shift
  local out_dir="$PARENT_MOUNTPOINT/runs/$name"
  mkdir -p "$out_dir"

  echo
  echo "=== $name ==="
  echo "out_dir=$out_dir"
  set +e
  CI=1 CARGO_TERM_COLOR=never "$RUNNER" --no-du --repo "$repo_path" --out-dir "$out_dir" "$@"
  local status=$?
  set -e

  if [ "$status" -ne 0 ]; then
    python3 - <<PY >>"$RESULTS_JSONL"
import json
print(json.dumps({"variant": "$name", "status": $status, "error": "workspace_bench exited non-zero", "out_dir": "$out_dir"}))
PY
    echo "workspace_bench failed for $name (exit=$status); see $out_dir/instances/ and stderr above" >&2
    return 0
  fi

  local used
  used="$(jq -r '.zfs_used_bytes_before_cleanup // empty' "$out_dir/run.json")"
  if [ -z "$used" ]; then
    echo "missing zfs_used_bytes_before_cleanup in $out_dir/run.json" >&2
    return 1
  fi

  local failures_json
  failures_json="$(jq -r '[.instance_results[] | select(.success == false) | {index, exit_code, error, log_path}] | @json' "$out_dir/run.json")"
  if [ "$failures_json" != "[]" ]; then
    python3 - <<PY >>"$RESULTS_JSONL"
import json
print(json.dumps({
  "variant": "$name",
  "status": 1,
  "out_dir": "$out_dir",
  "repo": "$repo_path",
  "baseline_used_bytes_after_prime": int("$baseline_used"),
  "zfs_used_bytes_before_cleanup": int("$used"),
  "zfs_used_delta_bytes_since_prime": int(int("$used") - int("$baseline_used")),
  "failures": json.loads(r'''$failures_json'''),
}))
PY
    echo "One or more instances failed for $name; see $out_dir/instances/*.log" >&2
    return 0
  fi
  local used_delta
  used_delta="$((used - baseline_used))"

  local first_test_med
  first_test_med="$(
    jq -r '.instance_results | map(select(.success == true)) | map(.t_first_test_ms) | map(select(. != null)) | sort | .[(length/2|floor)] // empty' \
      "$out_dir/run.json"
  )"

  local providers
  providers="$(jq -r '.instance_results | map(.provider) | unique | join(",")' "$out_dir/run.json")"
  local working_copies
  working_copies="$(jq -r '.instance_results | map(.working_copy) | unique | join(",")' "$out_dir/run.json")"

  python3 - <<PY >>"$RESULTS_JSONL"
import json
print(json.dumps({
  "variant": "$name",
  "status": 0,
  "out_dir": "$out_dir",
  "repo": "$repo_path",
  "baseline_used_bytes_after_prime": int("$baseline_used"),
  "zfs_used_bytes_before_cleanup": int("$used"),
  "zfs_used_delta_bytes_since_prime": int("$used_delta"),
  "first_test_ms_median": (int("$first_test_med") if "$first_test_med" else None),
  "providers": "$providers",
  "working_copies": "$working_copies",
}))
PY
}

# Variants
# 1) AH/agentfs: repo is accessed through the AgentFS mount.
run_variant "ah-agentfs-cow" "$AGENTFS_BASE_REPO" "$baseline_used_agentfs" \
  --strategy ah --fs-snapshots agentfs --working-copy cow-overlay \
  --instances "$INSTANCES" -- "${WORKLOAD[@]}"

# 2) AH/auto on AgentFS mount: should pick agentfs provider.
run_variant "ah-auto-on-agentfs" "$AGENTFS_BASE_REPO" "$baseline_used_agentfs" \
  --strategy ah --fs-snapshots auto --working-copy cow-overlay \
  --instances "$INSTANCES" -- "${WORKLOAD[@]}"

RUN_PRIME_HOST="$PARENT_MOUNTPOINT/prime-host"
echo "Running prime-only (host base, fraction=$PRIME_FRACTION): $RUN_PRIME_HOST"
CI=1 CARGO_TERM_COLOR=never "$RUNNER" --no-du --repo "$HOST_BASE_REPO" --out-dir "$RUN_PRIME_HOST" \
  --strategy ah --fs-snapshots zfs --working-copy cow-overlay \
  --prime-only --prime-fraction "$PRIME_FRACTION" -- "${WORKLOAD[@]}"

baseline_used_host="$(jq -r '.zfs_used_bytes_before_cleanup // empty' "$RUN_PRIME_HOST/run.json")"
if [ -z "$baseline_used_host" ]; then
  echo "missing zfs_used_bytes_before_cleanup in $RUN_PRIME_HOST/run.json" >&2
  exit 1
fi

# 3) AH/zfs on HostFS path: should use ZFS snapshots/clones.
run_variant "ah-zfs-cow" "$HOST_BASE_REPO" "$baseline_used_host" \
  --strategy ah --fs-snapshots zfs --working-copy cow-overlay \
  --instances "$INSTANCES" -- "${WORKLOAD[@]}"

# 4) AH/auto on HostFS path: should pick zfs provider.
run_variant "ah-auto-on-hostfs" "$HOST_BASE_REPO" "$baseline_used_host" \
  --strategy ah --fs-snapshots auto --working-copy cow-overlay \
  --instances "$INSTANCES" -- "${WORKLOAD[@]}"

# 5) AH/git provider (portable fallback). Uses XDG_CACHE_HOME for worktrees/shadows.
run_variant "ah-git-worktree" "$HOST_BASE_REPO" "$baseline_used_host" \
  --strategy ah --fs-snapshots git --working-copy worktree \
  --instances "$INSTANCES" -- "${WORKLOAD[@]}"

# 6) Competitor baseline: manual git worktrees under out_dir/worktrees.
run_variant "manual-git-worktree" "$HOST_BASE_REPO" "$baseline_used_host" \
  --strategy git-worktree --instances "$INSTANCES" -- "${WORKLOAD[@]}"

# 7) In-place reference (no isolation).
run_variant "ah-disable-in-place-i1" "$HOST_BASE_REPO" "$baseline_used_host" \
  --strategy ah --fs-snapshots disable --working-copy in-place \
  --instances 1 -- "${WORKLOAD[@]}"

python3 - <<PY | tee "$SUMMARY_TXT"
import json
from pathlib import Path

rows = [json.loads(line) for line in Path("$RESULTS_JSONL").read_text(encoding="utf-8").splitlines() if line.strip()]

print("WorkspaceBench provider matrix summary")
print(f"dataset_parent=$PARENT_DATASET")
print(f"dataset_host_repo=$HOST_REPO_DATASET")
print(f"mountpoint_parent=$PARENT_MOUNTPOINT")
print(f"host_base_repo=$HOST_BASE_REPO")
print(f"agentfs_base_repo=$AGENTFS_BASE_REPO")
print(f"git_head=$COMMIT")
print(f"instances=$INSTANCES")
print(f"prime_fraction=$PRIME_FRACTION")
print(f"baseline_used_bytes_after_prime_agentfs={int($baseline_used_agentfs)}")
print(f"baseline_used_bytes_after_prime_host={int($baseline_used_host)}")
print()

def fmt(v):
    return "<n/a>" if v is None else str(v)

for r in rows:
    variant = r.get("variant")
    status = r.get("status")
    if status != 0:
        print(f"- {variant}: FAIL status={status} out_dir={r.get('out_dir')}")
        continue
    used = r.get("zfs_used_delta_bytes_since_prime")
    first = r.get("first_test_ms_median")
    providers = r.get("providers")
    wcs = r.get("working_copies")
    print(f"- {variant}: zfs_used_delta={fmt(used)} bytes; first_test_ms_median={fmt(first)}; providers={providers}; working_copies={wcs}")
PY

echo
echo "Artifacts:"
echo "  parent_dataset=$PARENT_DATASET"
echo "  host_repo_dataset=$HOST_REPO_DATASET"
echo "  mountpoint=$PARENT_MOUNTPOINT"
echo "  results=$RESULTS_JSONL"
echo "  summary=$SUMMARY_TXT"

if [ "$DESTROY_DATASET" != "1" ]; then
  echo
  echo "To remove everything:"
  echo "  sudo zfs destroy -r $PARENT_DATASET"
fi
