#!/usr/bin/env bash
# Copyright 2025 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd "$SCRIPT_DIR/.." && pwd)"
LOG_ROOT="$REPO_ROOT/logs"
TS="$(date +%Y%m%d-%H%M%S)"
RUN_DIR="$LOG_ROOT/fuse-performance-$TS"
RESULTS_FILE="$RUN_DIR/results.jsonl"
SUMMARY_FILE="$RUN_DIR/summary.json"
DEFAULT_MOUNTPOINT="/tmp/agentfs-perf-$TS"
MOUNTPOINT="${1:-$DEFAULT_MOUNTPOINT}"
BASELINE_DIR="$RUN_DIR/baseline"
SKIP_FUSE_BUILD="${SKIP_FUSE_BUILD:-}"
SKIP_THRESHOLD_CHECK="${SKIP_THRESHOLD_CHECK:-}"
NOFILE_LIMIT="${PERF_NOFILE_LIMIT:-8192}"
TIME_BIN="$(command -v time || command -v /usr/bin/time || true)"
AGENTFS_WORKDIR="$MOUNTPOINT/perf"
FUSE_CONFIG="$RUN_DIR/fuse-config.json"
BACKSTORE_DIR="$RUN_DIR/backstore"
USER_ID="$(id -u)"
GROUP_ID="$(id -g)"
FUSE_BUILD_PROFILE="${FUSE_BUILD_PROFILE:-debug}"
CONTROL_CLI_BIN="${AGENTFS_CONTROL_CLI_BIN:-$REPO_ROOT/target/$FUSE_BUILD_PROFILE/agentfs-control-cli}"
FUSE_HOST_BIN="${AGENTFS_FUSE_HOST_BIN:-$REPO_ROOT/target/$FUSE_BUILD_PROFILE/agentfs-fuse-host}"
PERF_TASKSET_CPUS="${PERF_TASKSET_CPUS:-}"
PERF_CLIENT_TASKSET_CPUS="${PERF_CLIENT_TASKSET_CPUS:-$PERF_TASKSET_CPUS}"
PERF_HOST_TASKSET_CPUS="${PERF_HOST_TASKSET_CPUS:-$PERF_TASKSET_CPUS}"
SEQ_BLOCK_SIZE_BYTES=${SEQ_BLOCK_SIZE_BYTES:-$((4 * 1024 * 1024))}
SEQ_TOTAL_BYTES=${SEQ_TOTAL_BYTES:-$((8 * 1024 * 1024 * 1024))}
PERF_REPETITIONS=${PERF_REPETITIONS:-3}
METADATA_ENTRIES=${METADATA_ENTRIES:-20000}
CONCURRENT_JOBS=${CONCURRENT_JOBS:-4}
CONCURRENT_FILE_MB=${CONCURRENT_FILE_MB:-1024}
CONCURRENT_BLOCK_SIZE_BYTES=${CONCURRENT_BLOCK_SIZE_BYTES:-$SEQ_BLOCK_SIZE_BYTES}
MIN_SEQ_WRITE_RATIO=${MIN_SEQ_WRITE_RATIO:-0.75}
MIN_SEQ_READ_RATIO=${MIN_SEQ_READ_RATIO:-0.75}
MIN_METADATA_RATIO=${MIN_METADATA_RATIO:-0.35}
MIN_CONCURRENT_RATIO=${MIN_CONCURRENT_RATIO:-0.5}

# The perf harness benefits from a modest positive dentry/attr TTL, but very
# large TTLs skew the metadata phase on this runner by giving the later label a
# disproportionate warm-cache advantage. Keep the default TTL short enough to
# preserve a stable metadata comparison while still avoiding gratuitous
# round-trips on repeated parent lookups.
CACHE_ATTR_TTL_MS=${CACHE_ATTR_TTL_MS:-2000}
CACHE_ENTRY_TTL_MS=${CACHE_ENTRY_TTL_MS:-2000}
# Metadata-heavy create workloads touch mostly-unique names, so negative dentry caching
# adds little reuse but still incurs bookkeeping overhead. Default to no negative caching.
CACHE_NEGATIVE_TTL_MS=${CACHE_NEGATIVE_TTL_MS:-0}

