#!/usr/bin/env bash
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

set -euo pipefail

SCRIPT_DIR=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)
REPO_ROOT=$(cd "$SCRIPT_DIR/../.." && pwd)
HELPER="$SCRIPT_DIR/with-prepared-guest-lease.sh"

run_id="$(date -u +%Y%m%dT%H%M%SZ)-$$"
EVIDENCE_DIR="$REPO_ROOT/target/test-logs/prepared-guest-leases/$run_id"
STATE_DIR="$EVIDENCE_DIR/state"
POOL_FILE="$EVIDENCE_DIR/pool.json"
EVENTS_JSONL="$EVIDENCE_DIR/worker-events.jsonl"
SUMMARY_JSON="$EVIDENCE_DIR/assertions.json"
TEST_LOG="$EVIDENCE_DIR/test.log"

FAILED_CONTEXT=""

failure_report() {
  local status=$?
  if [ "$status" -eq 0 ]; then
    return
  fi
  printf 'prepared_guest_lease_test failed\n' >&2
  printf 'evidence: %s\n' "$EVIDENCE_DIR" >&2
  if [ -n "$FAILED_CONTEXT" ]; then
    printf 'failed_context: %s\n' "$FAILED_CONTEXT" >&2
  fi
  find "$EVIDENCE_DIR" -maxdepth 4 -type f -printf 'log: %p (%s bytes)\n' 2>/dev/null | sort >&2 || true
}
trap failure_report EXIT

need() {
  if ! command -v "$1" >/dev/null 2>&1; then
    printf 'missing required command: %s\n' "$1" >&2
    exit 1
  fi
}

log() {
  printf '%s %s\n' "$(date -u +%Y-%m-%dT%H:%M:%SZ)" "$*" >>"$TEST_LOG"
}

write_pool() {
  python3 - "$POOL_FILE" <<'PY'
import json
import sys

pool = {
    "guests": [
        {
            "guest_id": "deb-guest-01",
            "base_artifact_id": "docker-image:agent-harbor/ubuntu-deb:lease-test",
            "resource_id": "mutable-container-deb-01",
            "labels": {"backend": "docker", "os": "linux", "package": "deb"},
        },
        {
            "guest_id": "deb-guest-02",
            "base_artifact_id": "docker-image:agent-harbor/ubuntu-deb:lease-test",
            "resource_id": "mutable-container-deb-02",
            "labels": {"backend": "docker", "os": "linux", "package": "deb"},
        },
        {
            "guest_id": "rpm-guest-01",
            "base_artifact_id": "docker-image:agent-harbor/fedora-rpm:lease-test",
            "resource_id": "mutable-container-rpm-01",
            "labels": {"backend": "docker", "os": "linux", "package": "rpm"},
        },
        {
            "guest_id": "apk-guest-01",
            "base_artifact_id": "docker-image:agent-harbor/alpine-apk:lease-test",
            "resource_id": "mutable-container-apk-01",
            "labels": {"backend": "docker", "os": "linux", "package": "apk"},
        },
    ]
}
with open(sys.argv[1], "w", encoding="utf-8") as f:
    json.dump(pool, f, indent=2, sort_keys=True)
    f.write("\n")
PY
}

