#!/usr/bin/env bash
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

set -euo pipefail

SCRIPT_DIR=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)
REPO_ROOT=$(cd "$SCRIPT_DIR/../.." && pwd)
HELPER="$SCRIPT_DIR/with-prepared-guest-lease.sh"
MAINTENANCE="$SCRIPT_DIR/prepared-guest-lease-maintenance.sh"

run_id="$(date -u +%Y%m%dT%H%M%SZ)-$$"
EVIDENCE_DIR="$REPO_ROOT/target/test-logs/prepared-guest-lease-maintenance/$run_id"
STATE_DIR="$EVIDENCE_DIR/state"
POOL_FILE="$EVIDENCE_DIR/pool.json"
TEST_LOG="$EVIDENCE_DIR/test.log"
SUMMARY_JSON="$EVIDENCE_DIR/assertions.json"
ACTION_EVIDENCE_DIR="$EVIDENCE_DIR/maintenance-actions"

ACTIVE_PID=""
LIVE_LOCK_PID=""
FAILED_CONTEXT=""

cleanup_holders() {
  set +e
  mkdir -p "$EVIDENCE_DIR"
  touch "$EVIDENCE_DIR/release-active" "$EVIDENCE_DIR/release-live-lock"
  local pid
  for pid in "$ACTIVE_PID" "$LIVE_LOCK_PID"; do
    if [ -n "$pid" ]; then
      wait "$pid" >/dev/null 2>&1 || true
    fi
  done
  set -e
}

failure_report() {
  local status=$?
  cleanup_holders
  if [ "$status" -eq 0 ]; then
    return
  fi
  printf 'prepared_guest_lease_maintenance_test failed\n' >&2
  printf 'evidence: %s\n' "$EVIDENCE_DIR" >&2
  if [ -n "$FAILED_CONTEXT" ]; then
    printf 'failed_context: %s\n' "$FAILED_CONTEXT" >&2
  fi
  find "$EVIDENCE_DIR" -maxdepth 5 -type f -printf 'log: %p (%s bytes)\n' 2>/dev/null | sort >&2 || true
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

base = "docker-image:agent-harbor/ubuntu-deb:maintenance-test"
pool = {
    "guests": [
        {
            "guest_id": "active-guest",
            "base_artifact_id": base,
            "resource_id": "mutable-active-resource",
            "labels": {"os": "linux", "role": "active"},
        },
        {
            "guest_id": "stale-guest",
            "base_artifact_id": base,
            "resource_id": "mutable-stale-resource",
            "labels": {"os": "linux", "role": "stale"},
        },
        {
            "guest_id": "quarantine-guest",
            "base_artifact_id": base,
            "resource_id": "mutable-quarantine-resource",
            "labels": {"os": "linux", "role": "quarantine"},
        },
        {
            "guest_id": "archive-guest",
            "base_artifact_id": base,
            "resource_id": "mutable-archive-resource",
            "labels": {"os": "linux", "role": "archive"},
        },
        {
            "guest_id": "live-lock-guest",
            "base_artifact_id": base,
            "resource_id": "mutable-live-lock-resource",
            "labels": {"os": "linux", "role": "live-lock"},
        },
    ]
}
with open(sys.argv[1], "w", encoding="utf-8") as f:
    json.dump(pool, f, indent=2, sort_keys=True)
    f.write("\n")
PY
}

run_archive_case() {
  log "creating archive case"
  "$HELPER" \
    --pool "$POOL_FILE" \
    --state-dir "$STATE_DIR" \
    --run-id "$run_id-archive" \
    --require role=archive \
    -- bash -c 'true' >"$EVIDENCE_DIR/archive-helper.log" 2>&1
}