passthrough_enabled=false
if [[ "${AGENTFS_FUSE_PASSTHROUGH:-}" == "1" ]] || [[ "${AGENTFS_FUSE_PASSTHROUGH:-}" == "true" ]] || [[ "${AGENTFS_FUSE_PASSTHROUGH:-}" == "TRUE" ]]; then
  passthrough_enabled=true
fi

if [[ -n "${AGENTFS_FUSE_WRITEBACK_CACHE:-}" ]]; then
  FUSE_WRITEBACK_CACHE="$AGENTFS_FUSE_WRITEBACK_CACHE"
elif [[ "$passthrough_enabled" == "true" ]]; then
  FUSE_WRITEBACK_CACHE="0"
else
  FUSE_WRITEBACK_CACHE="1"
fi
if [[ -n "${AGENTFS_FUSE_PASSTHROUGH_CREATE:-}" ]]; then
  FUSE_PASSTHROUGH_CREATE="$AGENTFS_FUSE_PASSTHROUGH_CREATE"
elif [[ "$passthrough_enabled" == "true" ]]; then
  # Existing-file opens already cover the high-throughput passthrough wins. Keep
  # create replies on the normal path by default because create-time passthrough
  # regresses the tiny create+write metadata workload.
  FUSE_PASSTHROUGH_CREATE="0"
else
  FUSE_PASSTHROUGH_CREATE="0"
fi
FUSE_PASSTHROUGH_WRITABLE="${AGENTFS_FUSE_PASSTHROUGH_WRITABLE:-1}"
FUSE_MAX_WRITE="${AGENTFS_FUSE_MAX_WRITE:-$((16 * 1024 * 1024))}"
FUSE_MAX_BACKGROUND="${AGENTFS_FUSE_MAX_BACKGROUND:-512}"
mkdir -p "$RUN_DIR" "$BASELINE_DIR" "$BACKSTORE_DIR"

log() {
  echo "[$(date +%H:%M:%S)] $*" | tee -a "$RUN_DIR/performance.log"
}

wait_for_mount_state() {
  local mount_path="$1"
  local expect="$2"
  local max_attempts="${PERF_MOUNT_WAIT_ATTEMPTS:-100}"
  local attempt=0
  while ((attempt < max_attempts)); do
    if mountpoint -q "$mount_path" 2>/dev/null; then
      if [[ "$expect" == "mounted" ]]; then
        return 0
      fi
    else
      if [[ "$expect" == "unmounted" ]]; then
        return 0
      fi
    fi
    sleep 0.1
    ((attempt += 1))
  done
  log "Timed out waiting for $mount_path to become $expect"
  return 1
}

if ! ulimit -n "$NOFILE_LIMIT" 2>/dev/null; then
  log "Warning: unable to raise RLIMIT_NOFILE to $NOFILE_LIMIT; continuing with $(ulimit -n)"
fi

drop_caches() {
  local reason="$1"
  if [[ "${SKIP_DROP_CACHES:-}" == "1" ]]; then
    if [[ -z "$SKIP_THRESHOLD_CHECK" ]]; then
      log "SKIP_DROP_CACHES=1 is incompatible with enforced threshold checks (${reason})"
      log "Set SKIP_THRESHOLD_CHECK=1 for exploratory runs without cache drops"
      exit 1
    fi
    log "Skipping cache drop (${reason})"
    return
  fi
  if ! command -v sudo >/dev/null 2>&1; then
    if [[ -z "$SKIP_THRESHOLD_CHECK" ]]; then
      log "sudo unavailable; cannot drop caches (${reason})"
      log "Aborting because threshold checks are enabled and cold-cache read tests are required"
      exit 1
    fi
    log "sudo unavailable; cannot drop caches (${reason}); continuing exploratory run"
    return
  fi
  if ! sudo -n true >/dev/null 2>&1; then
    if [[ -z "$SKIP_THRESHOLD_CHECK" ]]; then
      log "sudo requires interactive auth; cannot drop caches (${reason})"
      log "Aborting because threshold checks are enabled and cold-cache read tests are required"
      exit 1
    fi
    log "sudo requires interactive auth; skipping cache drop (${reason})"
    return
  fi
  if sudo -n sh -c 'sync' >>"$RUN_DIR/performance.log" 2>&1 &&
    echo 3 | sudo -n tee /proc/sys/vm/drop_caches >/dev/null; then
    log "Dropped host page cache (${reason})"
  else
    if [[ -z "$SKIP_THRESHOLD_CHECK" ]]; then
      log "Failed to drop host page cache (${reason})"
      log "Aborting because threshold checks are enabled and cold-cache read tests are required"
      exit 1
    fi
    log "Failed to drop host page cache (${reason}); continuing exploratory run"
  fi
}