worker_command() {
  local worker_id=$1
  python3 - "$EVENTS_JSONL" "$EVIDENCE_DIR" "$worker_id" start <<'PY'
import json
import os
import shutil
import sys
import time

events_path, evidence_dir, worker_id, phase = sys.argv[1:]
lease_file = os.environ["AH_PREPARED_GUEST_LEASE_FILE"]
snapshot_path = os.path.join(evidence_dir, f"worker-{worker_id}-lease-start.json")
shutil.copyfile(lease_file, snapshot_path)
record = {
    "phase": phase,
    "worker_id": worker_id,
    "time": time.time(),
    "guest_id": os.environ["AH_PREPARED_GUEST_ID"],
    "base_artifact_id": os.environ["AH_PREPARED_GUEST_BASE_ARTIFACT_ID"],
    "resource_id": os.environ["AH_PREPARED_GUEST_RESOURCE_ID"],
    "run_id": os.environ["AH_PREPARED_GUEST_RUN_ID"],
    "lease_file": lease_file,
    "lease_snapshot": snapshot_path,
}
with open(events_path, "a", encoding="utf-8") as f:
    f.write(json.dumps(record, sort_keys=True) + "\n")
PY

  sleep 1.4

  python3 - "$EVENTS_JSONL" "$EVIDENCE_DIR" "$worker_id" late <<'PY'
import json
import os
import shutil
import sys
import time

events_path, evidence_dir, worker_id, phase = sys.argv[1:]
lease_file = os.environ["AH_PREPARED_GUEST_LEASE_FILE"]
snapshot_path = os.path.join(evidence_dir, f"worker-{worker_id}-lease-late.json")
shutil.copyfile(lease_file, snapshot_path)
record = {
    "phase": phase,
    "worker_id": worker_id,
    "time": time.time(),
    "guest_id": os.environ["AH_PREPARED_GUEST_ID"],
    "lease_snapshot": snapshot_path,
}
with open(events_path, "a", encoding="utf-8") as f:
    f.write(json.dumps(record, sort_keys=True) + "\n")
PY

  sleep 0.8

  python3 - "$EVENTS_JSONL" "$worker_id" end <<'PY'
import json
import os
import sys
import time

events_path, worker_id, phase = sys.argv[1:]
record = {
    "phase": phase,
    "worker_id": worker_id,
    "time": time.time(),
    "guest_id": os.environ["AH_PREPARED_GUEST_ID"],
}
with open(events_path, "a", encoding="utf-8") as f:
    f.write(json.dumps(record, sort_keys=True) + "\n")
PY
}

run_worker() {
  local worker_id=$1
  local log_path="$EVIDENCE_DIR/worker-$worker_id.log"
  AH_PREPARED_GUEST_HEARTBEAT_INTERVAL=0.25 "$HELPER" \
    --pool "$POOL_FILE" \
    --state-dir "$STATE_DIR" \
    --run-id "$run_id-worker-$worker_id" \
    --require os=linux \
    --require package=deb \
    -- worker_command "$worker_id" >"$log_path" 2>&1
}

export -f worker_command
export EVENTS_JSONL
export EVIDENCE_DIR

run_concurrency_case() {
  log "starting concurrency case"
  local pids=()
  local worker
  for worker in 1 2 3; do
    run_worker "$worker" &
    pids+=("$!")
  done

  local status=0
  local pid
  for pid in "${pids[@]}"; do
    if ! wait "$pid"; then
      status=1
    fi
  done
  if [ "$status" -ne 0 ]; then
    FAILED_CONTEXT="concurrent workers"
    return "$status"
  fi
}

run_quarantine_case() {
  log "starting quarantine case"
  local fail_log="$EVIDENCE_DIR/quarantine-failure.log"
  set +e
  AH_PREPARED_GUEST_HEARTBEAT_INTERVAL=0.25 "$HELPER" \
    --pool "$POOL_FILE" \
    --state-dir "$STATE_DIR" \
    --run-id "$run_id-quarantine" \
    --require os=linux \
    --require package=rpm \
    --quarantine-on-failure \
    -- bash -c 'exit 42' >"$fail_log" 2>&1
  local fail_status=$?
  set -e
  if [ "$fail_status" -ne 42 ]; then
    FAILED_CONTEXT="quarantine setup returned $fail_status, expected 42"
    return 1
  fi

  local retry_log="$EVIDENCE_DIR/quarantine-retry.log"
  set +e
  "$HELPER" \
    --pool "$POOL_FILE" \
    --state-dir "$STATE_DIR" \
    --run-id "$run_id-quarantine-retry" \
    --require os=linux \
    --require package=rpm \
    -- bash -c 'echo should-not-run' >"$retry_log" 2>&1
  local retry_status=$?
  set -e
  if [ "$retry_status" -eq 0 ]; then
    FAILED_CONTEXT="quarantined retry unexpectedly acquired guest"
    return 1
  fi
}

