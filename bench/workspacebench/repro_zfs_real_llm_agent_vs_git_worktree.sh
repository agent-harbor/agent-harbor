#!/usr/bin/env bash
# Copyright 2025 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

set -euo pipefail

if [ "${1:-}" = "-h" ] || [ "${1:-}" = "--help" ]; then
  cat <<'USAGE'
Run a real LLM-backed, agent-style workload benchmark on ZFS:
  AH (zfs + cow-overlay) vs git worktrees.

This benchmark executes real non-interactive `ah agent start` runs in each workspace
while preserving the warm-cache asymmetry:
  - Base repo seeds `.wsbench_cache` once.
  - AH/ZFS CoW workspaces inherit cache.
  - Git worktrees regenerate cache per workspace.

Prerequisites:
  - OUT_ROOT is on ZFS.
  - `workspace_bench` and `ah` are built:
      cargo build -p ah-cli --features "agentfs zfs" --bin workspace_bench
      cargo build -p ah-cli --bin ah
  - AH snapshots daemon is running (for ZFS provider):
      AGENTFS_FUSE_AUTOMOUNT=0 just start-ah-fs-snapshots-daemon
  - Selected agent is authenticated for non-interactive runs.

Environment overrides:
  WSBENCH_COMMIT=<sha>                      (default: repo HEAD)
  WSBENCH_INSTANCES=10                      (default: 10; stress >5)
  WSBENCH_OUT_ROOT=/AH_test_zfs/...         (default: /AH_test_zfs/test_dataset/wsbench-real-llm-agent-<timestamp>)
  WSBENCH_LLM_AGENT=claude                  (default: claude)
  WSBENCH_LLM_MODEL=haiku                   (default: haiku)
  WSBENCH_AH_BIN=<path>                     (default: <repo>/target/debug/ah)
  WSBENCH_SKIP_AGENT_SMOKE=0|1              (default: 0; set 1 to skip preflight)
  WSBENCH_AGENT_SMOKE_TIMEOUT=180           (default: 180 seconds)
  WSBENCH_SEED_CACHE=0|1                    (default: 1)
  WSBENCH_CACHE_FILES=1024                  (default: 1024)
  WSBENCH_CACHE_FILE_SIZE_KIB=128           (default: 128)
  WSBENCH_KEEP_BASE=0|1                     (default: 0; keep base worktree if 1)
  AH_FS_SNAPSHOTS_DAEMON_SOCKET=<path>      (optional; overrides daemon socket)

