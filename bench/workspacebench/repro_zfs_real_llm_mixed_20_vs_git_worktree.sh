#!/usr/bin/env bash
# Copyright 2025 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

set -euo pipefail

if [ "${1:-}" = "-h" ] || [ "${1:-}" = "--help" ]; then
  cat <<'USAGE'
Run a mixed real-LLM workload benchmark on ZFS:
  AH (zfs + cow-overlay) vs git worktrees, with:
  - 10 Codex instances
  - 10 Claude instances
  - 20 distinct workload profiles (45s .. 300s target duration)

Prerequisites:
  - OUT_ROOT is on ZFS.
  - `workspace_bench`, `ah`, and `ah-fs-snapshots-daemonctl` are built.
  - AH snapshots daemon is running:
      AGENTFS_FUSE_AUTOMOUNT=0 just start-ah-fs-snapshots-daemon
  - Codex CLI and Claude auth are available.

Environment overrides:
  WSBENCH_COMMIT=<sha>                      (default: repo HEAD)
  WSBENCH_CODEX_INSTANCES=10                (default: 10)
  WSBENCH_CLAUDE_INSTANCES=10               (default: 10)
  WSBENCH_OUT_ROOT=/AH_test_zfs/...         (default: /AH_test_zfs/test_dataset/wsbench-real-llm-mixed20-<timestamp>)
  WSBENCH_CODEX_MODEL=gpt-5                 (default: gpt-5)
  WSBENCH_CODEX_REASONING_EFFORT=high       (default: high)
  WSBENCH_CLAUDE_MODEL=haiku                (default: haiku)
  WSBENCH_AGENT_TIMEOUT_SECONDS=420         (default: 420)
  WSBENCH_AH_BIN=<path>                     (default: <repo>/target/debug/ah)
  WSBENCH_SKIP_AGENT_SMOKE=0|1              (default: 0; set 1 to skip preflight)
  WSBENCH_AGENT_SMOKE_TIMEOUT=180           (default: 180 seconds)
  WSBENCH_SEED_CACHE=0|1                    (default: 1)
  WSBENCH_CACHE_FILES=1024                  (default: 1024)
  WSBENCH_CACHE_FILE_SIZE_KIB=128           (default: 128)
  WSBENCH_KEEP_WORKSPACES=0|1               (default: 0; set 1 to keep all workspace dirs)
  WSBENCH_KEEP_BASE=0|1                     (default: 0; keep base worktree if 1)

Outputs:
  - $WSBENCH_OUT_ROOT/ah-zfs-cow-iN/run.json
  - $WSBENCH_OUT_ROOT/git-worktree-iN/run.json
  - $WSBENCH_OUT_ROOT/*/summary.txt
  - $WSBENCH_OUT_ROOT/*/instances/instance-*.log
  - workspace dirs are deleted by default after each strategy run

Printed metrics:
  - Success counts
  - Agent distribution from logs (codex/claude)
  - t_first_output_ms median ratio (git/ah)
  - t_exit_ms median ratio (git/ah)
  - zfs_used_bytes_delta_before_cleanup ratio (git/ah)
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
need codex
need claude

REPO_ROOT="$(git rev-parse --show-toplevel)"
RUNNER="$REPO_ROOT/target/debug/workspace_bench"
DAEMONCTL="$REPO_ROOT/target/release/ah-fs-snapshots-daemonctl"
AH_BIN="${WSBENCH_AH_BIN:-$REPO_ROOT/target/debug/ah}"
WORKLOAD_PATH="$REPO_ROOT/bench/workspacebench/workloads/real_llm_mixed_profiles_workload.sh"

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
if [ ! -x "$WORKLOAD_PATH" ]; then
  echo "workload script not found or not executable: $WORKLOAD_PATH" >&2
  exit 1
fi

COMMIT_RAW="${WSBENCH_COMMIT:-HEAD}"
COMMIT="$(git -C "$REPO_ROOT" rev-parse "$COMMIT_RAW")"
COMMIT_SHORT="${COMMIT:0:12}"

CODEX_INSTANCES="${WSBENCH_CODEX_INSTANCES:-10}"
CLAUDE_INSTANCES="${WSBENCH_CLAUDE_INSTANCES:-10}"
for n in "$CODEX_INSTANCES" "$CLAUDE_INSTANCES"; do
  if ! [[ "$n" =~ ^[1-9][0-9]*$ ]]; then
    echo "WSBENCH_CODEX_INSTANCES and WSBENCH_CLAUDE_INSTANCES must be positive integers" >&2
    exit 1
  fi
done
INSTANCES=$((CODEX_INSTANCES + CLAUDE_INSTANCES))