if [[ -z "$TIME_BIN" ]]; then
  log "Required 'time' binary not found in PATH"
  exit 1
fi

if [[ (-n "$PERF_TASKSET_CPUS" || -n "$PERF_CLIENT_TASKSET_CPUS" || -n "$PERF_HOST_TASKSET_CPUS") ]] && ! command -v taskset >/dev/null 2>&1; then
  log "taskset CPU affinity is configured but taskset is unavailable"
  exit 1
fi

force_remove_dir() {
  local target="$1"
  if [[ -z "$target" ]]; then
    return
  fi
  if ! rm -rf "$target" 2>/dev/null; then
    sudo rm -rf "$target" 2>/dev/null || true
  fi
}

cleanup() {
  if mountpoint -q "$MOUNTPOINT" 2>/dev/null; then
    log "Unmounting $MOUNTPOINT"
    (cd "$REPO_ROOT" && just umount-fuse "$MOUNTPOINT") >>"$RUN_DIR/performance.log" 2>&1 || true
  fi
  force_remove_dir "$MOUNTPOINT"
  force_remove_dir "$BASELINE_DIR"
  force_remove_dir "$BACKSTORE_DIR"
}
trap cleanup EXIT

build_fuse_host() {
  if [[ -z "$SKIP_FUSE_BUILD" ]]; then
    log "Building agentfs-fuse-host (performance suite)"
    (cd "$REPO_ROOT" && just build-fuse-host) >>"$RUN_DIR/performance.log" 2>&1
  else
    log "SKIP_FUSE_BUILD set; skipping build"
  fi
}

build_control_cli() {
  if [[ -x "$CONTROL_CLI_BIN" ]]; then
    return
  fi
  if [[ -n "$SKIP_FUSE_BUILD" ]]; then
    log "agentfs-control-cli missing at $CONTROL_CLI_BIN and SKIP_FUSE_BUILD set; aborting"
    exit 1
  fi
  log "Building agentfs-control-cli ($FUSE_BUILD_PROFILE)"
  if [[ "$FUSE_BUILD_PROFILE" == "release" ]]; then
    (cd "$REPO_ROOT" && cargo build --release --package agentfs-control-cli --bin agentfs-control-cli) >>"$RUN_DIR/performance.log" 2>&1
  else
    (cd "$REPO_ROOT" && cargo build --package agentfs-control-cli --bin agentfs-control-cli) >>"$RUN_DIR/performance.log" 2>&1
  fi
}

run_order_for_rep() {
  local rep="$1"
  if ((rep % 2 == 1)); then
    echo "agentfs baseline"
  else
    echo "baseline agentfs"
  fi
}

create_branch_for_clean_reads() {
  local rep="${1:-1}"
  log "Creating AgentFS snapshot/branch for clean shared read test"

  local control_cmd=("$CONTROL_CLI_BIN" --mount "$MOUNTPOINT")
  if [[ "${AGENTFS_FUSE_RUN_AS_ROOT:-0}" == "1" ]]; then
    control_cmd=(sudo -n "${control_cmd[@]}")
  fi

  local snapshot_out snapshot_id
  snapshot_out="$("${control_cmd[@]}" snapshot-create --name "perf-snapshot-$$-r${rep}")"
  snapshot_id="$(echo "$snapshot_out" | sed -E 's/^SNAPSHOT_ID=([^[:space:]]+).*$/\1/' | head -n1)"
  if [[ -z "$snapshot_id" ]]; then
    log "Failed to parse snapshot id from: $snapshot_out"
    exit 1
  fi
  log "Snapshot id: $snapshot_id"

  local branch_out branch_id
  branch_out="$("${control_cmd[@]}" branch-create --snapshot "$snapshot_id" --name "perf-branch-$$-r${rep}")"
  branch_id="$(echo "$branch_out" | sed -E 's/^BRANCH_ID=([^[:space:]]+).*$/\1/' | head -n1)"
  if [[ -z "$branch_id" ]]; then
    log "Failed to parse branch id from: $branch_out"
    exit 1
  fi
  log "Branch id: $branch_id"

  AGENTFS_PERF_CLEAN_BRANCH_ID="$branch_id"
  export AGENTFS_PERF_CLEAN_BRANCH_ID
}