Outputs:
  - $WSBENCH_OUT_ROOT/ah-zfs-cow-iN/run.json
  - $WSBENCH_OUT_ROOT/git-worktree-iN/run.json
  - $WSBENCH_OUT_ROOT/*/summary.txt
  - workspace directories are kept (runner uses --keep-workspaces for stable disk deltas)

Printed comparison metrics:
  - zfs_used_bytes_delta_before_cleanup ratio (git/ah)
  - t_first_output_ms median ratio (git/ah)
  - t_exit_ms median ratio (git/ah)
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
need timeout

REPO_ROOT="$(git rev-parse --show-toplevel)"
RUNNER="$REPO_ROOT/target/debug/workspace_bench"
DAEMONCTL="$REPO_ROOT/target/release/ah-fs-snapshots-daemonctl"
AH_BIN="${WSBENCH_AH_BIN:-$REPO_ROOT/target/debug/ah}"

if [ ! -x "$RUNNER" ]; then
  echo "workspace_bench binary not found at $RUNNER" >&2
  echo "build it with: cargo build -p ah-cli --features \"agentfs zfs\" --bin workspace_bench" >&2
  exit 1
fi

if [ ! -x "$AH_BIN" ]; then
  echo "ah binary not found at $AH_BIN" >&2
  echo "build it with: cargo build -p ah-cli --bin ah" >&2
  exit 1
fi

COMMIT_RAW="${WSBENCH_COMMIT:-HEAD}"
COMMIT="$(git -C "$REPO_ROOT" rev-parse "$COMMIT_RAW")"
COMMIT_SHORT="${COMMIT:0:12}"
INSTANCES="${WSBENCH_INSTANCES:-10}"
KEEP_BASE="${WSBENCH_KEEP_BASE:-0}"
OUT_ROOT="${WSBENCH_OUT_ROOT:-/AH_test_zfs/test_dataset/wsbench-real-llm-agent-$(date -u +%Y%m%d-%H%M%S)}"
LLM_AGENT="${WSBENCH_LLM_AGENT:-claude}"
LLM_MODEL="${WSBENCH_LLM_MODEL:-haiku}"
SKIP_AGENT_SMOKE="${WSBENCH_SKIP_AGENT_SMOKE:-0}"
AGENT_SMOKE_TIMEOUT="${WSBENCH_AGENT_SMOKE_TIMEOUT:-180}"
SEED_CACHE="${WSBENCH_SEED_CACHE:-1}"
CACHE_FILES="${WSBENCH_CACHE_FILES:-1024}"
CACHE_FILE_SIZE_KIB="${WSBENCH_CACHE_FILE_SIZE_KIB:-128}"

if ! [[ "$INSTANCES" =~ ^[1-9][0-9]*$ ]]; then
  echo "WSBENCH_INSTANCES must be a positive integer, got: $INSTANCES" >&2
  exit 1
fi
if ! [[ "$SEED_CACHE" =~ ^[01]$ ]]; then
  echo "WSBENCH_SEED_CACHE must be 0 or 1, got: $SEED_CACHE" >&2
  exit 1
fi
if ! [[ "$SKIP_AGENT_SMOKE" =~ ^[01]$ ]]; then
  echo "WSBENCH_SKIP_AGENT_SMOKE must be 0 or 1, got: $SKIP_AGENT_SMOKE" >&2
  exit 1
fi
if ! [[ "$CACHE_FILES" =~ ^[1-9][0-9]*$ ]]; then
  echo "WSBENCH_CACHE_FILES must be a positive integer, got: $CACHE_FILES" >&2
  exit 1
fi
if ! [[ "$CACHE_FILE_SIZE_KIB" =~ ^[1-9][0-9]*$ ]]; then
  echo "WSBENCH_CACHE_FILE_SIZE_KIB must be a positive integer, got: $CACHE_FILE_SIZE_KIB" >&2
  exit 1
fi

WORKLOAD_SCRIPT="bench/workspacebench/workloads/real_llm_agent_workload.sh"
WORKLOAD_PATH="$REPO_ROOT/$WORKLOAD_SCRIPT"
if [ ! -x "$WORKLOAD_PATH" ]; then
  echo "workload script not found or not executable: $WORKLOAD_PATH" >&2
  exit 1
fi

mkdir -p "$OUT_ROOT"

FSTYPE="$(df -PT "$OUT_ROOT" | awk 'NR==2 {print $2}')"
if [ "$FSTYPE" != "zfs" ]; then
  echo "OUT_ROOT is not on ZFS: OUT_ROOT=$OUT_ROOT fstype=$FSTYPE" >&2
  df -PT "$OUT_ROOT" >&2 || true
  exit 1
fi
DATASET="$(df -PT "$OUT_ROOT" | awk 'NR==2 {print $1}')"

if [ -x "$DAEMONCTL" ]; then
  SOCKET_PATH="${AH_FS_SNAPSHOTS_DAEMON_SOCKET:-$("$DAEMONCTL" print-socket-path)}"
  if ! "$DAEMONCTL" --socket-path "$SOCKET_PATH" ping >/dev/null 2>&1; then
    cat >&2 <<EOF
AH snapshots daemon is not reachable at:
  $SOCKET_PATH

Start it with:
  AGENTFS_FUSE_AUTOMOUNT=0 just start-ah-fs-snapshots-daemon

Or set AH_FS_SNAPSHOTS_DAEMON_SOCKET to a reachable socket path.
EOF
    exit 1
  fi
  export AH_FS_SNAPSHOTS_DAEMON_SOCKET="$SOCKET_PATH"
else
  echo "warning: daemonctl not found at $DAEMONCTL; proceeding without explicit socket validation" >&2
fi

if [ "$SKIP_AGENT_SMOKE" != "1" ]; then
  echo "Running agent smoke preflight: agent=$LLM_AGENT model=$LLM_MODEL timeout=${AGENT_SMOKE_TIMEOUT}s"
  if ! timeout "$AGENT_SMOKE_TIMEOUT" "$AH_BIN" agent start \
    --agent "$LLM_AGENT" \
    --non-interactive \
    --output-format json \
    --working-copy in-place \
    --fs-snapshots disable \
    --model "$LLM_MODEL" \
    --prompt "Reply exactly READY. Do not use tools." >/dev/null; then
    cat >&2 <<EOF
Agent smoke preflight failed for agent=$LLM_AGENT model=$LLM_MODEL.
Check authentication and connectivity, then retry.
You can bypass this check with: WSBENCH_SKIP_AGENT_SMOKE=1
EOF
    exit 1
  fi
fi

BASE_REPO="$OUT_ROOT/base-repo-$COMMIT_SHORT"
if [ -d "$BASE_REPO" ]; then
  echo "Refusing to overwrite existing base repo: $BASE_REPO" >&2
  exit 1
fi

cleanup() {
  if [ "$KEEP_BASE" != "1" ]; then
    git -C "$REPO_ROOT" worktree remove -f "$BASE_REPO" >/dev/null 2>&1 || true
  fi
}
trap cleanup EXIT

echo "zfs_dataset=$DATASET"
echo "commit=$COMMIT"
echo "out_root=$OUT_ROOT"
echo "instances=$INSTANCES"
echo "llm_agent=$LLM_AGENT llm_model=$LLM_MODEL"
echo "seed_cache=$SEED_CACHE cache_files=$CACHE_FILES cache_file_size_kib=$CACHE_FILE_SIZE_KIB"

echo "Creating base worktree: $BASE_REPO"
git -C "$REPO_ROOT" -c core.symlinks=false worktree add --detach "$BASE_REPO" "$COMMIT"

BASE_HEAD="$(git -C "$BASE_REPO" rev-parse HEAD)"
if [ "$BASE_HEAD" != "$COMMIT" ]; then
  echo "base HEAD mismatch: got=$BASE_HEAD expected=$COMMIT" >&2
  exit 1
fi

if [ "$SEED_CACHE" = "1" ]; then
  echo "Seeding warm cache in base repo (.wsbench_cache)..."
  WSBENCH_CACHE_FILES="$CACHE_FILES" \
    WSBENCH_CACHE_FILE_SIZE_KIB="$CACHE_FILE_SIZE_KIB" \
    python3 - "$BASE_REPO" <<'PY'
import hashlib
import os
import sys
from pathlib import Path

base_repo = Path(sys.argv[1])
cache_root = base_repo / ".wsbench_cache"
files = int(os.environ["WSBENCH_CACHE_FILES"])
kib = int(os.environ["WSBENCH_CACHE_FILE_SIZE_KIB"])
bytes_per_file = kib * 1024

def make_chunk(index: int, size: int) -> bytes:
    out = bytearray()
    counter = 0
    while len(out) < size:
        seed = f"{index}:{counter}".encode("utf-8")
        out.extend(hashlib.blake2b(seed, digest_size=32).digest())
        counter += 1
    return bytes(out[:size])

cache_root.mkdir(parents=True, exist_ok=True)
for i in range(files):
    (cache_root / f"chunk-{i:05d}.bin").write_bytes(make_chunk(i, bytes_per_file))
print(f"seeded_cache_files={files} seeded_cache_bytes_per_file={bytes_per_file}")
PY
fi

export WSBENCH_CACHE_FILES="$CACHE_FILES"
export WSBENCH_CACHE_FILE_SIZE_KIB="$CACHE_FILE_SIZE_KIB"

WORKLOAD=(
  bash
  -lc
  "$WORKLOAD_PATH"
)

RUN_GIT="$OUT_ROOT/git-worktree-i$INSTANCES"
RUN_AH="$OUT_ROOT/ah-zfs-cow-i$INSTANCES"

# Run git first to avoid overlap from asynchronous ZFS clone/snapshot cleanup
# that can occur after AH runs and distort git's zfs_used deltas.
echo "Running git-worktree i=$INSTANCES: $RUN_GIT"
CI=1 CARGO_TERM_COLOR=never \
  WSBENCH_AH_BIN="$AH_BIN" \
  WSBENCH_LLM_AGENT="$LLM_AGENT" \
  WSBENCH_LLM_MODEL="$LLM_MODEL" \
  WSBENCH_CACHE_FILES="$CACHE_FILES" \
  WSBENCH_CACHE_FILE_SIZE_KIB="$CACHE_FILE_SIZE_KIB" \
  "$RUNNER" \
  --no-du \
  --keep-workspaces \
  --repo "$BASE_REPO" \
  --out-dir "$RUN_GIT" \
  --strategy git-worktree \
  --instances "$INSTANCES" \
  -- "${WORKLOAD[@]}"

echo "Running AH zfs+cow-overlay i=$INSTANCES: $RUN_AH"
CI=1 CARGO_TERM_COLOR=never \
  WSBENCH_AH_BIN="$AH_BIN" \
  WSBENCH_LLM_AGENT="$LLM_AGENT" \
  WSBENCH_LLM_MODEL="$LLM_MODEL" \
  WSBENCH_CACHE_FILES="$CACHE_FILES" \
  WSBENCH_CACHE_FILE_SIZE_KIB="$CACHE_FILE_SIZE_KIB" \
  "$RUNNER" \
  --no-du \
  --keep-workspaces \
  --repo "$BASE_REPO" \
  --out-dir "$RUN_AH" \
  --strategy ah \
  --fs-snapshots zfs \
  --working-copy cow-overlay \
  --instances "$INSTANCES" \
  -- "${WORKLOAD[@]}"

for run_dir in "$RUN_AH" "$RUN_GIT"; do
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
import statistics
from pathlib import Path

run_ah = Path("$RUN_AH") / "run.json"
run_git = Path("$RUN_GIT") / "run.json"
ah = json.loads(run_ah.read_text(encoding="utf-8"))
git = json.loads(run_git.read_text(encoding="utf-8"))

def ok_values(run, field):
    return [r.get(field) for r in run.get("instance_results", []) if r.get("success") and r.get(field) is not None]

def med(vals):
    return statistics.median(vals) if vals else None

def fmt(vals):
    if not vals:
        return "-"
    vals = sorted(vals)
    return f"{vals[0]}/{statistics.median(vals)}/{vals[-1]}"

ah_setup = ok_values(ah, "t_setup_ms")
ah_first_out = ok_values(ah, "t_first_output_ms")
ah_exit = ok_values(ah, "t_exit_ms")

git_setup = ok_values(git, "t_setup_ms")
git_first_out = ok_values(git, "t_first_output_ms")
git_exit = ok_values(git, "t_exit_ms")

ah_ok = sum(1 for r in ah.get("instance_results", []) if r.get("success"))
git_ok = sum(1 for r in git.get("instance_results", []) if r.get("success"))

ah_z = ah.get("zfs_used_bytes_delta_before_cleanup")
git_z = git.get("zfs_used_bytes_delta_before_cleanup")

print(f"success_ah={ah_ok}/{len(ah.get('instance_results', []))}")
print(f"success_git={git_ok}/{len(git.get('instance_results', []))}")
print(f"ah_setup_ms_min_med_max={fmt(ah_setup)}")
print(f"git_setup_ms_min_med_max={fmt(git_setup)}")
print(f"ah_first_output_ms_min_med_max={fmt(ah_first_out)}")
print(f"git_first_output_ms_min_med_max={fmt(git_first_out)}")
print(f"ah_exit_ms_min_med_max={fmt(ah_exit)}")
print(f"git_exit_ms_min_med_max={fmt(git_exit)}")

if med(ah_first_out) and med(git_first_out):
    print(f"first_output_ms_git/ah_ratio={med(git_first_out)/med(ah_first_out):.2f}")
if med(ah_exit) and med(git_exit):
    print(f"exit_ms_git/ah_ratio={med(git_exit)/med(ah_exit):.2f}")

print(f"ah_zfs_used_delta_before_cleanup={ah_z}")
print(f"git_zfs_used_delta_before_cleanup={git_z}")
if ah_z is not None and git_z is not None and ah_z != 0:
    print(f"zfs_used_delta_before_cleanup_git/ah_ratio={git_z/ah_z:.2f}")
elif ah_z == 0 and git_z is not None:
    print("zfs_used_delta_before_cleanup_git/ah_ratio=inf")
PY

echo
echo "Run directories:"
echo "  ah=$RUN_AH"
echo "  git=$RUN_GIT"
