#!/usr/bin/env bash
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

set -euo pipefail

SCRIPT_NAME=$(basename "$0")

POOL_FILE=""
STATE_DIR=""
RUN_ID=""
QUARANTINE_ON_FAILURE=0
HEARTBEAT_INTERVAL="${AH_PREPARED_GUEST_HEARTBEAT_INTERVAL:-1}"
REQUIREMENTS=()
COMMAND=()

LEASE_FD=""
LEASE_FILE=""
ARCHIVE_FILE=""
HEARTBEAT_PID=""
SELECTED_GUEST_ID=""
SELECTED_SAFE_GUEST_ID=""
SELECTED_BASE_ARTIFACT_ID=""
SELECTED_RESOURCE_ID=""
SELECTED_LABELS_JSON=""

usage() {
  cat >&2 <<USAGE
usage: $SCRIPT_NAME --pool <json> --state-dir <dir> --run-id <id> [--require key=value ...] [--quarantine-on-failure] -- <command> [args...]
USAGE
}

die() {
  printf '%s: %s\n' "$SCRIPT_NAME" "$*" >&2
  exit 2
}

need() {
  if ! command -v "$1" >/dev/null 2>&1; then
    die "missing required command: $1"
  fi
}

parse_args() {
  while [ "$#" -gt 0 ]; do
    case "$1" in
    --pool)
      [ "$#" -ge 2 ] || die "--pool requires a path"
      POOL_FILE=$2
      shift 2
      ;;
    --state-dir)
      [ "$#" -ge 2 ] || die "--state-dir requires a path"
      STATE_DIR=$2
      shift 2
      ;;
    --run-id)
      [ "$#" -ge 2 ] || die "--run-id requires a value"
      RUN_ID=$2
      shift 2
      ;;
    --require)
      [ "$#" -ge 2 ] || die "--require requires key=value"
      REQUIREMENTS+=("$2")
      shift 2
      ;;
    --quarantine-on-failure)
      QUARANTINE_ON_FAILURE=1
      shift
      ;;
    --)
      shift
      COMMAND=("$@")
      break
      ;;
    -h | --help)
      usage
      exit 0
      ;;
    *)
      die "unknown argument: $1"
      ;;
    esac
  done

  [ -n "$POOL_FILE" ] || die "--pool is required"
  [ -n "$STATE_DIR" ] || die "--state-dir is required"
  [ -n "$RUN_ID" ] || die "--run-id is required"
  [ "${#COMMAND[@]}" -gt 0 ] || die "wrapped command is required after --"
  [ -f "$POOL_FILE" ] || die "pool file does not exist: $POOL_FILE"
}

safe_name() {
  python3 - "$1" <<'PY'
import re
import sys

print(re.sub(r"[^A-Za-z0-9_.-]", "_", sys.argv[1]))
PY
}