mount_agentfs() {
  force_remove_dir "$MOUNTPOINT"
  mkdir -p "$MOUNTPOINT"
  local writeback_cache_json=false
  if [[ "$FUSE_WRITEBACK_CACHE" == "1" ]] || [[ "$FUSE_WRITEBACK_CACHE" == "true" ]] || [[ "$FUSE_WRITEBACK_CACHE" == "TRUE" ]]; then
    writeback_cache_json=true
  fi
  cat >"$FUSE_CONFIG" <<JSON
{
  "case_sensitivity": "Sensitive",
  "memory": {
    "max_bytes_in_memory": 268435456,
    "spill_directory": null
  },
  "limits": {
    "max_open_handles": 4096,
    "max_branches": 64,
    "max_snapshots": 128
  },
  "cache": {
    "attr_ttl_ms": $CACHE_ATTR_TTL_MS,
    "entry_ttl_ms": $CACHE_ENTRY_TTL_MS,
    "negative_ttl_ms": $CACHE_NEGATIVE_TTL_MS,
    "enable_readdir_plus": true,
    "auto_cache": true,
    "writeback_cache": $writeback_cache_json
  },
  "enable_xattrs": true,
  "enable_ads": false,
  "track_events": false,
  "security": {
    "enforce_posix_permissions": true,
    "default_uid": $USER_ID,
    "default_gid": $GROUP_ID,
    "enable_windows_acl_compat": false,
    "root_bypass_permissions": true
  },
  "backstore": {
    "HostFs": {
      "root": "$BACKSTORE_DIR",
      "prefer_native_snapshots": false
    }
  },
  "overlay": {
    "enabled": false,
    "lower_root": null,
    "copyup_mode": "Lazy"
  },
  "interpose": {
    "enabled": false,
    "max_copy_bytes": 1048576,
    "require_reflink": false,
    "allow_windows_reparse": false
  }
}
JSON
  log "Mounting AgentFS at $MOUNTPOINT"
  local run_as_root="0"
  if [[ "${AGENTFS_FUSE_PASSTHROUGH:-}" == "1" ]] || [[ "${AGENTFS_FUSE_PASSTHROUGH:-}" == "true" ]] || [[ "${AGENTFS_FUSE_PASSTHROUGH:-}" == "TRUE" ]]; then
    run_as_root="1"
  fi
  (cd "$REPO_ROOT" && AGENTFS_FUSE_CONFIG="$FUSE_CONFIG" AGENTFS_FUSE_ALLOW_OTHER=1 AGENTFS_FUSE_HOST_BIN="$FUSE_HOST_BIN" AGENTFS_FUSE_TASKSET_CPUS="$PERF_HOST_TASKSET_CPUS" AGENTFS_FUSE_WRITEBACK_CACHE="$FUSE_WRITEBACK_CACHE" AGENTFS_FUSE_PASSTHROUGH_CREATE="$FUSE_PASSTHROUGH_CREATE" AGENTFS_FUSE_PASSTHROUGH_WRITABLE="$FUSE_PASSTHROUGH_WRITABLE" AGENTFS_FUSE_MAX_WRITE="$FUSE_MAX_WRITE" AGENTFS_FUSE_MAX_BACKGROUND="$FUSE_MAX_BACKGROUND" AGENTFS_FUSE_RUN_AS_ROOT="$run_as_root" AGENTFS_FUSE_LOG_FILE="$RUN_DIR/agentfs-fuse-host.log" just mount-fuse "$MOUNTPOINT") >>"$RUN_DIR/performance.log" 2>&1
  if ! wait_for_mount_state "$MOUNTPOINT" "mounted"; then
    log "Failed to verify mount at $MOUNTPOINT; aborting performance run."
    exit 1
  fi
  export AGENTFS_FUSE_RUN_AS_ROOT="$run_as_root"
}

prepare_agentfs_workspace() {
  log "Preparing AgentFS workspace $AGENTFS_WORKDIR"
  sleep 1
  if ! mkdir -p "$AGENTFS_WORKDIR" 2>/dev/null; then
    sudo mkdir -p "$AGENTFS_WORKDIR"
  fi
  if ! chown "$(id -u)":"$(id -g)" "$AGENTFS_WORKDIR" 2>/dev/null; then
    sudo chown "$(id -u)":"$(id -g)" "$AGENTFS_WORKDIR"
  fi
}

