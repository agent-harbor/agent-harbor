#!/usr/bin/env bash
# Copyright 2025 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

set -euo pipefail

if [ "${1:-}" = "-h" ] || [ "${1:-}" = "--help" ]; then
  cat <<'USAGE'
Run a real LLM-backed, agent-style workload benchmark with AgentFS vs git worktrees.

On this Linux host the practical AgentFS benchmark path is `agentfs-interpose`,
which provisions overlay workspaces from a normal external repo clone.

Environment overrides:
  WSBENCH_COMMIT=<sha>                  (default: repo HEAD)
  WSBENCH_INSTANCES=10                  (default: 10)
  WSBENCH_AGENTFS_PROVIDER=agentfs-interpose
  WSBENCH_OUT_ROOT=/tmp/<dir>           (default: /tmp/wsbench-agentfs-real-llm-agent-<timestamp>)
  WSBENCH_LLM_AGENT=claude              (default: claude)
  WSBENCH_LLM_MODEL=haiku               (default: haiku)
  WSBENCH_AH_BIN=<path>                 (default: <repo>/target/debug/ah)
  WSBENCH_SKIP_AGENT_SMOKE=0|1          (default: 0)
  WSBENCH_AGENT_SMOKE_TIMEOUT=180       (default: 180)
  WSBENCH_SEED_CACHE=0|1                (default: 1)
  WSBENCH_CACHE_FILES=1024              (default: 1024)
  WSBENCH_CACHE_FILE_SIZE_KIB=128       (default: 128)
  WSBENCH_KEEP_BASE=0|1                 (default: 0)
  WSBENCH_KEEP_WORKSPACES=0|1           (default: 1)
USAGE
  exit 0
fi

SCRIPT_DIR="$(cd -- "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
# shellcheck source=bench/workspacebench/lib_agentfs_bench.sh
source "$SCRIPT_DIR/lib_agentfs_bench.sh"

wsbench_need git
wsbench_need jq
wsbench_need python3
wsbench_need timeout

REPO_ROOT="$(git rev-parse --show-toplevel)"
COMMIT_RAW="${WSBENCH_COMMIT:-HEAD}"
COMMIT="$(git -C "$REPO_ROOT" rev-parse "$COMMIT_RAW")"
COMMIT_SHORT="${COMMIT:0:12}"
INSTANCES="${WSBENCH_INSTANCES:-10}"
AGENTFS_PROVIDER="${WSBENCH_AGENTFS_PROVIDER:-agentfs-interpose}"
KEEP_BASE="${WSBENCH_KEEP_BASE:-0}"
KEEP_WORKSPACES="${WSBENCH_KEEP_WORKSPACES:-1}"
OUT_ROOT="${WSBENCH_OUT_ROOT:-/tmp/wsbench-agentfs-real-llm-agent-$(date -u +%Y%m%d-%H%M%S)}"
LLM_AGENT="${WSBENCH_LLM_AGENT:-claude}"
LLM_MODEL="${WSBENCH_LLM_MODEL:-haiku}"
SKIP_AGENT_SMOKE="${WSBENCH_SKIP_AGENT_SMOKE:-0}"
AGENT_SMOKE_TIMEOUT="${WSBENCH_AGENT_SMOKE_TIMEOUT:-180}"
SEED_CACHE="${WSBENCH_SEED_CACHE:-1}"
CACHE_FILES="${WSBENCH_CACHE_FILES:-1024}"
CACHE_FILE_SIZE_KIB="${WSBENCH_CACHE_FILE_SIZE_KIB:-128}"

wsbench_require_positive_int WSBENCH_INSTANCES "$INSTANCES"
wsbench_require_flag_01 WSBENCH_KEEP_BASE "$KEEP_BASE"
wsbench_require_flag_01 WSBENCH_KEEP_WORKSPACES "$KEEP_WORKSPACES"
wsbench_require_flag_01 WSBENCH_SKIP_AGENT_SMOKE "$SKIP_AGENT_SMOKE"
wsbench_require_flag_01 WSBENCH_SEED_CACHE "$SEED_CACHE"
wsbench_require_positive_int WSBENCH_CACHE_FILES "$CACHE_FILES"
wsbench_require_positive_int WSBENCH_CACHE_FILE_SIZE_KIB "$CACHE_FILE_SIZE_KIB"

mkdir -p "$OUT_ROOT"
RUNNER="${WSBENCH_RUNNER:-$(wsbench_resolve_binary "$REPO_ROOT" workspace_bench)}"
AH_BIN="${WSBENCH_AH_BIN:-$(wsbench_resolve_binary "$REPO_ROOT" ah)}"
WORKLOAD_PATH="$REPO_ROOT/bench/workspacebench/workloads/real_llm_agent_workload.sh"
BASE_REPO="$OUT_ROOT/base-repo-hostfs-$COMMIT_SHORT"
RUN_AH="$OUT_ROOT/ah-${AGENTFS_PROVIDER}-i$INSTANCES"
RUN_GIT="$OUT_ROOT/git-worktree-i$INSTANCES"

