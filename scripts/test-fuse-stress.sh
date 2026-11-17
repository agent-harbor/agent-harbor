#!/usr/bin/env bash
# Copyright 2025 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

set -euo pipefail

# Select this checkout's test snapshots daemon (and the worktree-isolated state
# paths): a test selects it itself, the dev shell does not
# (specs/FS-Snapshots/FS-Snapshots-Overview.md § "Development Mode").
export AH_DEV_MODE=1

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd "$SCRIPT_DIR/.." && pwd)"
LOG_ROOT="${FUSE_STRESS_LOG_ROOT:-$REPO_ROOT/logs}"
mkdir -p "$LOG_ROOT"
RUN_DIR="$(mktemp -d "$LOG_ROOT/fuse-stress-$(date +%Y%m%d-%H%M%S)-XXXXXX")"
RESULTS_FILE="$RUN_DIR/results.jsonl"
SUMMARY_FILE="$RUN_DIR/summary.json"
RUNTIME_DIR="$RUN_DIR/runtime"
BACKSTORE_DIR="$RUNTIME_DIR/backstore"
FUSE_CONFIG="$RUNTIME_DIR/hostfs-config.json"
MEMORY_CONFIG="$RUNTIME_DIR/memory-config.json"
MOUNTPOINT="${FUSE_STRESS_MOUNTPOINT:-$RUNTIME_DIR/mount}"

STRESS_PROCESSES="${FUSE_STRESS_PROCESSES:-4}"
STRESS_THREADS_PER_PROCESS="${FUSE_STRESS_THREADS_PER_PROCESS:-${FUSE_STRESS_THREADS:-4}}"
STRESS_DURATION="${FUSE_STRESS_DURATION_SEC:-120}"
STRESS_MAX_FILES="${FUSE_STRESS_MAX_FILES:-4096}"
STRESS_MAX_FILE_SIZE_KIB="${FUSE_STRESS_MAX_FILE_SIZE_KIB:-4096}"
STRESS_PROFILE="${FUSE_STRESS_PROFILE:-release}"
FS_HANDLE_LIMIT="${FUSE_STRESS_FS_HANDLE_LIMIT:-512}"
PROCESS_NOFILE_LIMIT="${FUSE_STRESS_PROCESS_NOFILE_LIMIT:-256}"
PROCESS_OPEN_ATTEMPTS="${FUSE_STRESS_PROCESS_OPEN_ATTEMPTS:-512}"
FS_OPEN_ATTEMPTS="${FUSE_STRESS_FS_OPEN_ATTEMPTS:-$((FS_HANDLE_LIMIT + 256))}"
MEMORY_CAPACITY_BYTES="${FUSE_STRESS_MEMORY_CAPACITY_BYTES:-8388608}"
MEMORY_WRITE_ATTEMPTS="${FUSE_STRESS_MEMORY_WRITE_ATTEMPTS:-67108864}"
CRASH_FILES="${FUSE_STRESS_CRASH_FILES:-256}"
CRASH_FILE_SIZE_KIB="${FUSE_STRESS_CRASH_FILE_SIZE_KIB:-1024}"
CRASH_SEED="${FUSE_STRESS_CRASH_SEED:-182821132529389}"
SKIP_FUSE_BUILD="${SKIP_FUSE_BUILD:-}"