run_time_dd() {
  local label="$1"
  local test="$2"
  local cmd="$3"
  local bytes="$4"
  local rep="${5:-1}"
  local suffix=""
  if [[ "$PERF_REPETITIONS" -gt 1 ]]; then
    suffix="_rep${rep}"
  fi
  local output="$RUN_DIR/${label}_${test}${suffix}.time"
  local stdout_log="$RUN_DIR/${label}_${test}${suffix}.log"
  if [[ -n "$PERF_CLIENT_TASKSET_CPUS" ]]; then
    "$TIME_BIN" --verbose taskset -c "$PERF_CLIENT_TASKSET_CPUS" bash -c "$cmd" >>"$stdout_log" 2>"$output"
  else
    "$TIME_BIN" --verbose bash -c "$cmd" >>"$stdout_log" 2>"$output"
  fi
  python3 - "$output" "$bytes" "$label" "$test" "$RESULTS_FILE" "$rep" <<'PY'
import json
import sys
from pathlib import Path

log_path = Path(sys.argv[1])
bytes_total = int(sys.argv[2])
label = sys.argv[3]
test = sys.argv[4]
results_path = Path(sys.argv[5])
rep = int(sys.argv[6])
fields = {}
for line in log_path.read_text().splitlines():
    line = line.strip()
    if line.startswith("User time (seconds):"):
        fields["user_sec"] = float(line.split(":", 1)[1])
    elif line.startswith("System time (seconds):"):
        fields["sys_sec"] = float(line.split(":", 1)[1])
    elif line.startswith("Percent of CPU this job got:"):
        fields["cpu_percent"] = float(line.split(":", 1)[1].strip().rstrip("%"))
    elif line.startswith("Elapsed (wall clock) time"):
        if ": " in line:
            value = line.split(": ", 1)[1].strip()
        else:
            value = line.rsplit(":", 1)[1].strip()
        parts = value.split(":")
        if len(parts) == 3:
            h, m, s = parts
        elif len(parts) == 2:
            h = 0
            m, s = parts
        else:
            h = 0
            m = 0
            s = parts[0]
        elapsed = float(h) * 3600 + float(m) * 60 + float(s)
        fields["elapsed_sec"] = elapsed
    elif line.startswith("Maximum resident set size (kbytes):"):
        fields["max_rss_kb"] = int(line.split(":", 1)[1])
if "elapsed_sec" not in fields or fields["elapsed_sec"] == 0:
    fields["elapsed_sec"] = None
throughput_mb_s = None
if fields.get("elapsed_sec"):
    throughput_mb_s = bytes_total / fields["elapsed_sec"] / (1024 * 1024)
result = {
    "label": label,
    "test": test,
    "bytes": bytes_total,
    "elapsed_sec": fields.get("elapsed_sec"),
    "user_sec": fields.get("user_sec"),
    "sys_sec": fields.get("sys_sec"),
    "cpu_percent": fields.get("cpu_percent"),
    "max_rss_kb": fields.get("max_rss_kb"),
    "throughput_mb_s": throughput_mb_s,
    "rep": rep,
}
with results_path.open("a") as fh:
    fh.write(json.dumps(result) + "\n")
PY
}