write_candidates() {
  local available_json=$1
  local stats_env=$2
  python3 - "$POOL_FILE" "$STATE_DIR" "$available_json" "$stats_env" "${REQUIREMENTS[@]}" <<'PY'
import json
import os
import re
import shlex
import sys

pool_path, state_dir, available_path, stats_path, *requirements = sys.argv[1:]

required_labels = {}
for requirement in requirements:
    if "=" not in requirement:
        raise SystemExit(f"--require must use key=value, got {requirement!r}")
    key, value = requirement.split("=", 1)
    if not key:
        raise SystemExit(f"--require has an empty key: {requirement!r}")
    required_labels[key] = value

with open(pool_path, "r", encoding="utf-8") as f:
    pool = json.load(f)

if isinstance(pool, dict):
    guests = pool.get("guests")
else:
    guests = pool
if not isinstance(guests, list):
    raise SystemExit("pool JSON must be a list or an object with a guests list")

def safe_name(value):
    return re.sub(r"[^A-Za-z0-9_.-]", "_", value)

matching = []
available = []
quarantined_count = 0
for record in guests:
    if not isinstance(record, dict):
        raise SystemExit("guest records must be JSON objects")
    guest_id = record.get("guest_id") or record.get("id")
    base_artifact_id = record.get("base_artifact_id")
    if not guest_id or not base_artifact_id:
        raise SystemExit("each guest record must have guest_id and base_artifact_id")
    labels = record.get("labels", {})
    if not isinstance(labels, dict):
        raise SystemExit(f"guest {guest_id} labels must be an object")
    if any(str(labels.get(key)) != value for key, value in required_labels.items()):
        continue
    normalized = {
        "guest_id": str(guest_id),
        "safe_guest_id": safe_name(str(guest_id)),
        "base_artifact_id": str(base_artifact_id),
        "resource_id": str(record.get("resource_id") or guest_id),
        "labels": {str(key): str(value) for key, value in labels.items()},
    }
    matching.append(normalized)
    quarantine_path = os.path.join(
        state_dir, "quarantine", f"{normalized['safe_guest_id']}.json"
    )
    if record.get("quarantined") or os.path.exists(quarantine_path):
        quarantined_count += 1
        continue
    available.append(normalized)

available.sort(key=lambda item: item["guest_id"])
with open(available_path, "w", encoding="utf-8") as f:
    json.dump(available, f, indent=2, sort_keys=True)
    f.write("\n")

stats = {
    "MATCHING_COUNT": len(matching),
    "AVAILABLE_COUNT": len(available),
    "QUARANTINED_COUNT": quarantined_count,
}
with open(stats_path, "w", encoding="utf-8") as f:
    for key, value in stats.items():
        f.write(f"{key}={shlex.quote(str(value))}\n")
PY
}

write_selected_env() {
  local available_json=$1
  local index=$2
  local selected_env=$3
  python3 - "$available_json" "$index" >"$selected_env" <<'PY'
import json
import shlex
import sys

with open(sys.argv[1], "r", encoding="utf-8") as f:
    guests = json.load(f)

guest = guests[int(sys.argv[2])]
labels_json = json.dumps(guest["labels"], sort_keys=True)
for key, value in [
    ("SELECTED_GUEST_ID", guest["guest_id"]),
    ("SELECTED_SAFE_GUEST_ID", guest["safe_guest_id"]),
    ("SELECTED_BASE_ARTIFACT_ID", guest["base_artifact_id"]),
    ("SELECTED_RESOURCE_ID", guest["resource_id"]),
    ("SELECTED_LABELS_JSON", labels_json),
]:
    print(f"{key}={shlex.quote(value)}")
PY
}

write_lease_file() {
  python3 - "$LEASE_FILE" "$RUN_ID" "$$" "$SELECTED_GUEST_ID" "$SELECTED_BASE_ARTIFACT_ID" "$SELECTED_RESOURCE_ID" "$SELECTED_LABELS_JSON" <<'PY'
import datetime as dt
import json
import os
import sys

path, run_id, owner_pid, guest_id, base_artifact_id, resource_id, labels_json = sys.argv[1:]
now = dt.datetime.now(dt.timezone.utc).isoformat(timespec="milliseconds").replace("+00:00", "Z")
payload = {
    "run_id": run_id,
    "owner_pid": int(owner_pid),
    "guest_id": guest_id,
    "base_artifact_id": base_artifact_id,
    "resource_id": resource_id,
    "labels": json.loads(labels_json),
    "acquired_at": now,
    "heartbeat_at": now,
    "lease_file": path,
    "state": "active",
}
tmp = f"{path}.tmp.{os.getpid()}"
with open(tmp, "w", encoding="utf-8") as f:
    json.dump(payload, f, indent=2, sort_keys=True)
    f.write("\n")
os.replace(tmp, path)
PY
}