write_blocking_state() {
  log "writing stale lease and quarantine records"
  mkdir -p "$STATE_DIR/leases" "$STATE_DIR/quarantine"
  python3 - "$STATE_DIR" <<'PY'
import datetime as dt
import json
import os
import sys

state_dir = sys.argv[1]
old = "2000-01-01T00:00:00.000Z"
now = dt.datetime.now(dt.timezone.utc).isoformat(timespec="milliseconds").replace("+00:00", "Z")
base = "docker-image:agent-harbor/ubuntu-deb:maintenance-test"

stale = {
    "run_id": "stale-maintenance-run",
    "owner_pid": 999999,
    "guest_id": "stale-guest",
    "base_artifact_id": base,
    "resource_id": "mutable-stale-resource",
    "labels": {"os": "linux", "role": "stale"},
    "acquired_at": old,
    "heartbeat_at": old,
    "lease_file": os.path.join(state_dir, "leases", "stale-guest.json"),
    "state": "active",
}
quarantine = {
    "run_id": "quarantine-maintenance-run",
    "owner_pid": 999998,
    "guest_id": "quarantine-guest",
    "base_artifact_id": base,
    "resource_id": "mutable-quarantine-resource",
    "labels": {"os": "linux", "role": "quarantine"},
    "command_exit_status": 42,
    "quarantined_at": now,
    "reason": "test quarantine record requiring cleanup evidence",
}
for rel, payload in [
    ("leases/stale-guest.json", stale),
    ("quarantine/quarantine-guest.json", quarantine),
]:
    path = os.path.join(state_dir, rel)
    with open(path, "w", encoding="utf-8") as f:
        json.dump(payload, f, indent=2, sort_keys=True)
        f.write("\n")
PY
}

wait_for_file() {
  local path=$1
  local label=$2
  local attempt
  for attempt in $(seq 1 100); do
    if [ -f "$path" ]; then
      return 0
    fi
    sleep 0.1
  done
  FAILED_CONTEXT="timed out waiting for $label at $path"
  return 1
}

mark_lease_stale_looking() {
  local lease_file=$1
  python3 - "$lease_file" <<'PY'
import json
import os
import sys

path = sys.argv[1]
with open(path, "r", encoding="utf-8") as f:
    payload = json.load(f)
payload["heartbeat_at"] = "2000-01-01T00:00:00.000Z"
payload["maintenance_test_note"] = "old heartbeat with live helper lock held"
tmp = f"{path}.tmp.{os.getpid()}"
with open(tmp, "w", encoding="utf-8") as f:
    json.dump(payload, f, indent=2, sort_keys=True)
    f.write("\n")
os.replace(tmp, path)
PY
}

start_holders() {
  log "starting live holders"
  AH_PREPARED_GUEST_HEARTBEAT_INTERVAL=60 "$HELPER" \
    --pool "$POOL_FILE" \
    --state-dir "$STATE_DIR" \
    --run-id "$run_id-active-holder" \
    --require role=active \
    -- bash -c 'while [ ! -f "$1" ]; do sleep 0.1; done' _ "$EVIDENCE_DIR/release-active" \
    >"$EVIDENCE_DIR/active-holder.log" 2>&1 &
  ACTIVE_PID=$!
  wait_for_file "$STATE_DIR/leases/active-guest.json" "active holder lease"

  AH_PREPARED_GUEST_HEARTBEAT_INTERVAL=60 "$HELPER" \
    --pool "$POOL_FILE" \
    --state-dir "$STATE_DIR" \
    --run-id "$run_id-live-lock-holder" \
    --require role=live-lock \
    -- bash -c 'while [ ! -f "$1" ]; do sleep 0.1; done' _ "$EVIDENCE_DIR/release-live-lock" \
    >"$EVIDENCE_DIR/live-lock-holder.log" 2>&1 &
  LIVE_LOCK_PID=$!
  wait_for_file "$STATE_DIR/leases/live-lock-guest.json" "live-lock holder lease"
  mark_lease_stale_looking "$STATE_DIR/leases/live-lock-guest.json"
}

write_restore_evidence() {
  local path=$1
  local guest_id=$2
  local resource_id=$3
  local base_artifact_id=$4
  local action=$5
  local proof_dir="$EVIDENCE_DIR/operator-proof-$guest_id-$action"
  mkdir -p "$proof_dir"
  python3 - "$path" "$guest_id" "$resource_id" "$base_artifact_id" "$action" "$proof_dir" <<'PY'
import datetime as dt
import json
import sys

path, guest_id, resource_id, base_artifact_id, action, proof_dir = sys.argv[1:]
payload = {
    "guest_id": guest_id,
    "resource_id": resource_id,
    "base_artifact_id": base_artifact_id,
    "action": action,
    "status": "passed",
    "evidence_dir": proof_dir,
    "checked_at": dt.datetime.now(dt.timezone.utc)
    .isoformat(timespec="milliseconds")
    .replace("+00:00", "Z"),
    "checks": [
        {"name": "resource_id_matches", "status": "passed"},
        {"name": "base_artifact_restored", "status": "passed"},
    ],
}
with open(path, "w", encoding="utf-8") as f:
    json.dump(payload, f, indent=2, sort_keys=True)
    f.write("\n")
PY
}