run_metadata_rep() {
  local label="$1"
  local target_dir="$2"
  local entries="$3"
  local rep="$4"
  if [[ -n "$PERF_CLIENT_TASKSET_CPUS" ]]; then
    taskset -c "$PERF_CLIENT_TASKSET_CPUS" python3 - "$label" "$target_dir" "$entries" "$RESULTS_FILE" "$rep" <<'PY'
import json
import os
import sys
import time

label = sys.argv[1]
target_dir = sys.argv[2]
entries = int(sys.argv[3])
results_path = sys.argv[4]
rep = int(sys.argv[5])

os.makedirs(target_dir, exist_ok=True)
start = time.perf_counter()
for i in range(entries):
    sub = os.path.join(target_dir, f"dir_{i}")
    os.makedirs(sub, exist_ok=True)
    with open(os.path.join(sub, "file.txt"), "w") as handle:
        handle.write("metadata-test\n")
elapsed = time.perf_counter() - start
ops = entries * 2  # mkdir + file write
ops_per_sec = ops / elapsed if elapsed else None
result = {
    "label": label,
    "test": "metadata",
    "entries": entries,
    "elapsed_sec": elapsed,
    "ops_per_sec": ops_per_sec,
    "rep": rep,
}
with open(results_path, "a") as fh:
    fh.write(json.dumps(result) + "\n")
PY
  else
    python3 - "$label" "$target_dir" "$entries" "$RESULTS_FILE" "$rep" <<'PY'
import json
import os
import sys
import time

label = sys.argv[1]
target_dir = sys.argv[2]
entries = int(sys.argv[3])
results_path = sys.argv[4]
rep = int(sys.argv[5])

os.makedirs(target_dir, exist_ok=True)
start = time.perf_counter()
for i in range(entries):
    sub = os.path.join(target_dir, f"dir_{i}")
    os.makedirs(sub, exist_ok=True)
    with open(os.path.join(sub, "file.txt"), "w") as handle:
        handle.write("metadata-test\n")
elapsed = time.perf_counter() - start
ops = entries * 2  # mkdir + file write
ops_per_sec = ops / elapsed if elapsed else None
result = {
    "label": label,
    "test": "metadata",
    "entries": entries,
    "elapsed_sec": elapsed,
    "ops_per_sec": ops_per_sec,
    "rep": rep,
}
with open(results_path, "a") as fh:
    fh.write(json.dumps(result) + "\n")
PY
  fi
  rm -rf "$target_dir"
}

run_concurrent_writes_rep() {
  local label="$1"
  local target_path="$2"
  local jobs="$3"
  local file_mb="$4"
  local rep="$5"
  local file_bytes=$((file_mb * 1024 * 1024))
  local bytes=$((jobs * file_bytes))
  local block_bytes=$CONCURRENT_BLOCK_SIZE_BYTES
  if ((file_bytes % block_bytes != 0)); then
    log "Concurrent file size $file_bytes is not divisible by block size $block_bytes"
    exit 1
  fi
  local block_count=$((file_bytes / block_bytes))
  for i in $(seq 1 "$jobs"); do
    rm -f "$target_path/concurrent_$i.bin"
    : >"$target_path/concurrent_$i.bin"
  done
  local suffix=""
  if [[ "$PERF_REPETITIONS" -gt 1 ]]; then
    suffix="_rep${rep}"
  fi
  local logfile="$RUN_DIR/${label}_concurrent${suffix}.time"
  local stdout_log="$RUN_DIR/${label}_concurrent${suffix}.log"
  if [[ -n "$PERF_CLIENT_TASKSET_CPUS" ]]; then
    "$TIME_BIN" --verbose taskset -c "$PERF_CLIENT_TASKSET_CPUS" bash -c '
			set -euo pipefail
			TARGET="$1"
			JOBS=$2
				BLOCK_BYTES=$3
				BLOCK_COUNT=$4
				for i in $(seq 1 "$JOBS"); do
				  dd if=/dev/zero "of=$TARGET/concurrent_$i.bin" bs="$BLOCK_BYTES" "count=$BLOCK_COUNT" status=none conv=notrunc &
				  PIDS[$i]=$!
				done
				exit_code=0
			for pid in "${PIDS[@]}"; do
		  if ! wait "$pid"; then
		    exit_code=1
		  fi
		done
		exit "$exit_code"
			' bash "$target_path" "$jobs" "$block_bytes" "$block_count" >>"$stdout_log" 2>"$logfile"
  else
	    "$TIME_BIN" --verbose bash -c '
				set -euo pipefail
				TARGET="$1"
				JOBS=$2
				BLOCK_BYTES=$3
				BLOCK_COUNT=$4
				for i in $(seq 1 "$JOBS"); do
				  dd if=/dev/zero "of=$TARGET/concurrent_$i.bin" bs="$BLOCK_BYTES" "count=$BLOCK_COUNT" status=none conv=notrunc &
				  PIDS[$i]=$!
				done
				exit_code=0
			for pid in "${PIDS[@]}"; do
		  if ! wait "$pid"; then
		    exit_code=1
		  fi
		done
		exit "$exit_code"
			' bash "$target_path" "$jobs" "$block_bytes" "$block_count" >>"$stdout_log" 2>"$logfile"
  fi
  python3 - "$logfile" "$bytes" "$label" "$RESULTS_FILE" "$rep" <<'PY'
import json
import sys
from pathlib import Path

log_path = Path(sys.argv[1])
bytes_total = int(sys.argv[2])
label = sys.argv[3]
results_path = Path(sys.argv[4])
rep = int(sys.argv[5])
fields = {}
for line in log_path.read_text().splitlines():
    line = line.strip()
    if line.startswith("Percent of CPU this job got:"):
        fields["cpu_percent"] = float(line.split(":", 1)[1].strip().rstrip("%"))
    elif line.startswith("Elapsed (wall clock) time"):
        if ": " in line:
            value = line.split(": ", 1)[1].strip()
        else:
            value = line.rsplit(":", 1)[1].strip()
        parts = value.split(":")
        if len(parts) == 3:
            h, m, s = parts
        elif len(parts) == 2:
            h = 0
            m, s = parts
        else:
            h = 0
            m = 0
            s = parts[0]
        fields["elapsed_sec"] = float(h) * 3600 + float(m) * 60 + float(s)
result = {
    "label": label,
    "test": "concurrent_write",
    "bytes": bytes_total,
    "elapsed_sec": fields.get("elapsed_sec"),
    "throughput_mb_s": bytes_total / fields["elapsed_sec"] / (1024 * 1024) if fields.get("elapsed_sec") else None,
    "cpu_percent": fields.get("cpu_percent"),
    "rep": rep,
}
with results_path.open("a") as fh:
    fh.write(json.dumps(result) + "\n")
PY
  rm -f "$target_path"/concurrent_*.bin
}