update_heartbeat() {
  python3 - "$LEASE_FILE" <<'PY'
import datetime as dt
import json
import os
import sys

path = sys.argv[1]
with open(path, "r", encoding="utf-8") as f:
    payload = json.load(f)
payload["heartbeat_at"] = (
    dt.datetime.now(dt.timezone.utc).isoformat(timespec="milliseconds").replace("+00:00", "Z")
)
tmp = f"{path}.tmp.{os.getpid()}"
with open(tmp, "w", encoding="utf-8") as f:
    json.dump(payload, f, indent=2, sort_keys=True)
    f.write("\n")
os.replace(tmp, path)
PY
}

heartbeat_loop() {
  while true; do
    sleep "$HEARTBEAT_INTERVAL"
    [ -n "$LEASE_FILE" ] && [ -f "$LEASE_FILE" ] || exit 0
    update_heartbeat || exit 0
  done
}

write_quarantine_record() {
  local command_status=$1
  local quarantine_file="$STATE_DIR/quarantine/$SELECTED_SAFE_GUEST_ID.json"
  python3 - "$quarantine_file" "$RUN_ID" "$$" "$SELECTED_GUEST_ID" "$SELECTED_BASE_ARTIFACT_ID" "$SELECTED_RESOURCE_ID" "$SELECTED_LABELS_JSON" "$command_status" <<'PY'
import datetime as dt
import json
import os
import sys

(
    path,
    run_id,
    owner_pid,
    guest_id,
    base_artifact_id,
    resource_id,
    labels_json,
    command_status,
) = sys.argv[1:]
payload = {
    "run_id": run_id,
    "owner_pid": int(owner_pid),
    "guest_id": guest_id,
    "base_artifact_id": base_artifact_id,
    "resource_id": resource_id,
    "labels": json.loads(labels_json),
    "command_exit_status": int(command_status),
    "quarantined_at": dt.datetime.now(dt.timezone.utc)
    .isoformat(timespec="milliseconds")
    .replace("+00:00", "Z"),
    "reason": "wrapped command failed while quarantine-on-failure was enabled",
}
tmp = f"{path}.tmp.{os.getpid()}"
with open(tmp, "w", encoding="utf-8") as f:
    json.dump(payload, f, indent=2, sort_keys=True)
    f.write("\n")
os.replace(tmp, path)
PY
}

archive_lease_file() {
  local command_status=$1
  local release_state=$2
  local run_safe
  run_safe=$(safe_name "$RUN_ID")
  ARCHIVE_FILE="$STATE_DIR/lease-archive/$SELECTED_SAFE_GUEST_ID-$run_safe-$(date -u +%Y%m%dT%H%M%SZ).json"
  python3 - "$LEASE_FILE" "$ARCHIVE_FILE" "$command_status" "$release_state" <<'PY'
import datetime as dt
import json
import os
import sys

lease_path, archive_path, command_status, release_state = sys.argv[1:]
with open(lease_path, "r", encoding="utf-8") as f:
    payload = json.load(f)
payload["command_exit_status"] = int(command_status)
payload["released_at"] = (
    dt.datetime.now(dt.timezone.utc).isoformat(timespec="milliseconds").replace("+00:00", "Z")
)
payload["state"] = release_state
tmp = f"{archive_path}.tmp.{os.getpid()}"
with open(tmp, "w", encoding="utf-8") as f:
    json.dump(payload, f, indent=2, sort_keys=True)
    f.write("\n")
os.replace(tmp, archive_path)
os.unlink(lease_path)
PY
}

stop_heartbeat() {
  if [ -n "$HEARTBEAT_PID" ]; then
    kill "$HEARTBEAT_PID" >/dev/null 2>&1 || true
    wait "$HEARTBEAT_PID" >/dev/null 2>&1 || true
    HEARTBEAT_PID=""
  fi
}

release_lock() {
  if [ -n "$LEASE_FD" ]; then
    flock -u "$LEASE_FD" >/dev/null 2>&1 || true
    exec {LEASE_FD}>&-
    LEASE_FD=""
  fi
}