run_maintenance_case() {
  local name=$1
  local expected_status=$2
  shift 2
  local stdout="$EVIDENCE_DIR/$name.stdout.json"
  local stderr="$EVIDENCE_DIR/$name.stderr.log"
  set +e
  "$MAINTENANCE" \
    --pool "$POOL_FILE" \
    --state-dir "$STATE_DIR" \
    --evidence-dir "$ACTION_EVIDENCE_DIR" \
    "$@" >"$stdout" 2>"$stderr"
  local status=$?
  set -e
  printf '%s\n' "$status" >"$EVIDENCE_DIR/$name.status"
  if [ "$status" -ne "$expected_status" ]; then
    FAILED_CONTEXT="$name returned $status, expected $expected_status"
    return 1
  fi
}

attempt_reacquire_should_fail() {
  local name=$1
  local role=$2
  local stdout="$EVIDENCE_DIR/$name.stdout.log"
  local stderr="$EVIDENCE_DIR/$name.stderr.log"
  set +e
  "$HELPER" \
    --pool "$POOL_FILE" \
    --state-dir "$STATE_DIR" \
    --run-id "$run_id-$name" \
    --require role="$role" \
    -- bash -c 'echo should-not-run' >"$stdout" 2>"$stderr"
  local status=$?
  set -e
  printf '%s\n' "$status" >"$EVIDENCE_DIR/$name.status"
  if [ "$status" -eq 0 ]; then
    FAILED_CONTEXT="$name unexpectedly reacquired blocked guest"
    return 1
  fi
}

attempt_reacquire_should_pass() {
  local name=$1
  local role=$2
  local guest_id=$3
  local stdout="$EVIDENCE_DIR/$name.stdout.log"
  local stderr="$EVIDENCE_DIR/$name.stderr.log"
  local selected="$EVIDENCE_DIR/$name.selected-guest.txt"
  "$HELPER" \
    --pool "$POOL_FILE" \
    --state-dir "$STATE_DIR" \
    --run-id "$run_id-$name" \
    --require role="$role" \
    -- bash -c 'printf "%s\n" "$AH_PREPARED_GUEST_ID" > "$1"' _ "$selected" \
    >"$stdout" 2>"$stderr"
  if [ "$(cat "$selected")" != "$guest_id" ]; then
    FAILED_CONTEXT="$name selected $(cat "$selected"), expected $guest_id"
    return 1
  fi
}

run_cases() {
  local base="docker-image:agent-harbor/ubuntu-deb:maintenance-test"
  local stale_restore="$EVIDENCE_DIR/stale-restore-evidence.json"
  local stale_wrong="$EVIDENCE_DIR/stale-wrong-resource-evidence.json"
  local quarantine_restore="$EVIDENCE_DIR/quarantine-cleanup-restore-evidence.json"
  local live_lock_restore="$EVIDENCE_DIR/live-lock-restore-evidence.json"

  write_restore_evidence "$stale_restore" "stale-guest" "mutable-stale-resource" "$base" "restore"
  write_restore_evidence "$stale_wrong" "stale-guest" "wrong-resource" "$base" "restore"
  write_restore_evidence "$quarantine_restore" "quarantine-guest" "mutable-quarantine-resource" "$base" "cleanup_restore"
  write_restore_evidence "$live_lock_restore" "live-lock-guest" "mutable-live-lock-resource" "$base" "restore"

  run_maintenance_case "initial-inventory" 1

  run_maintenance_case "stale-no-evidence" 1 --clear-stale "stale-guest"
  attempt_reacquire_should_fail "stale-blocked-after-no-evidence" "stale"

  run_maintenance_case "stale-wrong-evidence" 1 \
    --clear-stale "stale-guest" \
    --restore-evidence "$stale_wrong"
  attempt_reacquire_should_fail "stale-blocked-after-wrong-evidence" "stale"

  run_maintenance_case "stale-matching-evidence" 0 \
    --clear-stale "stale-guest" \
    --restore-evidence "$stale_restore"
  attempt_reacquire_should_pass "stale-reacquire-after-clear" "stale" "stale-guest"

  run_maintenance_case "quarantine-no-evidence" 1 --clear-quarantine "quarantine-guest"
  attempt_reacquire_should_fail "quarantine-blocked-after-no-evidence" "quarantine"

  run_maintenance_case "quarantine-matching-evidence" 0 \
    --clear-quarantine "quarantine-guest" \
    --restore-evidence "$quarantine_restore"
  attempt_reacquire_should_pass "quarantine-reacquire-after-clear" "quarantine" "quarantine-guest"

  run_maintenance_case "live-lock-clear-refused" 1 \
    --clear-stale "live-lock-guest" \
    --restore-evidence "$live_lock_restore"

  run_maintenance_case "final-inventory" 0
}