run_throughput_rep() {
  local label="$1"
  local path="$2"
  local rep="$3"
  local test_file="$path/throughput.bin"
  local write_bytes=$SEQ_TOTAL_BYTES
  local block_bytes=$SEQ_BLOCK_SIZE_BYTES
  local count=$((write_bytes / block_bytes))
  mkdir -p "$path"
  rm -f "$test_file"
  : >"$test_file"
  run_time_dd "$label" "seq_write" "dd if=/dev/zero of=$test_file bs=${block_bytes} count=$count status=none conv=notrunc,fdatasync" "$write_bytes" "$rep"
  if [[ "$label" == "agentfs" ]]; then
    create_branch_for_clean_reads "$rep"
  fi
  drop_caches "$label seq_read (rep=$rep)"
  if [[ "$label" == "agentfs" ]]; then
    local pid_expr='$$'
    local bind_cmd="\"$CONTROL_CLI_BIN\" --mount \"$MOUNTPOINT\" branch-bind --branch \"$AGENTFS_PERF_CLEAN_BRANCH_ID\" --pid $pid_expr"
    if [[ "${AGENTFS_FUSE_RUN_AS_ROOT:-0}" == "1" ]]; then
      bind_cmd="sudo -n $bind_cmd"
    fi
    run_time_dd "$label" "seq_read" "$bind_cmd >/dev/null 2>&1; exec dd if=$test_file of=/dev/null bs=${block_bytes} count=$count status=none" "$write_bytes" "$rep"
  else
    run_time_dd "$label" "seq_read" "dd if=$test_file of=/dev/null bs=${block_bytes} count=$count status=none" "$write_bytes" "$rep"
  fi
  rm -f "$test_file"
}

run_suite() {
  build_fuse_host
  build_control_cli
  mount_agentfs
  prepare_agentfs_workspace
  log "Preparing baseline directory $BASELINE_DIR"
  mkdir -p "$BASELINE_DIR"
  local rep
  local label
  for ((rep = 1; rep <= PERF_REPETITIONS; rep++)); do
    run_throughput_rep "agentfs" "$AGENTFS_WORKDIR" "$rep"
  done
  for ((rep = 1; rep <= PERF_REPETITIONS; rep++)); do
    run_throughput_rep "baseline" "$BASELINE_DIR" "$rep"
  done
  for ((rep = 1; rep <= PERF_REPETITIONS; rep++)); do
    for label in $(run_order_for_rep "$rep"); do
      if [[ "$label" == "agentfs" ]]; then
        run_metadata_rep "$label" "$AGENTFS_WORKDIR/metadata" "$METADATA_ENTRIES" "$rep"
      else
        run_metadata_rep "$label" "$BASELINE_DIR/metadata" "$METADATA_ENTRIES" "$rep"
      fi
    done
  done
  for ((rep = 1; rep <= PERF_REPETITIONS; rep++)); do
    for label in $(run_order_for_rep "$rep"); do
      if [[ "$label" == "agentfs" ]]; then
        run_concurrent_writes_rep "$label" "$AGENTFS_WORKDIR" "$CONCURRENT_JOBS" "$CONCURRENT_FILE_MB" "$rep"
      else
        run_concurrent_writes_rep "$label" "$BASELINE_DIR" "$CONCURRENT_JOBS" "$CONCURRENT_FILE_MB" "$rep"
      fi
    done
  done
}