TARGET_ROOT="${CARGO_TARGET_DIR:-$REPO_ROOT/target}"
if [[ "$TARGET_ROOT" != /* ]]; then
  TARGET_ROOT="$REPO_ROOT/$TARGET_ROOT"
fi
FUSE_HOST_BIN="${AGENTHARBORFS_FUSE_HOST_BIN:-$TARGET_ROOT/release/agentharborfs-fuse-host}"
STRESS_BIN="${AGENTHARBORFS_FUSE_STRESS_BIN:-$TARGET_ROOT/$STRESS_PROFILE/agentharborfs-fuse-stress}"

FUSE_HOST_PID=""
FUSE_HOST_START_TIME=""
FUSE_HOST_EXE=""
FUSE_HOST_SEQUENCE=0
MOUNTPOINT_OWNED=0
WORKLOAD_PIDS=()

mkdir -p "$RUNTIME_DIR" "$BACKSTORE_DIR"
: >"$RESULTS_FILE"
: >"$RUN_DIR/stress.log"

log() {
  echo "[$(date +%H:%M:%S)] $*" | tee -a "$RUN_DIR/stress.log"
}

die() {
  log "ERROR: $*"
  return 1
}

require_positive_integer() {
  local name="$1"
  local value="$2"
  if [[ ! "$value" =~ ^[1-9][0-9]*$ ]]; then
    die "$name must be a positive integer, got '$value'"
  fi
}

canonical_path() {
  python3 - "$1" <<'PY'
import os
import sys

print(os.path.realpath(sys.argv[1]))
PY
}

proc_identity() {
  local pid="$1"
  python3 - "$pid" <<'PY'
import pathlib
import sys

pid = int(sys.argv[1])
stat = pathlib.Path(f"/proc/{pid}/stat").read_text()
delimiter = stat.rfind(") ")
if delimiter < 0:
    raise SystemExit("invalid proc stat command delimiter")
fields = stat[delimiter + 2 :].split()
if len(fields) <= 19:
    raise SystemExit("invalid proc stat field count")
print(fields[0], fields[19])
PY
}

owned_host_matches() {
  local identity state start_time executable
  [[ -n "$FUSE_HOST_PID" && -n "$FUSE_HOST_START_TIME" && -n "$FUSE_HOST_EXE" ]] || return 1
  identity="$(proc_identity "$FUSE_HOST_PID" 2>/dev/null)" || return 1
  read -r state start_time <<<"$identity"
  [[ "$state" != "Z" && "$state" != "X" && "$start_time" == "$FUSE_HOST_START_TIME" ]] || return 1
  executable="$(canonical_path "/proc/$FUSE_HOST_PID/exe" 2>/dev/null)" || return 1
  [[ "$executable" == "$FUSE_HOST_EXE" ]]
}

wait_for_mount_state() {
  local expected="$1"
  local attempts="${2:-100}"
  local index=0
  while ((index < attempts)); do
    if mountpoint -q "$MOUNTPOINT" 2>/dev/null; then
      [[ "$expected" == "mounted" ]] && return 0
    else
      [[ "$expected" == "unmounted" ]] && return 0
    fi
    sleep 0.1
    ((index += 1))
  done
  return 1
}

reap_owned_host() {
  local status=0
  [[ -n "$FUSE_HOST_PID" ]] || return 0
  # Bash otherwise prints a job-control-style "Killed <command>" line for the
  # intentional SIGKILL phase even in this non-interactive harness.
  if wait "$FUSE_HOST_PID" 2>/dev/null; then
    status=0
  else
    status=$?
  fi
  FUSE_HOST_PID=""
  FUSE_HOST_START_TIME=""
  FUSE_HOST_EXE=""
  return "$status"
}

stop_owned_host() {
  local identity state _start deadline
  [[ -n "$FUSE_HOST_PID" ]] || return 0
  identity="$(proc_identity "$FUSE_HOST_PID" 2>/dev/null)" || {
    reap_owned_host || true
    return 0
  }
  read -r state _start <<<"$identity"
  if [[ "$state" == "Z" || "$state" == "X" ]]; then
    reap_owned_host || true
    return 0
  fi
  if ! owned_host_matches; then
    die "refusing to stop pid $FUSE_HOST_PID because its identity changed"
    return 1
  fi
  kill -TERM "$FUSE_HOST_PID"
  deadline=$((SECONDS + 10))
  while ((SECONDS < deadline)); do
    identity="$(proc_identity "$FUSE_HOST_PID" 2>/dev/null)" || break
    read -r state _start <<<"$identity"
    [[ "$state" == "Z" || "$state" == "X" ]] && break
    sleep 0.1
  done
  identity="$(proc_identity "$FUSE_HOST_PID" 2>/dev/null)" || true
  if [[ -n "$identity" ]]; then
    read -r state _start <<<"$identity"
    if [[ "$state" != "Z" && "$state" != "X" ]]; then
      owned_host_matches || {
        die "refusing to force-stop pid $FUSE_HOST_PID because its identity changed"
        return 1
      }
      kill -KILL "$FUSE_HOST_PID"
    fi
  fi
  reap_owned_host || true
}

unmount_owned_mount() {
  [[ "$MOUNTPOINT_OWNED" == "1" ]] || return 0
  mountpoint -q "$MOUNTPOINT" 2>/dev/null || return 0
  if command -v fusermount3 >/dev/null 2>&1; then
    fusermount3 -u "$MOUNTPOINT"
  elif command -v fusermount >/dev/null 2>&1; then
    fusermount -u "$MOUNTPOINT"
  else
    die "no userspace FUSE unmount helper is available for owned mount $MOUNTPOINT"
  fi
  wait_for_mount_state unmounted 100
}

cleanup() {
  local exit_status=$?
  trap - EXIT INT TERM
  local pid
  for pid in "${WORKLOAD_PIDS[@]}"; do
    kill -TERM "$pid" 2>/dev/null || true
    wait "$pid" 2>/dev/null || true
  done
  WORKLOAD_PIDS=()
  stop_owned_host || true
  unmount_owned_mount || true
  if [[ "$MOUNTPOINT_OWNED" == "1" ]] && ! mountpoint -q "$MOUNTPOINT" 2>/dev/null; then
    rm -rf "$MOUNTPOINT"
    # Backing blobs are runtime scratch, not diagnostic artifacts. Retaining
    # them can consume hundreds of MiB even in a short high-churn run; the
    # structured reports and phase logs remain under RUN_DIR.
    rm -rf "$BACKSTORE_DIR"
  fi
  exit "$exit_status"
}
trap cleanup EXIT INT TERM

validate_configuration() {
  local variable
  for variable in \
    STRESS_PROCESSES STRESS_THREADS_PER_PROCESS STRESS_DURATION STRESS_MAX_FILES \
    STRESS_MAX_FILE_SIZE_KIB FS_HANDLE_LIMIT PROCESS_NOFILE_LIMIT \
    PROCESS_OPEN_ATTEMPTS FS_OPEN_ATTEMPTS MEMORY_CAPACITY_BYTES \
    MEMORY_WRITE_ATTEMPTS CRASH_FILES CRASH_FILE_SIZE_KIB CRASH_SEED; do
    require_positive_integer "$variable" "${!variable}"
  done
  ((PROCESS_OPEN_ATTEMPTS > PROCESS_NOFILE_LIMIT)) ||
    die "process descriptor attempts must exceed the reduced process limit"
  ((FS_OPEN_ATTEMPTS > FS_HANDLE_LIMIT)) ||
    die "filesystem handle attempts must exceed AgentHarborFS's configured limit"
  ((MEMORY_WRITE_ATTEMPTS > MEMORY_CAPACITY_BYTES)) ||
    die "memory write attempts must exceed AgentHarborFS's configured capacity"
  if [[ -e "$MOUNTPOINT" || -L "$MOUNTPOINT" ]]; then
    die "refusing to use pre-existing mount path $MOUNTPOINT"
  fi
  MOUNTPOINT="$(
    python3 - "$MOUNTPOINT" <<'PY'
import os
import sys

print(os.path.abspath(sys.argv[1]))
PY
  )"
  mkdir -p "$MOUNTPOINT"
  MOUNTPOINT_OWNED=1
}

build_binaries() {
  if [[ -z "$SKIP_FUSE_BUILD" ]]; then
    log "Building exact FUSE test binaries"
    (cd "$REPO_ROOT" && just build-fuse-test-binaries) >>"$RUN_DIR/build.log" 2>&1
  else
    log "SKIP_FUSE_BUILD set; validating prebuilt exact binaries"
  fi
  [[ -x "$FUSE_HOST_BIN" ]] || die "FUSE host binary not found at $FUSE_HOST_BIN"
  [[ -x "$STRESS_BIN" ]] || die "stress binary not found at $STRESS_BIN"
  FUSE_HOST_BIN="$(canonical_path "$FUSE_HOST_BIN")"
  STRESS_BIN="$(canonical_path "$STRESS_BIN")"
}

write_configs() {
  python3 - \
    "$FUSE_CONFIG" "$MEMORY_CONFIG" "$BACKSTORE_DIR" \
    "$FS_HANDLE_LIMIT" "$MEMORY_CAPACITY_BYTES" "$(id -u)" "$(id -g)" <<'PY'
import json
import sys
from pathlib import Path

host_path, memory_path, backstore, handle_limit, memory_capacity, uid, gid = sys.argv[1:]

def base_config():
    return {
        "case_sensitivity": "Sensitive",
        "limits": {
            "max_open_handles": int(handle_limit),
            "max_branches": 64,
            "max_snapshots": 128,
        },
        "cache": {
            "attr_ttl_ms": 250,
            "entry_ttl_ms": 250,
            "negative_ttl_ms": 250,
            "enable_readdir_plus": True,
            "auto_cache": True,
            "writeback_cache": False,
            "direct_io": True,
            "enable_passthrough": False,
        },
        "enable_xattrs": True,
        "enable_ads": False,
        "track_events": False,
        "security": {
            "enforce_posix_permissions": True,
            "default_uid": int(uid),
            "default_gid": int(gid),
            "enable_windows_acl_compat": False,
            "root_bypass_permissions": False,
        },
        "overlay": {"enabled": False, "lower_root": None, "copyup_mode": "Lazy"},
        "interpose": {
            "enabled": False,
            "max_copy_bytes": 1048576,
            "require_reflink": False,
            "allow_windows_reparse": False,
        },
    }

host = base_config()
host["memory"] = {"max_bytes_in_memory": 268435456, "spill_directory": None}
host["backstore"] = {
    "HostFs": {"root": backstore, "prefer_native_snapshots": False}
}
memory = base_config()
memory["memory"] = {
    "max_bytes_in_memory": int(memory_capacity),
    "spill_directory": None,
}
memory["backstore"] = "InMemory"
Path(host_path).write_text(json.dumps(host, indent=2) + "\n", encoding="utf-8")
Path(memory_path).write_text(json.dumps(memory, indent=2) + "\n", encoding="utf-8")
PY
}

start_owned_host() {
  local config="$1"
  local host_log identity state start_time actual_exe deadline
  [[ -z "$FUSE_HOST_PID" ]] || die "an owned FUSE host is already active"
  mountpoint -q "$MOUNTPOINT" 2>/dev/null && die "owned mountpoint is already mounted"
  ((FUSE_HOST_SEQUENCE += 1))
  host_log="$RUN_DIR/host-$FUSE_HOST_SEQUENCE.log"
  log "Starting owned FUSE host $FUSE_HOST_BIN with $(basename "$config")"
  if command -v setsid >/dev/null 2>&1; then
    setsid "$FUSE_HOST_BIN" "$MOUNTPOINT" --auto-unmount --config "$config" \
      </dev/null >>"$host_log" 2>&1 &
  else
    "$FUSE_HOST_BIN" "$MOUNTPOINT" --auto-unmount --config "$config" \
      </dev/null >>"$host_log" 2>&1 &
  fi
  FUSE_HOST_PID=$!
  deadline=$((SECONDS + 10))
  while ((SECONDS < deadline)); do
    identity="$(proc_identity "$FUSE_HOST_PID" 2>/dev/null)" || {
      if ! kill -0 "$FUSE_HOST_PID" 2>/dev/null; then
        reap_owned_host || true
        die "owned FUSE host exited before mounting; see $host_log"
      fi
      sleep 0.1
      continue
    }
    read -r state start_time <<<"$identity"
    actual_exe="$(canonical_path "/proc/$FUSE_HOST_PID/exe" 2>/dev/null)" || {
      sleep 0.1
      continue
    }
    if [[ "$actual_exe" != "$FUSE_HOST_BIN" ]]; then
      reap_owned_host || true
      die "spawned host executable is $actual_exe, expected $FUSE_HOST_BIN"
    fi
    FUSE_HOST_START_TIME="$start_time"
    FUSE_HOST_EXE="$actual_exe"
    break
  done
  [[ -n "$FUSE_HOST_START_TIME" ]] || die "could not capture owned FUSE host identity"
  wait_for_mount_state mounted 100 || die "owned FUSE host did not mount; see $host_log"
  owned_host_matches || die "owned FUSE host identity changed during startup"
}

append_fault_result() {
  local name="$1"
  local test_name="$2"
  local log_path="$3"
  python3 - "$RESULTS_FILE" "$name" "$test_name" "$log_path" <<'PY'
import json
import sys

results, name, test_name, log_path = sys.argv[1:]
entry = {
    "phase": "fault",
    "name": name,
    "workload": {"test": test_name},
    "metrics": {"log": log_path},
    "status": "passed",
}
with open(results, "a", encoding="utf-8") as handle:
    handle.write(json.dumps(entry) + "\n")
PY
}

run_fault_phase() {
  local phase_dir="$RUN_DIR/fault"
  mkdir -p "$phase_dir"
  log "T7.2: verifying injected storage failures and FUSE errno mapping"
  (cd "$REPO_ROOT" && just test-rust-package-focused agentharborfs-core \
    storage_faults_propagate_from_all_write_preparation_paths) \
    >"$phase_dir/core-storage-faults.log" 2>&1
  append_fault_result \
    "t7.2.core_storage_faults" \
    "storage_faults_propagate_from_all_write_preparation_paths" \
    "$phase_dir/core-storage-faults.log"
  (cd "$REPO_ROOT" && just test-rust-package-focused agentharborfs-fuse-host \
    --features fuse storage_and_handle_errors_use_posix_errnos) \
    >"$phase_dir/fuse-errno-propagation.log" 2>&1
  append_fault_result \
    "t7.2.fuse_errno_propagation" \
    "storage_and_handle_errors_use_posix_errnos" \
    "$phase_dir/fuse-errno-propagation.log"
}

run_concurrency_phase() {
  local phase_dir="$RUN_DIR/concurrency"
  local files_per_process=$(((STRESS_MAX_FILES + STRESS_PROCESSES - 1) / STRESS_PROCESSES))
  local index pid failed=0
  mkdir -p "$phase_dir"
  log "T7.1: starting $STRESS_PROCESSES processes with $STRESS_THREADS_PER_PROCESS threads each"
  WORKLOAD_PIDS=()
  for ((index = 0; index < STRESS_PROCESSES; index += 1)); do
    "$STRESS_BIN" run \
      --mount "$MOUNTPOINT" \
      --workdir ".agentharborfs-stress/concurrency/process-$index" \
      --threads "$STRESS_THREADS_PER_PROCESS" \
      --duration-sec "$STRESS_DURATION" \
      --max-files "$files_per_process" \
      --max-file-size-kib "$STRESS_MAX_FILE_SIZE_KIB" \
      --json-output "$phase_dir/report-$index.json" \
      >"$phase_dir/process-$index.log" 2>&1 &
    WORKLOAD_PIDS+=("$!")
  done
  for pid in "${WORKLOAD_PIDS[@]}"; do
    if ! wait "$pid"; then
      failed=1
    fi
  done
  WORKLOAD_PIDS=()
  ((failed == 0)) || die "one or more concurrency processes failed; see $phase_dir"

  python3 - "$phase_dir" "$RESULTS_FILE" "$STRESS_PROCESSES" <<'PY'
import json
import sys
from pathlib import Path

phase_dir = Path(sys.argv[1])
results_path = Path(sys.argv[2])
expected_count = int(sys.argv[3])
reports = [json.loads((phase_dir / f"report-{i}.json").read_text()) for i in range(expected_count)]
required_ops = {"create", "write", "read", "rename", "delete"}
workdirs = set()
totals = {name: 0 for name in required_ops}
total_ops = 0
for index, report in enumerate(reports):
    if report.get("phase") != "concurrency" or report.get("status") != "passed":
        raise SystemExit(f"process {index} did not produce a passed concurrency report")
    if report.get("total_ops", 0) <= 0:
        raise SystemExit(f"process {index} reported no workload progress")
    probe = report.get("probe_operations", {})
    if any(probe.get(name) != 1 for name in required_ops):
        raise SystemExit(f"process {index} did not prove every mandatory I/O operation: {probe}")
    if report.get("fatal_errors"):
        raise SystemExit(f"process {index} reported fatal errors: {report['fatal_errors']}")
    workdir = report.get("integrity", {}).get("workdir")
    if not workdir or workdir in workdirs:
        raise SystemExit(f"process {index} did not use a unique workdir")
    workdirs.add(workdir)
    for name in required_ops:
        totals[name] += int(report["operations"].get(name, 0))
    total_ops += int(report["total_ops"])
if any(value <= 0 for value in totals.values()):
    raise SystemExit(f"aggregate workload missed an operation class: {totals}")
entry = {
    "phase": "concurrency",
    "name": "t7.1.concurrent_processes",
    "workload": {
        "processes": expected_count,
        "threads_per_process": reports[0]["threads"],
        "duration_sec": reports[0]["duration_sec"],
        "max_files_per_process": reports[0]["max_files"],
    },
    "metrics": {
        "operations": totals,
        "total_ops": total_ops,
        "process_reports": [str(phase_dir / f"report-{i}.json") for i in range(expected_count)],
    },
    "status": "passed",
}
with results_path.open("a", encoding="utf-8") as handle:
    handle.write(json.dumps(entry) + "\n")
PY
}

run_resource_scenario() {
  local mode="$1"
  local nofile_limit="$2"
  local max_open="$3"
  local max_write="$4"
  local phase_dir="$RUN_DIR/resource/$mode"
  local report_json="$phase_dir/report.json"
  local command=("$STRESS_BIN" resource
    --mount "$MOUNTPOINT"
    --workdir ".agentharborfs-stress/resource/$mode"
    --mode "$mode"
    --max-open-files "$max_open"
    --max-write-bytes "$max_write"
    --json-output "$report_json")
  mkdir -p "$phase_dir"
  log "T7.3: running $mode with RLIMIT_NOFILE=$nofile_limit"
  bash -c 'ulimit -n "$1" && shift && exec "$@"' bash "$nofile_limit" "${command[@]}" \
    >"$phase_dir/workload.log" 2>&1
  python3 - \
    "$report_json" "$RESULTS_FILE" "$mode" "$FS_HANDLE_LIMIT" \
    "$PROCESS_NOFILE_LIMIT" <<'PY'
import errno
import json
import sys
from pathlib import Path

report_path, results_path, expected_mode, fs_limit, process_limit = sys.argv[1:]
report = json.loads(Path(report_path).read_text())
if report.get("phase") != "resource" or report.get("scenario") != expected_mode:
    raise SystemExit(f"unexpected resource report identity: {report.get('phase')} {report.get('scenario')}")
if report.get("status") != "passed":
    raise SystemExit(f"resource scenario {expected_mode} did not pass: {report}")
expected_errno = errno.ENOSPC if expected_mode == "memory_capacity" else errno.EMFILE
if report.get("failure_errno") != expected_errno:
    raise SystemExit(
        f"resource scenario {expected_mode} returned {report.get('failure_errno')}, expected {expected_errno}"
    )
if report.get("fd_count_after", 0) > report.get("fd_count_before", 0) + 2:
    raise SystemExit(f"resource scenario {expected_mode} leaked descriptors")
if expected_mode == "process_fd_exhaust":
    if not 0 < report["opened_files"] < int(process_limit):
        raise SystemExit("process descriptor scenario was not bounded by its RLIMIT")
elif expected_mode == "fs_handle_limit":
    if not 0 < report["opened_files"] <= int(fs_limit):
        raise SystemExit("filesystem handle scenario exceeded its configured AgentHarborFS limit")
    if report["nofile_soft_limit"] < report["max_open_files"] + 128:
        raise SystemExit("client RLIMIT masked AgentHarborFS handle exhaustion")
else:
    if not 0 < report["bytes_written"] < report["max_write_bytes"]:
        raise SystemExit("memory capacity scenario did not make bounded write progress")
entry = {
    "phase": "resource",
    "name": f"t7.3.{expected_mode}",
    "workload": {
        "max_open_files": report["max_open_files"],
        "max_write_bytes": report["max_write_bytes"],
        "nofile_soft_limit": report["nofile_soft_limit"],
    },
    "metrics": {
        "opened_files": report["opened_files"],
        "bytes_written": report["bytes_written"],
        "failure_errno": report["failure_errno"],
        "failure_label": report["failure_label"],
        "cleanup_ms": report["cleanup_ms"],
        "fd_count_before": report["fd_count_before"],
        "fd_count_peak": report["fd_count_peak"],
        "fd_count_after": report["fd_count_after"],
        "report": report_path,
    },
    "status": "passed",
}
with Path(results_path).open("a", encoding="utf-8") as handle:
    handle.write(json.dumps(entry) + "\n")
PY
}

run_resource_phase() {
  local current_limit fs_nofile_limit
  current_limit="$(ulimit -Sn)"
  if [[ "$current_limit" == "unlimited" ]]; then
    fs_nofile_limit=$((FS_OPEN_ATTEMPTS + 256))
  else
    fs_nofile_limit="$current_limit"
  fi
  ((fs_nofile_limit >= FS_OPEN_ATTEMPTS + 128)) ||
    die "RLIMIT_NOFILE $fs_nofile_limit is too small to prove AgentHarborFS handle exhaustion"
  run_resource_scenario process_fd_exhaust "$PROCESS_NOFILE_LIMIT" "$PROCESS_OPEN_ATTEMPTS" 1
  run_resource_scenario fs_handle_limit "$fs_nofile_limit" "$FS_OPEN_ATTEMPTS" 1

  stop_owned_host
  wait_for_mount_state unmounted 100 || die "HostFs mount did not auto-unmount during memory-phase transition"
  start_owned_host "$MEMORY_CONFIG"
  run_resource_scenario memory_capacity "$fs_nofile_limit" 1 "$MEMORY_WRITE_ATTEMPTS"
  stop_owned_host
  wait_for_mount_state unmounted 100 || die "in-memory mount did not auto-unmount after capacity test"
  start_owned_host "$FUSE_CONFIG"
}

run_crash_phase() {
  local phase_dir="$RUN_DIR/crash"
  local pre_json="$phase_dir/pre-crash.json"
  local post_json="$phase_dir/post-crash.json"
  local probe_json="$phase_dir/post-restart-probe.json"
  local killed_pid="$FUSE_HOST_PID"
  local killed_start="$FUSE_HOST_START_TIME"
  local killed_exe="$FUSE_HOST_EXE"
  local host_status=0
  mkdir -p "$phase_dir"
  log "T7.4: killing the exact owned host pid $killed_pid and checking restart invariants"
  "$STRESS_BIN" crash \
    --mount "$MOUNTPOINT" \
    --workdir ".agentharborfs-stress/crash" \
    --files "$CRASH_FILES" \
    --file-size-kib "$CRASH_FILE_SIZE_KIB" \
    --seed "$CRASH_SEED" \
    --host-pid "$killed_pid" \
    --host-start-time "$killed_start" \
    --host-exe "$killed_exe" \
    --kill-signal 9 \
    --json-output "$pre_json" \
    >"$phase_dir/crash.log" 2>&1

  if reap_owned_host; then
    die "crash target exited successfully after SIGKILL instead of reporting a signal exit"
  else
    host_status=$?
  fi
  [[ "$host_status" == "137" ]] || die "owned host exited with status $host_status, expected 137"
  wait_for_mount_state unmounted 100 || die "killed host did not auto-unmount its owned mount"

  start_owned_host "$FUSE_CONFIG"
  if [[ -d "$MOUNTPOINT/.agentharborfs-stress/crash" ]]; then
    "$STRESS_BIN" fingerprint --path "$MOUNTPOINT/.agentharborfs-stress/crash" >"$post_json"
  else
    python3 - "$post_json" <<'PY'
import json
import sys
from pathlib import Path

Path(sys.argv[1]).write_text(
    json.dumps({"missing": True, "digest": None, "file_count": 0, "directory_count": 0}, indent=2) + "\n",
    encoding="utf-8",
)
PY
  fi
  "$STRESS_BIN" run \
    --mount "$MOUNTPOINT" \
    --workdir ".agentharborfs-stress/post-crash-probe" \
    --threads 2 \
    --duration-sec 2 \
    --max-files 32 \
    --max-file-size-kib 64 \
    --json-output "$probe_json" \
    >"$phase_dir/post-restart-probe.log" 2>&1

  python3 - "$pre_json" "$post_json" "$probe_json" "$RESULTS_FILE" <<'PY'
import json
import sys
from pathlib import Path

pre_path, post_path, probe_path, results_path = map(Path, sys.argv[1:])
pre = json.loads(pre_path.read_text())
post = json.loads(post_path.read_text())
probe = json.loads(probe_path.read_text())
if pre.get("phase") != "crash" or pre.get("status") != "passed":
    raise SystemExit("crash runner did not produce a passed preparation report")
if pre.get("killed_pid_start_time") is None or not pre.get("killed_exe"):
    raise SystemExit("crash runner did not retain exact killed-process identity")
before = pre["fingerprint"]
if post.get("digest") == before.get("digest") and post.get("file_count") == before.get("file_count"):
    recovery = "preserved"
elif post.get("file_count") == 0 and (post.get("missing") or post.get("directory_count") == 0):
    # AgentHarborFS currently keeps namespace metadata in memory even with HostFs
    # content storage. A complete reset is permitted by T7.4; partial or
    # content-altered recovery is not.
    recovery = "clean_state_reset"
else:
    raise SystemExit(f"crash recovery exposed partial or altered state: before={before} after={post}")
required_ops = {"create", "write", "read", "rename", "delete"}
if probe.get("status") != "passed" or probe.get("total_ops", 0) <= 0:
    raise SystemExit("post-restart invariant probe did not make successful progress")
if any(probe.get("probe_operations", {}).get(name) != 1 for name in required_ops):
    raise SystemExit("post-restart probe did not prove every mandatory I/O operation")
entry = {
    "phase": "crash",
    "name": "t7.4.kill_owned_host",
    "workload": {
        "files_created": pre["files_created"],
        "file_size_kib": pre["file_size_kib"],
        "seed": pre["seed"],
    },
    "metrics": {
        "killed_pid": pre["killed_pid"],
        "killed_pid_start_time": pre["killed_pid_start_time"],
        "killed_exe": pre["killed_exe"],
        "kill_signal": pre["kill_signal"],
        "pre_fingerprint": before,
        "post_fingerprint": post,
        "recovery": recovery,
        "post_restart_total_ops": probe["total_ops"],
        "reports": [str(pre_path), str(post_path), str(probe_path)],
    },
    "status": "passed",
}
with results_path.open("a", encoding="utf-8") as handle:
    handle.write(json.dumps(entry) + "\n")
PY
}

summarize_results() {
  python3 - "$RESULTS_FILE" "$SUMMARY_FILE" <<'PY'
import json
import sys
from collections import Counter
from pathlib import Path

results_path = Path(sys.argv[1])
summary_path = Path(sys.argv[2])
entries = [json.loads(line) for line in results_path.read_text().splitlines() if line.strip()]
expected = {
    "t7.1.concurrent_processes",
    "t7.2.core_storage_faults",
    "t7.2.fuse_errno_propagation",
    "t7.3.process_fd_exhaust",
    "t7.3.fs_handle_limit",
    "t7.3.memory_capacity",
    "t7.4.kill_owned_host",
}
counts = Counter(entry.get("name") for entry in entries)
actual = set(counts)
errors = []
if actual != expected:
    errors.append(f"missing={sorted(expected - actual)} unexpected={sorted(actual - expected)}")
duplicates = sorted(name for name, count in counts.items() if count != 1)
if duplicates:
    errors.append(f"duplicate entries={duplicates}")
failed = sorted(entry.get("name") for entry in entries if entry.get("status") != "passed")
if failed:
    errors.append(f"non-passing entries={failed}")
summary = {
    "status": "failed" if errors else "passed",
    "errors": errors,
    "results_file": str(results_path),
    "entries": entries,
}
summary_path.write_text(json.dumps(summary, indent=2) + "\n", encoding="utf-8")
if errors:
    raise SystemExit("; ".join(errors))
PY
}

log "Running isolated F7 stress harness; retained logs: $RUN_DIR"
validate_configuration
build_binaries
run_fault_phase
write_configs
start_owned_host "$FUSE_CONFIG"
run_concurrency_phase
run_resource_phase
run_crash_phase
summarize_results
stop_owned_host
wait_for_mount_state unmounted 100 || die "final owned mount did not auto-unmount"
log "F7 stress harness passed. Results: $SUMMARY_FILE"
echo "Stress logs available at: $RUN_DIR"