if [ ! -x "$AH_BIN" ]; then
  echo "ah binary not found at $AH_BIN" >&2
  exit 1
fi

if [ ! -x "$WORKLOAD_PATH" ]; then
  echo "workload script not found or not executable: $WORKLOAD_PATH" >&2
  exit 1
fi

cleanup() {
  if [ "${KEEP_BASE:-0}" != "1" ]; then
    rm -rf "$BASE_REPO" >/dev/null 2>&1 || true
  fi
}
trap cleanup EXIT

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

echo "commit=$COMMIT"
echo "out_root=$OUT_ROOT"
echo "instances=$INSTANCES"
echo "agentfs_provider=$AGENTFS_PROVIDER"
echo "llm_agent=$LLM_AGENT llm_model=$LLM_MODEL"
echo "seed_cache=$SEED_CACHE cache_files=$CACHE_FILES cache_file_size_kib=$CACHE_FILE_SIZE_KIB"

wsbench_create_base_clone "$REPO_ROOT" "$COMMIT" "$BASE_REPO"

if [ "$SEED_CACHE" = "1" ]; then
  echo "Seeding warm cache in base clone (.wsbench_cache)..."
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

export WSBENCH_CACHE_FILES="$CACHE_FILES"
export WSBENCH_CACHE_FILE_SIZE_KIB="$CACHE_FILE_SIZE_KIB"

KEEP_ARGS=()
if [ "$KEEP_WORKSPACES" = "1" ]; then
  KEEP_ARGS+=(--keep-workspaces)
fi

WORKLOAD=(
  bash
  -lc
  "$WORKLOAD_PATH"
)

echo "Running git-worktree i=$INSTANCES: $RUN_GIT"
CI=1 CARGO_TERM_COLOR=never \
  WSBENCH_AH_BIN="$AH_BIN" \
  WSBENCH_LLM_AGENT="$LLM_AGENT" \
  WSBENCH_LLM_MODEL="$LLM_MODEL" \
  WSBENCH_CACHE_FILES="$CACHE_FILES" \
  WSBENCH_CACHE_FILE_SIZE_KIB="$CACHE_FILE_SIZE_KIB" \
  "$RUNNER" \
  --no-du \
  "${KEEP_ARGS[@]}" \
  --repo "$BASE_REPO" \
  --out-dir "$RUN_GIT" \
  --strategy git-worktree \
  --instances "$INSTANCES" \
  -- "${WORKLOAD[@]}"

echo "Running AH $AGENTFS_PROVIDER+cow-overlay i=$INSTANCES: $RUN_AH"
AH_ENABLE_AGENTFS_PROVIDER=1 CI=1 CARGO_TERM_COLOR=never \
  WSBENCH_AH_BIN="$AH_BIN" \
  WSBENCH_LLM_AGENT="$LLM_AGENT" \
  WSBENCH_LLM_MODEL="$LLM_MODEL" \
  WSBENCH_CACHE_FILES="$CACHE_FILES" \
  WSBENCH_CACHE_FILE_SIZE_KIB="$CACHE_FILE_SIZE_KIB" \
  "$RUNNER" \
  --no-du \
  "${KEEP_ARGS[@]}" \
  --repo "$BASE_REPO" \
  --out-dir "$RUN_AH" \
  --strategy ah \
  --fs-snapshots "$AGENTFS_PROVIDER" \
  --working-copy cow-overlay \
  --instances "$INSTANCES" \
  -- "${WORKLOAD[@]}"

for run_dir in "$RUN_AH" "$RUN_GIT"; do
  got_head="$(jq -r '.git_head // empty' "$run_dir/run.json")"
  if [ "$got_head" != "$COMMIT" ]; then
    echo "git_head mismatch for $run_dir: got $got_head expected $COMMIT" >&2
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

ah = json.loads(Path("$RUN_AH/run.json").read_text(encoding="utf-8"))
git = json.loads(Path("$RUN_GIT/run.json").read_text(encoding="utf-8"))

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

ah_fs = ah.get("fs_used_bytes_delta_before_cleanup")
ah_zfs = ah.get("zfs_used_bytes_delta_before_cleanup")
git_fs = git.get("fs_used_bytes_delta_before_cleanup")
git_zfs = git.get("zfs_used_bytes_delta_before_cleanup")
disk_name = "zfs_used_bytes_delta_before_cleanup" if ah_zfs is not None and git_zfs is not None else "fs_used_bytes_delta_before_cleanup"
ah_disk = ah_zfs if disk_name.startswith("zfs") else ah_fs
git_disk = git_zfs if disk_name.startswith("zfs") else git_fs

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

print(f"disk_metric={disk_name}")
print(f"ah_disk_used_delta_before_cleanup={ah_disk}")
print(f"git_disk_used_delta_before_cleanup={git_disk}")
if ah_disk is not None and git_disk is not None:
    if ah_disk == 0:
        print("disk_used_delta_git/ah_ratio=inf")
    else:
        print(f"disk_used_delta_git/ah_ratio={git_disk/ah_disk:.2f}")
PY

echo
echo "Run directories:"
echo "  ah=$RUN_AH"
echo "  git=$RUN_GIT"