run_stale_lease_case() {
  log "starting stale lease case"
  mkdir -p "$STATE_DIR/leases"
  python3 - "$STATE_DIR/leases/apk-guest-01.json" <<'PY'
import datetime as dt
import json
import sys

path = sys.argv[1]
now = dt.datetime.now(dt.timezone.utc).isoformat(timespec="milliseconds").replace("+00:00", "Z")
payload = {
    "run_id": "stale-existing-run",
    "owner_pid": 1,
    "guest_id": "apk-guest-01",
    "base_artifact_id": "docker-image:agent-harbor/alpine-apk:lease-test",
    "resource_id": "mutable-container-apk-01",
    "labels": {"backend": "docker", "os": "linux", "package": "apk"},
    "acquired_at": now,
    "heartbeat_at": now,
    "lease_file": path,
    "state": "active",
}
with open(path, "w", encoding="utf-8") as f:
    json.dump(payload, f, indent=2, sort_keys=True)
    f.write("\n")
PY

  local stale_log="$EVIDENCE_DIR/stale-lease-retry.log"
  set +e
  "$HELPER" \
    --pool "$POOL_FILE" \
    --state-dir "$STATE_DIR" \
    --run-id "$run_id-stale-retry" \
    --require os=linux \
    --require package=apk \
    -- bash -c 'echo stale-should-not-run' >"$stale_log" 2>&1
  local stale_status=$?
  set -e
  if [ "$stale_status" -eq 0 ]; then
    FAILED_CONTEXT="stale lease retry unexpectedly acquired guest"
    return 1
  fi
  cp "$STATE_DIR/leases/apk-guest-01.json" "$EVIDENCE_DIR/stale-active-lease.json"
  rm "$STATE_DIR/leases/apk-guest-01.json"
}