summarize_results() {
  python3 - "$RESULTS_FILE" "$SUMMARY_FILE" <<'PY'
import json
import sys
from collections import defaultdict
from pathlib import Path

results_path = Path(sys.argv[1])
out_path = Path(sys.argv[2])
entries = [json.loads(line) for line in results_path.read_text().splitlines() if line.strip()]
grouped = defaultdict(lambda: defaultdict(list))
for entry in entries:
    grouped[entry["test"]][entry["label"]].append(entry)

def median_sample(samples, key):
    usable = [s for s in samples if s.get(key) is not None]
    usable.sort(key=lambda s: s[key])
    if not usable:
        return None, []
    return usable[len(usable) // 2], usable

summary = []
for test, data in grouped.items():
    key = "ops_per_sec" if test == "metadata" else "throughput_mb_s"
    agent_median, agent_samples = median_sample(data.get("agentfs", []), key)
    base_median, base_samples = median_sample(data.get("baseline", []), key)
    record = {
        "test": test,
        "agentfs": agent_median,
        "baseline": base_median,
        "agentfs_samples": agent_samples,
        "baseline_samples": base_samples,
    }
    if agent_median and base_median:
        agent_value = agent_median.get(key)
        base_value = base_median.get(key)
        if agent_value and base_value and base_value != 0:
            record["ratio"] = agent_value / base_value
    summary.append(record)
out_path.write_text(json.dumps(summary, indent=2))
PY
  log "Performance summary written to $SUMMARY_FILE"
}

check_thresholds() {
  python3 - "$SUMMARY_FILE" "$MIN_SEQ_WRITE_RATIO" "$MIN_SEQ_READ_RATIO" "$MIN_METADATA_RATIO" "$MIN_CONCURRENT_RATIO" <<'PY'
import json
import sys

summary = json.loads(open(sys.argv[1]).read())
thresholds = {
    "seq_write": float(sys.argv[2]),
    "seq_read": float(sys.argv[3]),
    "metadata": float(sys.argv[4]),
    "concurrent_write": float(sys.argv[5]),
}
failures = []
for entry in summary:
    test = entry["test"]
    required = thresholds.get(test)
    if required is None:
        continue
    ratio = entry.get("ratio")
    if ratio is None or ratio < required:
        failures.append(f"{test}: ratio={ratio} < required {required}")

if failures:
    print("Performance regression detected:", file=sys.stderr)
    for item in failures:
        print(f"  - {item}", file=sys.stderr)
    sys.exit(1)
PY
  log "Performance ratios cleared minimum thresholds"
}

log "Benchmark config: PERF_REPETITIONS=$PERF_REPETITIONS PERF_CLIENT_TASKSET_CPUS=${PERF_CLIENT_TASKSET_CPUS:-<unset>} PERF_HOST_TASKSET_CPUS=${PERF_HOST_TASKSET_CPUS:-<unset>} SEQ_TOTAL_BYTES=$SEQ_TOTAL_BYTES SEQ_BLOCK_SIZE_BYTES=$SEQ_BLOCK_SIZE_BYTES METADATA_ENTRIES=$METADATA_ENTRIES CONCURRENT_JOBS=$CONCURRENT_JOBS CONCURRENT_FILE_MB=$CONCURRENT_FILE_MB CONCURRENT_BLOCK_SIZE_BYTES=$CONCURRENT_BLOCK_SIZE_BYTES CACHE_ATTR_TTL_MS=$CACHE_ATTR_TTL_MS CACHE_ENTRY_TTL_MS=$CACHE_ENTRY_TTL_MS CACHE_NEGATIVE_TTL_MS=$CACHE_NEGATIVE_TTL_MS"
run_suite
summarize_results
if [[ -z "$SKIP_THRESHOLD_CHECK" ]]; then
  check_thresholds
else
  log "SKIP_THRESHOLD_CHECK set; skipping ratio enforcement"
fi
log "Performance benchmarks complete. Results stored in $RUN_DIR"
