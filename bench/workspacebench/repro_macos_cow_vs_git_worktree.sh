#!/usr/bin/env bash
# Copyright 2025 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

set -euo pipefail

if [ "${1:-}" = "-h" ] || [ "${1:-}" = "--help" ]; then
  cat <<'USAGE'
Reproduce “CoW vs git worktrees” on macOS using WorkspaceBench.

This script mirrors the Linux/ZFS repro structure:
  1) AgentFS + CoW overlay run (N instances, with `--prime-base`)
  2) git worktree baseline run (N instances, with `--prime-base`)

Metrics:
  - Uses AgentFS backstore growth (du) as the disk delta metric:
      - Set a fixed backstore root (AGENTFS_BACKSTORE_ROOT)
      - Pass `--du-backstore <path>` to workspace_bench
      - Read `backstore_apparent_bytes_delta_before_cleanup_since_prime` from run.json
  - For git worktrees, reports `du` over the run's `worktrees/` directory (bytes).

Prereqs:
  - AgentFS provider experiment enabled via env:
      AH_ENABLE_AGENTFS_PROVIDER=1
  - Recommended for meaningful CoW + priming on macOS:
      AH_WS_BENCH_AGENTFS_TARGET_DIR_IN_WORKSPACE=1
    (Otherwise the benchmark may redirect `CARGO_TARGET_DIR` away from `target/`, and CoW/priming
    won't apply to build artifacts.)
  - `workspace_bench` built at: target/debug/workspace_bench
  - `jq` and `python3` installed.

Environment overrides:
  WSBENCH_COMMIT=<sha>            (default: repo HEAD)
  WSBENCH_INSTANCES=5             (default: 5)
  WSBENCH_PRIME_FRACTION=0.5      (default: 0.5)
  WSBENCH_OUT_ROOT=/tmp/<dir>     (default: /tmp/wsbench-macos-cow-vs-worktree-<timestamp>)
  WSBENCH_NO_DU=0|1               (default: 1; passes --no-du to workspace_bench)
  WSBENCH_BACKSTORE_ROOT=/tmp/<dir> (default: $WSBENCH_OUT_ROOT/backstore)
  WSBENCH_PRIME_INCLUDE_PACKAGES=<csv>   (optional; passed as --prime-include-package per entry)
  WSBENCH_PRIME_CARGO_ARGS="<args>"      (optional; passed to workspace_bench --prime-cargo-args)
  WSBENCH_PRIME_EXTRA_CMDS=$'<cmd>\\n<cmd>' (optional; passed as --prime-extra-cmd per line)

Workload override:
  Pass a custom command after `--` (default runs an ah-cli-focused workload):
    bench/workspacebench/repro_macos_cow_vs_git_worktree.sh -- \
      target/debug/wsbench_cmd \
        --cmd "cargo build --locked -p ah-cli --bin ah --features agentfs -j 1" \
        --cmd "cargo build --locked -p llm-api-proxy -j 1" \
        --cmd "cargo test --locked -p ah-cli --lib -j 1 -- --test-threads=1"

  Note: avoid `/bin/bash -lc ...` on macOS in AgentFS interpose mode. SIP disables
  `DYLD_INSERT_LIBRARIES` for system-protected binaries, which prevents the interpose shim from
  loading and breaks per-instance branch isolation (you'll see shared `target/.cargo-lock`).

Outputs:
  Creates $WSBENCH_OUT_ROOT with:
    - agentfs-iN/     (run.json, summary.txt, instance logs)
    - git-iN/         (run.json, summary.txt, instance logs)

Example:
  AH_ENABLE_AGENTFS_PROVIDER=1 AH_WS_BENCH_AGENTFS_TARGET_DIR_IN_WORKSPACE=1 \
    bench/workspacebench/repro_macos_cow_vs_git_worktree.sh
USAGE
  exit 0
fi

if [ "$(uname -s)" != "Darwin" ]; then
  echo "This repro script is macOS-only (uname=$(uname -s))" >&2
  exit 1
fi

need() {
  if ! command -v "$1" >/dev/null 2>&1; then
    echo "missing dependency: $1" >&2
    exit 1
  fi
}

need git
need jq
need python3

REPO_ROOT="$(git rev-parse --show-toplevel)"
RUNNER="$REPO_ROOT/target/debug/workspace_bench"
CMD_RUNNER="${AH_WS_BENCH_CMD_RUNNER:-$REPO_ROOT/target/debug/wsbench_cmd}"

COMMIT_RAW="${WSBENCH_COMMIT:-HEAD}"
COMMIT="$(git -C "$REPO_ROOT" rev-parse "$COMMIT_RAW")"
COMMIT_SHORT="${COMMIT:0:12}"
INSTANCES="${WSBENCH_INSTANCES:-5}"
PRIME_FRACTION="${WSBENCH_PRIME_FRACTION:-0.5}"
NO_DU="${WSBENCH_NO_DU:-1}"
OUT_ROOT="${WSBENCH_OUT_ROOT:-/tmp/wsbench-macos-cow-vs-worktree-$(date -u +%Y%m%d-%H%M%S)}"
BACKSTORE_ROOT="${WSBENCH_BACKSTORE_ROOT:-$OUT_ROOT/backstore}"

WORKLOAD=()
if [ "${1:-}" = "--" ]; then
  shift
  WORKLOAD=("$@")
fi
USING_DEFAULT_WORKLOAD=0
if [ ${#WORKLOAD[@]} -eq 0 ]; then
  USING_DEFAULT_WORKLOAD=1
  WORKLOAD=("$CMD_RUNNER"
    --cmd "cargo build --locked -p ah-cli --bin ah --features agentfs -j 1"
    --cmd "cargo build --locked -p llm-api-proxy -j 1"
    --cmd "cargo test --locked -p ah-cli --lib -j 1 -- --test-threads=1")
fi

mkdir -p "$OUT_ROOT"
mkdir -p "$BACKSTORE_ROOT"

if [ ! -x "$RUNNER" ]; then
  echo "workspace_bench binary not found at $RUNNER" >&2
  echo "build it with: cargo build -p ah-cli --features agentfs --bin workspace_bench" >&2
  exit 1
fi

if [ "$USING_DEFAULT_WORKLOAD" = "1" ] && [ ! -x "$CMD_RUNNER" ]; then
  echo "wsbench_cmd binary not found at $CMD_RUNNER" >&2
  echo "build it with: cargo build -p ah-cli --bin wsbench_cmd" >&2
  exit 1
fi

if [ "$USING_DEFAULT_WORKLOAD" = "1" ]; then
  if [ -z "${WSBENCH_PRIME_INCLUDE_PACKAGES:-}" ]; then
    WSBENCH_PRIME_INCLUDE_PACKAGES="ah-cli,llm-api-proxy"
  fi
  if [ -z "${WSBENCH_PRIME_EXTRA_CMDS:-}" ]; then
    WSBENCH_PRIME_EXTRA_CMDS=$'cargo build --locked -p ah-cli --bin ah --features agentfs -j 1\ncargo build --locked -p llm-api-proxy -j 1'
  fi
fi

INTERPOSE_SHIM="${AH_WS_BENCH_INTERPOSE_SHIM:-$REPO_ROOT/target/debug/libagentfs_interpose_shim.dylib}"
if [ ! -f "$INTERPOSE_SHIM" ]; then
  echo "AgentFS interpose shim not found at $INTERPOSE_SHIM" >&2
  echo "build it with: cargo build -p agentfs-interpose-shim" >&2
  exit 1
fi

STOP_EXEC="$REPO_ROOT/target/debug/wsbench_stop_exec"
if [ ! -x "$STOP_EXEC" ]; then
  echo "wsbench_stop_exec binary not found at $STOP_EXEC" >&2
  echo "build it with: cargo build -p ah-cli --bin wsbench_stop_exec" >&2
  exit 1
fi

NO_DU_ARGS=()
if [ "$NO_DU" = "1" ]; then
  NO_DU_ARGS+=(--no-du)
fi

PRIME_ARGS=()
if [ -n "${WSBENCH_PRIME_INCLUDE_PACKAGES:-}" ]; then
  IFS=',' read -r -a _prime_pkgs <<<"$WSBENCH_PRIME_INCLUDE_PACKAGES"
  for pkg in "${_prime_pkgs[@]}"; do
    if [ -n "$pkg" ]; then
      PRIME_ARGS+=(--prime-include-package "$pkg")
    fi
  done
fi
if [ -n "${WSBENCH_PRIME_CARGO_ARGS:-}" ]; then
  PRIME_ARGS+=(--prime-cargo-args "$WSBENCH_PRIME_CARGO_ARGS")
fi
if [ -n "${WSBENCH_PRIME_EXTRA_CMDS:-}" ]; then
  while IFS= read -r line; do
    if [ -n "$line" ]; then
      PRIME_ARGS+=(--prime-extra-cmd "$line")
    fi
  done <<<"$WSBENCH_PRIME_EXTRA_CMDS"
fi

HOST_BASE_REPO="$OUT_ROOT/host-base-repo-$COMMIT_SHORT"
GIT_BASE_REPO="$OUT_ROOT/git-base-repo-$COMMIT_SHORT"

cleanup() {
  git -C "$REPO_ROOT" worktree remove -f "$HOST_BASE_REPO" >/dev/null 2>&1 || true
  git -C "$REPO_ROOT" worktree remove -f "$GIT_BASE_REPO" >/dev/null 2>&1 || true
}
trap cleanup EXIT

echo "Creating base worktrees under $OUT_ROOT"
git -C "$REPO_ROOT" -c core.symlinks=false worktree add --detach "$HOST_BASE_REPO" "$COMMIT"
git -C "$REPO_ROOT" -c core.symlinks=false worktree add --detach "$GIT_BASE_REPO" "$COMMIT"

BASE_HEAD="$(git -C "$HOST_BASE_REPO" rev-parse HEAD)"
if [ "$BASE_HEAD" != "$COMMIT" ]; then
  echo "Host base HEAD mismatch: $HOST_BASE_REPO is at $BASE_HEAD, expected $COMMIT" >&2
  exit 1
fi
GIT_HEAD="$(git -C "$GIT_BASE_REPO" rev-parse HEAD)"
if [ "$GIT_HEAD" != "$COMMIT" ]; then
  echo "Git base HEAD mismatch: $GIT_BASE_REPO is at $GIT_HEAD, expected $COMMIT" >&2
  exit 1
fi

RUN_AGENTFS="$OUT_ROOT/agentfs-i$INSTANCES"
RUN_GIT="$OUT_ROOT/git-i$INSTANCES"

echo "Running AgentFS CoW i=$INSTANCES (prime_base fraction=$PRIME_FRACTION): $RUN_AGENTFS"
CI=1 CARGO_TERM_COLOR=never \
  AH_ENABLE_AGENTFS_PROVIDER=1 \
  AH_WS_BENCH_INTERPOSE_SHIM="$INTERPOSE_SHIM" \
  AH_WS_BENCH_AGENTFS_TARGET_DIR_IN_WORKSPACE=1 \
  AGENTFS_BACKSTORE_MODE=HostFs \
  AGENTFS_BACKSTORE_ROOT="$BACKSTORE_ROOT" \
  "$RUNNER" "${NO_DU_ARGS[@]}" --repo "$HOST_BASE_REPO" --out-dir "$RUN_AGENTFS" \
  --strategy ah --fs-snapshots agentfs --working-copy cow-overlay \
  --du-backstore "$BACKSTORE_ROOT" \
  --prime-base --prime-fraction "$PRIME_FRACTION" \
  "${PRIME_ARGS[@]}" \
  --instances "$INSTANCES" -- "${WORKLOAD[@]}"

echo "Running git worktree i=$INSTANCES (prime_base fraction=$PRIME_FRACTION): $RUN_GIT"
CI=1 CARGO_TERM_COLOR=never \
  "$RUNNER" "${NO_DU_ARGS[@]}" --repo "$GIT_BASE_REPO" --out-dir "$RUN_GIT" \
  --prime-base --prime-fraction "$PRIME_FRACTION" \
  "${PRIME_ARGS[@]}" \
  --strategy git-worktree --instances "$INSTANCES" -- "${WORKLOAD[@]}"

for run_dir in "$RUN_AGENTFS" "$RUN_GIT"; do
  got_head="$(jq -r '.git_head // empty' "$run_dir/run.json")"
  if [ "$got_head" != "$COMMIT" ]; then
    echo "git_head mismatch for $run_dir: got $got_head expected $COMMIT" >&2
    exit 1
  fi
done

agentfs_backstore_total="$(jq -r '.backstore_apparent_bytes_delta_before_cleanup // empty' "$RUN_AGENTFS/run.json")"
agentfs_backstore_since_prime="$(jq -r '.backstore_apparent_bytes_delta_before_cleanup_since_prime // empty' "$RUN_AGENTFS/run.json")"
git_worktrees_since_prime="$(jq -r '.git_worktrees_apparent_bytes_delta_before_cleanup_since_prime // empty' "$RUN_GIT/run.json")"

echo
echo "=== Results (disk bytes delta, before cleanup) ==="
echo "agentfs_backstore_delta_total=$agentfs_backstore_total"
echo "agentfs_backstore_delta_since_prime=$agentfs_backstore_since_prime"

python3 - <<PY
import subprocess
from pathlib import Path

git_bytes = 0
raw = "$git_worktrees_since_prime"
if raw:
    git_bytes = int(raw)
else:
    git_worktrees_dir = Path("$RUN_GIT") / "worktrees"
    out = subprocess.check_output(["du", "-sk", str(git_worktrees_dir)], text=True)
    git_kib = int(out.strip().split()[0])
    git_bytes = git_kib * 1024

agentfs_bytes = int("$agentfs_backstore_since_prime") if "$agentfs_backstore_since_prime" else 0
ratio = (git_bytes / agentfs_bytes) if agentfs_bytes else float("inf")

print(f"git_worktrees_delta_since_prime={git_bytes}")
print(f"git/agentfs_ratio={ratio:.2f}")
print(f"agentfs_backstore_gib={agentfs_bytes/1024**3:.3f}")
print(f"git_worktrees_gib={git_bytes/1024**3:.3f}")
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
echo "  agentfs=$RUN_AGENTFS"
echo "  git=$RUN_GIT"