assert_evidence() {
  python3 - "$EVIDENCE_DIR" "$EVENTS_JSONL" "$STATE_DIR" "$run_id" "$SUMMARY_JSON" <<'PY'
import glob
import json
import os
import sys

evidence_dir, events_path, state_dir, run_id, summary_path = sys.argv[1:]

with open(events_path, "r", encoding="utf-8") as f:
    events = [json.loads(line) for line in f if line.strip()]

starts = {event["worker_id"]: event for event in events if event["phase"] == "start"}
lates = {event["worker_id"]: event for event in events if event["phase"] == "late"}
ends = {event["worker_id"]: event for event in events if event["phase"] == "end"}
failures = []

if set(starts) != {"1", "2", "3"} or set(ends) != {"1", "2", "3"}:
    failures.append(f"expected start/end events for workers 1,2,3; starts={starts.keys()} ends={ends.keys()}")
if set(lates) != {"1", "2", "3"}:
    failures.append(f"expected late lease snapshots for workers 1,2,3; lates={lates.keys()}")

intervals = []
for worker_id, start in starts.items():
    end = ends.get(worker_id)
    if end is None:
        continue
    if end["time"] <= start["time"]:
        failures.append(f"worker {worker_id} end time is not after start time")
    intervals.append(
        {
            "worker_id": worker_id,
            "guest_id": start["guest_id"],
            "start": start["time"],
            "end": end["time"],
        }
    )

for left_index, left in enumerate(intervals):
    for right in intervals[left_index + 1 :]:
        overlaps = left["start"] < right["end"] and right["start"] < left["end"]
        if overlaps and left["guest_id"] == right["guest_id"]:
            failures.append(f"workers {left['worker_id']} and {right['worker_id']} overlapped on {left['guest_id']}")

points = []
for interval in intervals:
    points.append((interval["start"], 1))
    points.append((interval["end"], -1))
active = 0
max_active = 0
for _, delta in sorted(points, key=lambda item: (item[0], item[1])):
    active += delta
    max_active = max(max_active, active)
if max_active > 2:
    failures.append(f"more than two workers held leases concurrently: max_active={max_active}")

ordered_starts = sorted(start["time"] for start in starts.values())
if len(ordered_starts) == 3 and ordered_starts[2] - ordered_starts[1] < 0.7:
    failures.append("third worker did not wait long enough for a saturated two-guest pool")

metadata_fields = {
    "run_id",
    "owner_pid",
    "guest_id",
    "base_artifact_id",
    "labels",
    "acquired_at",
    "heartbeat_at",
}
for worker_id, start in starts.items():
    with open(start["lease_snapshot"], "r", encoding="utf-8") as f:
        lease = json.load(f)
    missing = sorted(metadata_fields.difference(lease))
    if missing:
        failures.append(f"worker {worker_id} lease missing fields {missing}")
    expected_run_id = f"{run_id}-worker-{worker_id}"
    if lease.get("run_id") != expected_run_id:
        failures.append(f"worker {worker_id} lease run_id {lease.get('run_id')!r} != {expected_run_id!r}")
    if lease.get("guest_id") != start["guest_id"]:
        failures.append(f"worker {worker_id} lease guest does not match env event")
    if lease.get("base_artifact_id") != start["base_artifact_id"]:
        failures.append(f"worker {worker_id} lease base artifact does not match env event")
    if lease.get("labels", {}).get("package") != "deb":
        failures.append(f"worker {worker_id} lease labels do not include package=deb")
    if not isinstance(lease.get("owner_pid"), int) or lease["owner_pid"] <= 0:
        failures.append(f"worker {worker_id} owner_pid is invalid: {lease.get('owner_pid')!r}")

if "1" in starts and "1" in lates:
    with open(starts["1"]["lease_snapshot"], "r", encoding="utf-8") as f:
        start_lease = json.load(f)
    with open(lates["1"]["lease_snapshot"], "r", encoding="utf-8") as f:
        late_lease = json.load(f)
    if start_lease.get("heartbeat_at") == late_lease.get("heartbeat_at"):
        failures.append("worker 1 heartbeat did not advance while holder was running")

active_leases = glob.glob(os.path.join(state_dir, "leases", "*.json"))
if active_leases:
    failures.append(f"active leases remain after successful workers: {active_leases}")
archives = glob.glob(os.path.join(state_dir, "lease-archive", "*.json"))
if len(archives) < 4:
    failures.append(f"expected at least four archived leases including quarantine failure, got {len(archives)}")

quarantine_files = glob.glob(os.path.join(state_dir, "quarantine", "*.json"))
if len(quarantine_files) != 1:
    failures.append(f"expected one quarantine record, got {quarantine_files}")
else:
    with open(quarantine_files[0], "r", encoding="utf-8") as f:
        quarantine = json.load(f)
    if quarantine.get("guest_id") != "rpm-guest-01":
        failures.append(f"quarantine record used wrong guest: {quarantine.get('guest_id')!r}")
    if quarantine.get("command_exit_status") != 42:
        failures.append(f"quarantine command status wrong: {quarantine.get('command_exit_status')!r}")

retry_log = os.path.join(evidence_dir, "quarantine-retry.log")
with open(retry_log, "r", encoding="utf-8") as f:
    retry_text = f.read()
if "should-not-run" in retry_text:
    failures.append("quarantine retry ran wrapped command")
if "all matching prepared guests are quarantined" not in retry_text:
    failures.append("quarantine retry did not report that all matching guests are quarantined")

stale_log = os.path.join(evidence_dir, "stale-lease-retry.log")
with open(stale_log, "r", encoding="utf-8") as f:
    stale_text = f.read()
if "stale-should-not-run" in stale_text:
    failures.append("stale lease retry ran wrapped command")
if "operator intervention required" not in stale_text:
    failures.append("stale lease retry did not report operator intervention requirement")

stale_snapshot = os.path.join(evidence_dir, "stale-active-lease.json")
with open(stale_snapshot, "r", encoding="utf-8") as f:
    stale_lease = json.load(f)
if stale_lease.get("guest_id") != "apk-guest-01":
    failures.append(f"stale lease snapshot used wrong guest: {stale_lease.get('guest_id')!r}")
if stale_lease.get("run_id") != "stale-existing-run":
    failures.append(f"stale lease snapshot run_id changed unexpectedly: {stale_lease.get('run_id')!r}")

summary = {
    "run_id": run_id,
    "evidence_dir": evidence_dir,
    "max_active_leases": max_active,
    "worker_intervals": intervals,
    "archive_count": len(archives),
    "quarantine_files": quarantine_files,
    "stale_lease_snapshot": stale_snapshot,
    "status": "failed" if failures else "passed",
    "failures": failures,
}
with open(summary_path, "w", encoding="utf-8") as f:
    json.dump(summary, f, indent=2, sort_keys=True)
    f.write("\n")

if failures:
    raise SystemExit("\n".join(failures))
PY
}

main() {
  need flock
  need python3
  mkdir -p "$EVIDENCE_DIR" "$STATE_DIR"
  : >"$EVENTS_JSONL"
  : >"$TEST_LOG"
  write_pool

  log "evidence dir: $EVIDENCE_DIR"
  run_concurrency_case
  run_quarantine_case
  run_stale_lease_case
  assert_evidence

  trap - EXIT
  printf 'prepared_guest_lease_test passed\n'
  printf 'evidence: %s\n' "$EVIDENCE_DIR"
}

main "$@"