assert_evidence() {
  python3 - "$EVIDENCE_DIR" "$STATE_DIR" "$SUMMARY_JSON" <<'PY'
import glob
import json
import os
import sys

evidence_dir, state_dir, summary_path = sys.argv[1:]
failures = []


def read_json(name):
    path = os.path.join(evidence_dir, f"{name}.stdout.json")
    with open(path, "r", encoding="utf-8") as f:
        return json.load(f)


def read_status(name):
    with open(os.path.join(evidence_dir, f"{name}.status"), "r", encoding="utf-8") as f:
        return int(f.read().strip())


def require(condition, message):
    if not condition:
        failures.append(message)


initial = read_json("initial-inventory")
require(initial.get("status") == "blocked", "initial inventory must be blocked")
require(initial.get("counts", {}).get("pool_records") == 5, "initial inventory must report five pool records")
require(
    {"active-guest", "live-lock-guest"}.issubset(
        {entry.get("guest_id") for entry in initial.get("active_leases", [])}
    ),
    "initial inventory must report active held leases",
)
require(
    "stale-guest" in {entry.get("guest_id") for entry in initial.get("stale_active_leases", [])},
    "initial inventory must report stale active lease",
)
require(
    "quarantine-guest"
    in {entry.get("guest_id") for entry in initial.get("quarantined_resources", [])},
    "initial inventory must report quarantine record",
)
require(initial.get("archives"), "initial inventory must report existing archives")

stale_no = read_json("stale-no-evidence")
require(read_status("stale-no-evidence") != 0, "stale clear without evidence must fail")
require(
    any("--restore-evidence is required" in item for item in stale_no.get("failures", [])),
    "stale no-evidence failure must name missing evidence",
)
require(
    "stale-guest" in {entry.get("guest_id") for entry in stale_no.get("inventory", {}).get("stale_active_leases", [])},
    "stale no-evidence summary must show stale lease remained before retry",
)
require(read_status("stale-blocked-after-no-evidence") != 0, "stale guest must remain blocking after no-evidence failure")

stale_wrong = read_json("stale-wrong-evidence")
require(read_status("stale-wrong-evidence") != 0, "stale clear with wrong evidence must fail")
require(
    any("resource_id" in item and "wrong-resource" in item for item in stale_wrong.get("failures", [])),
    "wrong evidence failure must mention resource mismatch",
)
require(
    "stale-guest" in {entry.get("guest_id") for entry in stale_wrong.get("inventory", {}).get("stale_active_leases", [])},
    "stale wrong-evidence summary must show stale lease remained before retry",
)
require(read_status("stale-blocked-after-wrong-evidence") != 0, "stale guest must remain blocking after wrong evidence")

stale_clear = read_json("stale-matching-evidence")
require(stale_clear.get("status") == "passed", "stale clear with matching evidence must pass")
stale_archive = stale_clear.get("archive_file")
require(stale_archive and os.path.exists(stale_archive), "stale clear must write archive file")
require(
    not os.path.exists(os.path.join(state_dir, "leases", "stale-guest.json")),
    "stale active lease must be removed after archival",
)
with open(stale_archive, "r", encoding="utf-8") as f:
    stale_archive_payload = json.load(f)
require(
    stale_archive_payload.get("maintenance", {}).get("restore_evidence", {}).get("status") == "passed",
    "stale archive must embed passing restore evidence",
)
with open(os.path.join(evidence_dir, "stale-reacquire-after-clear.selected-guest.txt"), "r", encoding="utf-8") as f:
    require(f.read().strip() == "stale-guest", "stale guest must be reacquired after clear")

quarantine_no = read_json("quarantine-no-evidence")
require(read_status("quarantine-no-evidence") != 0, "quarantine clear without evidence must fail")
require(
    any("--restore-evidence is required" in item for item in quarantine_no.get("failures", [])),
    "quarantine no-evidence failure must name missing evidence",
)
require(
    "quarantine-guest"
    in {entry.get("guest_id") for entry in quarantine_no.get("inventory", {}).get("quarantined_resources", [])},
    "quarantine no-evidence summary must show quarantine record remained before retry",
)
require(read_status("quarantine-blocked-after-no-evidence") != 0, "quarantine guest must remain blocking after no evidence")

quarantine_clear = read_json("quarantine-matching-evidence")
require(quarantine_clear.get("status") == "passed", "quarantine clear with matching evidence must pass")
quarantine_archive = quarantine_clear.get("archive_file")
require(quarantine_archive and os.path.exists(quarantine_archive), "quarantine clear must write archive file")
require(
    not os.path.exists(os.path.join(state_dir, "quarantine", "quarantine-guest.json")),
    "quarantine record must be removed after archival",
)
with open(quarantine_archive, "r", encoding="utf-8") as f:
    quarantine_archive_payload = json.load(f)
require(
    quarantine_archive_payload.get("maintenance", {}).get("restore_evidence", {}).get("action")
    == "cleanup_restore",
    "quarantine archive must embed cleanup/restore evidence",
)
with open(os.path.join(evidence_dir, "quarantine-reacquire-after-clear.selected-guest.txt"), "r", encoding="utf-8") as f:
    require(f.read().strip() == "quarantine-guest", "quarantine guest must be reacquired after clear")

live_lock = read_json("live-lock-clear-refused")
require(read_status("live-lock-clear-refused") != 0, "live held lock clear must fail")
require(
    any("helper lock is currently held" in item for item in live_lock.get("failures", [])),
    "live held lock failure must mention held helper lock",
)
require(
    os.path.exists(os.path.join(state_dir, "leases", "live-lock-guest.json")),
    "live held lock lease must remain after refused clear",
)

final = read_json("final-inventory")
require(final.get("status") == "passed", "final inventory must pass after cleared blockers")
require(
    not final.get("stale_active_leases"),
    f"final inventory must have no stale leases: {final.get('stale_active_leases')}",
)
require(
    not final.get("quarantined_resources"),
    f"final inventory must have no quarantine records: {final.get('quarantined_resources')}",
)

logs = glob.glob(os.path.join(evidence_dir, "maintenance-actions", "logs", "*.jsonl"))
summaries = glob.glob(os.path.join(evidence_dir, "maintenance-actions", "*.json"))
require(len(logs) >= 8, f"expected per-action logs, got {logs}")
require(len(summaries) >= 8, f"expected machine-readable summaries, got {summaries}")
for name in [
    "initial-inventory",
    "stale-no-evidence",
    "stale-wrong-evidence",
    "stale-matching-evidence",
    "quarantine-no-evidence",
    "quarantine-matching-evidence",
    "live-lock-clear-refused",
    "final-inventory",
]:
    require(os.path.exists(os.path.join(evidence_dir, f"{name}.stdout.json")), f"missing stdout JSON for {name}")
    require(os.path.exists(os.path.join(evidence_dir, f"{name}.stderr.log")), f"missing stderr log for {name}")
    require(os.path.exists(os.path.join(evidence_dir, f"{name}.status")), f"missing status file for {name}")

summary = {
    "status": "failed" if failures else "passed",
    "evidence_dir": evidence_dir,
    "state_dir": state_dir,
    "initial_counts": initial.get("counts"),
    "stale_archive": stale_archive,
    "quarantine_archive": quarantine_archive,
    "maintenance_log_count": len(logs),
    "maintenance_summary_count": len(summaries),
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
  mkdir -p "$EVIDENCE_DIR" "$STATE_DIR" "$ACTION_EVIDENCE_DIR"
  : >"$TEST_LOG"
  log "evidence dir: $EVIDENCE_DIR"

  write_pool
  run_archive_case
  write_blocking_state
  start_holders
  run_cases
  assert_evidence

  trap - EXIT
  cleanup_holders
  printf 'prepared_guest_lease_maintenance_test passed\n'
  printf 'evidence: %s\n' "$EVIDENCE_DIR"
}

main "$@"