KEEP_BASE="${WSBENCH_KEEP_BASE:-0}"
KEEP_WORKSPACES="${WSBENCH_KEEP_WORKSPACES:-0}"
OUT_ROOT="${WSBENCH_OUT_ROOT:-/AH_test_zfs/test_dataset/wsbench-real-llm-mixed20-$(date -u +%Y%m%d-%H%M%S)}"
CODEX_MODEL="${WSBENCH_CODEX_MODEL:-gpt-5}"
CODEX_REASONING_EFFORT="${WSBENCH_CODEX_REASONING_EFFORT:-high}"
CLAUDE_MODEL="${WSBENCH_CLAUDE_MODEL:-haiku}"
SKIP_AGENT_SMOKE="${WSBENCH_SKIP_AGENT_SMOKE:-0}"
AGENT_SMOKE_TIMEOUT="${WSBENCH_AGENT_SMOKE_TIMEOUT:-180}"
AGENT_TIMEOUT_SECONDS="${WSBENCH_AGENT_TIMEOUT_SECONDS:-420}"
SEED_CACHE="${WSBENCH_SEED_CACHE:-1}"
CACHE_FILES="${WSBENCH_CACHE_FILES:-1024}"
CACHE_FILE_SIZE_KIB="${WSBENCH_CACHE_FILE_SIZE_KIB:-128}"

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
if ! [[ "$KEEP_WORKSPACES" =~ ^[01]$ ]]; then
  echo "WSBENCH_KEEP_WORKSPACES must be 0 or 1, got: $KEEP_WORKSPACES" >&2
  exit 1
fi
if ! [[ "$AGENT_TIMEOUT_SECONDS" =~ ^[1-9][0-9]*$ ]]; then
  echo "WSBENCH_AGENT_TIMEOUT_SECONDS must be a positive integer, got: $AGENT_TIMEOUT_SECONDS" >&2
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
EOF
    exit 1
  fi
  export AH_FS_SNAPSHOTS_DAEMON_SOCKET="$SOCKET_PATH"
else
  echo "warning: daemonctl not found at $DAEMONCTL; proceeding without explicit socket validation" >&2
fi

if [ "$SKIP_AGENT_SMOKE" != "1" ]; then
  echo "Running codex smoke preflight: model=$CODEX_MODEL effort=$CODEX_REASONING_EFFORT timeout=${AGENT_SMOKE_TIMEOUT}s"
  if ! timeout "$AGENT_SMOKE_TIMEOUT" codex exec \
    --dangerously-bypass-approvals-and-sandbox \
    --json \
    -c "model_reasoning_effort=\"$CODEX_REASONING_EFFORT\"" \
    --model "$CODEX_MODEL" \
    "Reply exactly READY. Do not use tools." >/dev/null; then
    cat >&2 <<EOF
Codex smoke preflight failed for model=$CODEX_MODEL.
Check codex auth/model access and retry.
EOF
    exit 1
  fi

  echo "Running claude smoke preflight: model=$CLAUDE_MODEL timeout=${AGENT_SMOKE_TIMEOUT}s"
  if ! timeout "$AGENT_SMOKE_TIMEOUT" claude \
    -p \
    --output-format json \
    --dangerously-skip-permissions \
    --model "$CLAUDE_MODEL" \
    "Reply exactly READY. Do not use tools." >/dev/null; then
    cat >&2 <<EOF
Claude smoke preflight failed for model=$CLAUDE_MODEL.
Check authentication and connectivity, then retry.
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
echo "instances_total=$INSTANCES (codex=$CODEX_INSTANCES claude=$CLAUDE_INSTANCES)"
echo "codex_model=$CODEX_MODEL codex_reasoning_effort=$CODEX_REASONING_EFFORT"
echo "claude_model=$CLAUDE_MODEL"
echo "agent_timeout_seconds=$AGENT_TIMEOUT_SECONDS"
echo "seed_cache=$SEED_CACHE cache_files=$CACHE_FILES cache_file_size_kib=$CACHE_FILE_SIZE_KIB"
echo "keep_workspaces=$KEEP_WORKSPACES"

RUNNER_KEEP_ARGS=()
if [ "$KEEP_WORKSPACES" = "1" ]; then
  RUNNER_KEEP_ARGS+=(--keep-workspaces)
fi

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

RUN_GIT="$OUT_ROOT/git-worktree-i$INSTANCES"
RUN_AH="$OUT_ROOT/ah-zfs-cow-i$INSTANCES"

WORKLOAD=(bash -lc "$WORKLOAD_PATH")