acquire_lease() {
  local run_safe
  run_safe=$(safe_name "$RUN_ID")
  local work_dir="$STATE_DIR/.work/$run_safe-$$"
  local available_json="$work_dir/available.json"
  local stats_env="$work_dir/stats.env"
  local selected_env="$work_dir/selected.env"

  mkdir -p "$work_dir" "$STATE_DIR/locks" "$STATE_DIR/leases" "$STATE_DIR/lease-archive" "$STATE_DIR/quarantine"

  while true; do
    write_candidates "$available_json" "$stats_env"
    # shellcheck disable=SC1090
    source "$stats_env"

    if [ "$MATCHING_COUNT" -eq 0 ]; then
      die "no prepared guests match requested labels: ${REQUIREMENTS[*]:-(none)}"
    fi
    if [ "$AVAILABLE_COUNT" -eq 0 ]; then
      if [ "$QUARANTINED_COUNT" -eq "$MATCHING_COUNT" ]; then
        die "all matching prepared guests are quarantined: ${REQUIREMENTS[*]:-(none)}"
      fi
      sleep 0.2
      continue
    fi

    local index
    local stale_count=0
    local stale_lease_files=()
    for ((index = 0; index < AVAILABLE_COUNT; index++)); do
      write_selected_env "$available_json" "$index" "$selected_env"
      # shellcheck disable=SC1090
      source "$selected_env"
      local lock_file="$STATE_DIR/locks/$SELECTED_SAFE_GUEST_ID.lock"
      exec {LEASE_FD}>"$lock_file"
      if flock -n "$LEASE_FD"; then
        if [ -f "$STATE_DIR/quarantine/$SELECTED_SAFE_GUEST_ID.json" ]; then
          release_lock
          continue
        fi
        LEASE_FILE="$STATE_DIR/leases/$SELECTED_SAFE_GUEST_ID.json"
        if [ -f "$LEASE_FILE" ]; then
          stale_count=$((stale_count + 1))
          stale_lease_files+=("$LEASE_FILE")
          release_lock
          continue
        fi
        write_lease_file
        return 0
      fi
      exec {LEASE_FD}>&-
      LEASE_FD=""
    done

    if [ "$stale_count" -eq "$AVAILABLE_COUNT" ]; then
      die "all matching prepared guests have active lease files without held locks; operator intervention required: ${stale_lease_files[*]}"
    fi

    sleep 0.2
  done
}

finalize_and_exit() {
  local command_status=$1
  local release_state="released"

  stop_heartbeat

  if [ "$command_status" -ne 0 ] && [ "$QUARANTINE_ON_FAILURE" -eq 1 ]; then
    write_quarantine_record "$command_status"
    release_state="quarantined"
  elif [ "$command_status" -ne 0 ]; then
    release_state="failed"
  fi

  if [ -n "$LEASE_FILE" ] && [ -f "$LEASE_FILE" ]; then
    archive_lease_file "$command_status" "$release_state"
  fi
  release_lock

  printf 'prepared_guest_lease guest=%s status=%s\n' "$SELECTED_GUEST_ID" "$release_state"
  exit "$command_status"
}

main() {
  parse_args "$@"
  need flock
  need python3

  acquire_lease
  printf 'prepared_guest_lease guest=%s acquired\n' "$SELECTED_GUEST_ID"

  heartbeat_loop &
  HEARTBEAT_PID=$!

  set +e
  AH_PREPARED_GUEST_ID="$SELECTED_GUEST_ID" \
    AH_PREPARED_GUEST_BASE_ARTIFACT_ID="$SELECTED_BASE_ARTIFACT_ID" \
    AH_PREPARED_GUEST_RESOURCE_ID="$SELECTED_RESOURCE_ID" \
    AH_PREPARED_GUEST_LABELS_JSON="$SELECTED_LABELS_JSON" \
    AH_PREPARED_GUEST_LEASE_FILE="$LEASE_FILE" \
    AH_PREPARED_GUEST_RUN_ID="$RUN_ID" \
    "${COMMAND[@]}"
  local command_status=$?
  set -e

  finalize_and_exit "$command_status"
}

main "$@"