echo "Running git-worktree i=$INSTANCES: $RUN_GIT"
CI=1 CARGO_TERM_COLOR=never \
  WSBENCH_AH_BIN="$AH_BIN" \
  WSBENCH_CODEX_INSTANCES="$CODEX_INSTANCES" \
  WSBENCH_CLAUDE_INSTANCES="$CLAUDE_INSTANCES" \
  WSBENCH_CODEX_MODEL="$CODEX_MODEL" \
  WSBENCH_CODEX_REASONING_EFFORT="$CODEX_REASONING_EFFORT" \
  WSBENCH_CLAUDE_MODEL="$CLAUDE_MODEL" \
  WSBENCH_AGENT_TIMEOUT_SECONDS="$AGENT_TIMEOUT_SECONDS" \
  WSBENCH_CACHE_FILES="$CACHE_FILES" \
  WSBENCH_CACHE_FILE_SIZE_KIB="$CACHE_FILE_SIZE_KIB" \
  "$RUNNER" \
  --no-du \
  "${RUNNER_KEEP_ARGS[@]}" \
  --repo "$BASE_REPO" \
  --out-dir "$RUN_GIT" \
  --strategy git-worktree \
  --instances "$INSTANCES" \
  -- "${WORKLOAD[@]}"

echo "Running AH zfs+cow-overlay i=$INSTANCES: $RUN_AH"
CI=1 CARGO_TERM_COLOR=never \
  WSBENCH_AH_BIN="$AH_BIN" \
  WSBENCH_CODEX_INSTANCES="$CODEX_INSTANCES" \
  WSBENCH_CLAUDE_INSTANCES="$CLAUDE_INSTANCES" \
  WSBENCH_CODEX_MODEL="$CODEX_MODEL" \
  WSBENCH_CODEX_REASONING_EFFORT="$CODEX_REASONING_EFFORT" \
  WSBENCH_CLAUDE_MODEL="$CLAUDE_MODEL" \
  WSBENCH_AGENT_TIMEOUT_SECONDS="$AGENT_TIMEOUT_SECONDS" \
  WSBENCH_CACHE_FILES="$CACHE_FILES" \
  WSBENCH_CACHE_FILE_SIZE_KIB="$CACHE_FILE_SIZE_KIB" \
  "$RUNNER" \
  --no-du \
  "${RUNNER_KEEP_ARGS[@]}" \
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
import re
import statistics
from pathlib import Path

run_ah = Path("$RUN_AH") / "run.json"
run_git = Path("$RUN_GIT") / "run.json"
ah = json.loads(run_ah.read_text(encoding="utf-8"))
git = json.loads(run_git.read_text(encoding="utf-8"))

meta_re = re.compile(r"workload_meta\\s+instance_index=(\\d+)\\s+agent=(\\w+)\\s+profile=(\\d+)\\s+target_seconds=(\\d+)")

def ok_values(run, field):
    return [r.get(field) for r in run.get("instance_results", []) if r.get("success") and r.get(field) is not None]

def med(vals):
    return statistics.median(vals) if vals else None

def fmt(vals):
    if not vals:
        return "-"
    vals = sorted(vals)
    return f"{vals[0]}/{statistics.median(vals)}/{vals[-1]}"

def scan_agent_distribution(run_dir: Path):
    counts = {"codex": 0, "claude": 0}
    targets = []
    for log_path in sorted((run_dir / "instances").glob("instance-*.log")):
      for line in log_path.read_text(encoding="utf-8", errors="replace").splitlines():
          m = meta_re.search(line)
          if not m:
              continue
          agent = m.group(2)
          tgt = int(m.group(4))
          if agent in counts:
              counts[agent] += 1
          targets.append(tgt)
          break
    return counts, targets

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

ah_counts, ah_targets = scan_agent_distribution(Path("$RUN_AH"))
git_counts, git_targets = scan_agent_distribution(Path("$RUN_GIT"))

print(f"success_ah={ah_ok}/{len(ah.get('instance_results', []))}")
print(f"success_git={git_ok}/{len(git.get('instance_results', []))}")
print(f"ah_setup_ms_min_med_max={fmt(ah_setup)}")
print(f"git_setup_ms_min_med_max={fmt(git_setup)}")
print(f"ah_first_output_ms_min_med_max={fmt(ah_first_out)}")
print(f"git_first_output_ms_min_med_max={fmt(git_first_out)}")
print(f"ah_exit_ms_min_med_max={fmt(ah_exit)}")
print(f"git_exit_ms_min_med_max={fmt(git_exit)}")
print(f"ah_agent_counts={ah_counts}")
print(f"git_agent_counts={git_counts}")
if ah_targets:
    print(f"ah_target_seconds_min_max={min(ah_targets)}/{max(ah_targets)}")
if git_targets:
    print(f"git_target_seconds_min_max={min(git_targets)}/{max(git_targets)}")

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
