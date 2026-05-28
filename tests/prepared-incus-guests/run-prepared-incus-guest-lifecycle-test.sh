#!/usr/bin/env bash
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

set -euo pipefail

SCRIPT_DIR=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)
REPO_ROOT=$(cd "$SCRIPT_DIR/../.." && pwd)
LEASE_HELPER="$REPO_ROOT/tests/prepared-guest-leases/with-prepared-guest-lease.sh"

run_id="${AH_PREPARED_INCUS_LIFECYCLE_RUN_ID:-$(date -u +%Y%m%dT%H%M%SZ)-$$}"
run_tag_component=$(printf '%s' "$run_id" | tr '[:upper:]' '[:lower:]' | tr -c 'a-z0-9_.-' '-' | sed 's/^-*//; s/-*$//')
EVIDENCE_DIR="$REPO_ROOT/target/test-logs/prepared-incus-guest-lifecycle/$run_id"
HOST_LOG="$EVIDENCE_DIR/host.log"
PROBE_DIR="$EVIDENCE_DIR/probes"
POOL_JSON="$EVIDENCE_DIR/prepared-incus-pool.json"
STATE_DIR="$EVIDENCE_DIR/lease-state"
WORKER_DIR="$EVIDENCE_DIR/worker"
ASSERTIONS_JSON="$EVIDENCE_DIR/assertions.json"
SELECTED_IMAGE_JSON="$EVIDENCE_DIR/selected-image.json"
IMAGE_LIST_JSON="$EVIDENCE_DIR/incus-image-list.json"
DAEMON_PROBE_JSON="$EVIDENCE_DIR/daemon-probe.json"

BASE_INSTANCE="ah-prepared-incus-base-$run_tag_component"
SNAPSHOT_NAME="base-snapshot-$run_tag_component"
CLONE_INSTANCE="ah-prepared-incus-clone-$run_tag_component"
MUTATION_PATH="/root/ah-prepared-incus-mutation-$run_tag_component"
CLONE_EVIDENCE_PATH="/root/ah-prepared-incus-clone-evidence-$run_tag_component.txt"

INCUS_PROJECT="${AH_PREPARED_INCUS_PROJECT:-}"
CREATED_BASE=0
CREATED_CLONE=0

log() {
  printf '%s %s\n' "$(date -u +%Y-%m-%dT%H:%M:%SZ)" "$*" >>"$HOST_LOG"
}

need() {
  if ! command -v "$1" >/dev/null 2>&1; then
    log "missing required command: $1"
    printf 'missing required command: %s\n' "$1" >&2
    exit 1
  fi
}

now_utc() {
  date -u +%Y-%m-%dT%H:%M:%SZ
}

incus_cmd() {
  incus --project "$INCUS_PROJECT" "$@"
}

run_incus_capture() {
  local out_dir=$1
  local key=$2
  shift 2
  mkdir -p "$out_dir"
  incus_cmd "$@" >"$out_dir/$key.stdout.log" 2>"$out_dir/$key.stderr.log"
}

run_capture() {
  local out_dir=$1
  local key=$2
  shift 2
  mkdir -p "$out_dir"
  "$@" >"$out_dir/$key.stdout.log" 2>"$out_dir/$key.stderr.log"
}

probe_incus_daemon() {
  python3 - "$EVIDENCE_DIR" <<'PY'
import json
import shutil
import subprocess
import sys
from pathlib import Path
from typing import Any

evidence_dir = Path(sys.argv[1])
probe_dir = evidence_dir / "probes"
probe_dir.mkdir(parents=True, exist_ok=True)
summary_path = evidence_dir / "daemon-probe.json"


def probe(key: str, command: list[str], timeout: int = 10) -> dict[str, Any]:
    stdout_path = probe_dir / f"{key}.stdout.log"
    stderr_path = probe_dir / f"{key}.stderr.log"
    executable = shutil.which(command[0])
    record: dict[str, Any] = {
        "key": key,
        "command": command,
        "path": executable,
        "present": executable is not None,
        "stdout_log": str(stdout_path.relative_to(evidence_dir)),
        "stderr_log": str(stderr_path.relative_to(evidence_dir)),
    }
    if executable is None:
        stdout_path.write_text("", encoding="utf-8")
        stderr_path.write_text(f"{command[0]} not found in PATH\n", encoding="utf-8")
        record.update(
            {
                "status": None,
                "success": False,
                "timed_out": False,
                "reason": f"{command[0]} command not found",
            }
        )
        return record

    try:
        output = subprocess.run(
            command,
            capture_output=True,
            check=False,
            text=True,
            timeout=timeout,
        )
    except subprocess.TimeoutExpired as exc:
        stdout_path.write_text(exc.stdout or "", encoding="utf-8")
        stderr_path.write_text(
            (exc.stderr or "") + f"\ncommand timed out after {timeout}s\n",
            encoding="utf-8",
        )
        record.update(
            {
                "status": None,
                "success": False,
                "timed_out": True,
                "reason": f"{key} timed out after {timeout}s",
            }
        )
        return record

    stdout_path.write_text(output.stdout, encoding="utf-8")
    stderr_path.write_text(output.stderr, encoding="utf-8")
    record.update(
        {
            "status": output.returncode,
            "success": output.returncode == 0,
            "timed_out": False,
            "stdout_excerpt": output.stdout[:800],
            "stderr_excerpt": output.stderr[:800],
        }
    )
    if output.returncode != 0:
        record["reason"] = f"{key} exited with status {output.returncode}"
    return record


candidates = [
    ("incus_project_list", "incus-project-list", ["incus", "project", "list", "--format=json"]),
    ("incus_info_json", "incus-info-json", ["incus", "info", "--format", "json"]),
    ("incus_info_plain", "incus-info-plain", ["incus", "info"]),
]
attempts: dict[str, dict[str, Any]] = {}
selected: dict[str, Any] | None = None
failure_reasons: list[str] = []

for command_key, probe_key, command in candidates:
    record = probe(probe_key, command)
    attempts[command_key] = record
    if record["success"]:
        selected = {
            "success": True,
            "selected_command_key": command_key,
            "selected_probe_key": probe_key,
            "selected_command": command,
            "stdout_log": record["stdout_log"],
            "stderr_log": record["stderr_log"],
            "attempted_command_keys": list(attempts),
        }
        break
    failure_reasons.append(f"{probe_key}: {record.get('reason', 'failed')}")
    if not record["present"]:
        break

payload = selected or {
    "success": False,
    "selected_command_key": None,
    "selected_probe_key": None,
    "selected_command": None,
    "stdout_log": None,
    "stderr_log": None,
    "attempted_command_keys": list(attempts),
    "failure_reasons": failure_reasons,
}
payload["attempts"] = attempts
summary_path.write_text(json.dumps(payload, indent=2, sort_keys=True) + "\n", encoding="utf-8")

if not payload["success"]:
    raise SystemExit("Incus daemon is not reachable; see daemon-probe.json")
PY
}

select_local_image() {
  local override="${AH_PREPARED_INCUS_IMAGE_REF:-}"
  if [ -n "$override" ] && [[ "$override" == *:* ]]; then
    printf 'AH_PREPARED_INCUS_IMAGE_REF must be a local image alias/fingerprint, not a remote reference: %s\n' "$override" >&2
    exit 1
  fi

  if [ -n "$override" ]; then
    run_incus_capture "$EVIDENCE_DIR" "incus-image-list" image list "$override" --format=json
  else
    run_incus_capture "$EVIDENCE_DIR" "incus-image-list" image list --format=json
  fi
  cp "$EVIDENCE_DIR/incus-image-list.stdout.log" "$IMAGE_LIST_JSON"

  python3 - "$IMAGE_LIST_JSON" "$SELECTED_IMAGE_JSON" "$EVIDENCE_DIR/selected-image.env" "$override" <<'PY'
import json
import shlex
import sys
from pathlib import Path
from typing import Any

image_list_path = Path(sys.argv[1])
selected_path = Path(sys.argv[2])
env_path = Path(sys.argv[3])
override = sys.argv[4]

with image_list_path.open("r", encoding="utf-8") as f:
    images = json.load(f)

if not isinstance(images, list):
    raise SystemExit("incus image list did not return a JSON list")

if override:
    candidates = [image for image in images if image.get("type") == "container"]
else:
    candidates = [
        image
        for image in images
        if image.get("type") == "container" and image.get("cached") is True
    ]

if not candidates:
    reason = (
        f"override {override!r} did not match a local container image"
        if override
        else "no cached local Incus container image is available"
    )
    selected_path.write_text(
        json.dumps(
            {
                "selected": False,
                "override": override or None,
                "reason": reason,
                "candidate_count": 0,
            },
            indent=2,
            sort_keys=True,
        )
        + "\n",
        encoding="utf-8",
    )
    raise SystemExit(reason)

def sort_key(image: dict[str, Any]) -> tuple[str, str]:
    return (
        str(image.get("last_used_at") or image.get("uploaded_at") or image.get("created_at") or ""),
        str(image.get("fingerprint") or ""),
    )

selected = sorted(candidates, key=sort_key, reverse=True)[0]
fingerprint = selected.get("fingerprint")
if not fingerprint:
    raise SystemExit("selected Incus image is missing fingerprint")

image_ref = override or fingerprint
payload = {
    "selected": True,
    "override": override or None,
    "image_ref": image_ref,
    "fingerprint": fingerprint,
    "local_selected": True,
    "selected_from_cached_pool": not bool(override),
    "metadata": selected,
}
selected_path.write_text(json.dumps(payload, indent=2, sort_keys=True) + "\n", encoding="utf-8")
env_path.write_text(
    "\n".join(
        [
            f"SELECTED_INCUS_IMAGE_REF={shlex.quote(str(image_ref))}",
            f"SELECTED_INCUS_IMAGE_FINGERPRINT={shlex.quote(str(fingerprint))}",
        ]
    )
    + "\n",
    encoding="utf-8",
)
PY

  # shellcheck disable=SC1090
  source "$EVIDENCE_DIR/selected-image.env"
}

instance_exists() {
  local instance_name=$1
  local list_json
  list_json=$(mktemp)
  if ! incus_cmd list "$instance_name" --format=json >"$list_json" 2>/dev/null; then
    rm -f "$list_json"
    return 2
  fi
  python3 - "$list_json" "$instance_name" <<'PY'
import json
import sys

with open(sys.argv[1], "r", encoding="utf-8") as f:
    instances = json.load(f)
needle = sys.argv[2]
raise SystemExit(0 if any(item.get("name") == needle for item in instances) else 1)
PY
  local status=$?
  rm -f "$list_json"
  return "$status"
}

assert_instance_absent() {
  local instance_name=$1
  if instance_exists "$instance_name"; then
    printf 'refusing to reuse existing Incus instance: %s\n' "$instance_name" >&2
    exit 1
  fi
}

inspect_instance() {
  local out_dir=$1
  local key=$2
  local instance_name=$3
  run_incus_capture "$out_dir" "$key-list" list "$instance_name" --format=json
}

wait_exec_ready() {
  local instance_name=$1
  local out_dir=$2
  local key=$3
  local stdout_log="$out_dir/$key-exec-ready.stdout.log"
  local stderr_log="$out_dir/$key-exec-ready.stderr.log"
  local attempts_log="$out_dir/$key-exec-ready-attempts.log"
  : >"$stdout_log"
  : >"$stderr_log"
  : >"$attempts_log"

  local attempt
  for attempt in $(seq 1 60); do
    printf '%s attempt=%s\n' "$(now_utc)" "$attempt" >>"$attempts_log"
    if incus_cmd exec "$instance_name" -- true >>"$stdout_log" 2>>"$stderr_log"; then
      printf '%s ready_after_attempt=%s\n' "$(now_utc)" "$attempt" >>"$attempts_log"
      return 0
    fi
    sleep 1
  done

  return 1
}

stop_instance() {
  local instance_name=$1
  local out_dir=$2
  local key=$3
  if ! run_incus_capture "$out_dir" "$key-stop" stop "$instance_name" --timeout=30; then
    run_incus_capture "$out_dir" "$key-stop-force" stop "$instance_name" --force
  fi
}

delete_instance_with_evidence() {
  local instance_name=$1
  local out_dir=$2
  local key=$3
  mkdir -p "$out_dir"

  local existed_before=false
  local deleted=false
  local exists_after=false

  if instance_exists "$instance_name"; then
    existed_before=true
    inspect_instance "$out_dir" "$key-before-delete" "$instance_name" || true
    if incus_cmd delete "$instance_name" --force >"$out_dir/$key-delete.stdout.log" 2>"$out_dir/$key-delete.stderr.log"; then
      deleted=true
    fi
  else
    incus_cmd list "$instance_name" --format=json >"$out_dir/$key-before-delete-list.stdout.log" 2>"$out_dir/$key-before-delete-list.stderr.log" || true
  fi

  if instance_exists "$instance_name"; then
    exists_after=true
    inspect_instance "$out_dir" "$key-after-delete" "$instance_name" || true
  else
    incus_cmd list "$instance_name" --format=json >"$out_dir/$key-after-delete-list.stdout.log" 2>"$out_dir/$key-after-delete-list.stderr.log" || true
  fi

  python3 - "$out_dir/$key-cleanup.json" "$instance_name" "$existed_before" "$deleted" "$exists_after" <<'PY'
import datetime as dt
import json
import sys

path, instance_name, existed_before, deleted, exists_after = sys.argv[1:]
payload = {
    "instance": instance_name,
    "existed_before_cleanup": existed_before == "true",
    "deleted": deleted == "true",
    "exists_after_cleanup": exists_after == "true",
    "cleanup_completed_at": dt.datetime.now(dt.timezone.utc)
    .isoformat(timespec="milliseconds")
    .replace("+00:00", "Z"),
}
with open(path, "w", encoding="utf-8") as f:
    json.dump(payload, f, indent=2, sort_keys=True)
    f.write("\n")
PY

  if [ "$exists_after" = true ]; then
    return 1
  fi
}

cleanup_on_exit() {
  if [ "$CREATED_CLONE" -eq 1 ] || { [ "$CREATED_BASE" -eq 1 ] && instance_exists "$CLONE_INSTANCE"; }; then
    delete_instance_with_evidence "$CLONE_INSTANCE" "$EVIDENCE_DIR/trap-cleanup" "clone" || true
  fi
  if [ "$CREATED_BASE" -eq 1 ]; then
    delete_instance_with_evidence "$BASE_INSTANCE" "$EVIDENCE_DIR/trap-cleanup" "base" || true
  fi
}

on_exit() {
  local status=$?
  cleanup_on_exit
  if [ "$status" -ne 0 ]; then
    write_assertions >/dev/null 2>&1 || true
    printf 'prepared_incus_guest_lifecycle failed\n' >&2
    printf 'evidence: %s\n' "$EVIDENCE_DIR" >&2
    find "$EVIDENCE_DIR" -maxdepth 4 -type f -printf 'log: %p (%s bytes)\n' 2>/dev/null | sort >&2 || true
  fi
  exit "$status"
}

write_pool() {
  local base_artifact_id="incus-snapshot:$INCUS_PROJECT/$BASE_INSTANCE@$SNAPSHOT_NAME"
  local resource_id="incus-instance:$BASE_INSTANCE"
  python3 - "$POOL_JSON" "$run_id" "$INCUS_PROJECT" "$BASE_INSTANCE" "$SNAPSHOT_NAME" "$base_artifact_id" "$resource_id" "$SELECTED_INCUS_IMAGE_FINGERPRINT" "$SELECTED_IMAGE_JSON" <<'PY'
import json
import sys

(
    pool_path,
    run_id,
    project,
    base_instance,
    snapshot_name,
    base_artifact_id,
    resource_id,
    image_fingerprint,
    selected_image_path,
) = sys.argv[1:]

labels = {
    "backend": "incus",
    "os": "linux",
    "lifecycle": "snapshot-restore",
    "project": project,
    "base_instance": base_instance,
    "snapshot": snapshot_name,
    "image_fingerprint": image_fingerprint,
}
pool = {
    "run_id": run_id,
    "selected_image": selected_image_path,
    "guests": [
        {
            "guest_id": f"incus-{base_instance}",
            "base_artifact_id": base_artifact_id,
            "resource_id": resource_id,
            "labels": labels,
            "incus": {
                "project": project,
                "base_instance": base_instance,
                "snapshot": snapshot_name,
                "image_fingerprint": image_fingerprint,
            },
        }
    ],
}
with open(pool_path, "w", encoding="utf-8") as f:
    json.dump(pool, f, indent=2, sort_keys=True)
    f.write("\n")
PY
}

validate_selected_lease() {
  local worker_dir=$1
  local base_instance=$2
  local snapshot_name=$3
  local project=$4
  local expected_base_artifact_id="incus-snapshot:$project/$base_instance@$snapshot_name"
  local expected_resource_id="incus-instance:$base_instance"

  printf '%s\n' "$AH_PREPARED_GUEST_LABELS_JSON" >"$worker_dir/selected-labels.json"
  python3 - "$worker_dir/selected-labels.json" "$AH_PREPARED_GUEST_BASE_ARTIFACT_ID" "$AH_PREPARED_GUEST_RESOURCE_ID" "$expected_base_artifact_id" "$expected_resource_id" "$project" "$base_instance" "$snapshot_name" <<'PY'
import json
import sys

(
    labels_path,
    actual_base_artifact_id,
    actual_resource_id,
    expected_base_artifact_id,
    expected_resource_id,
    project,
    base_instance,
    snapshot_name,
) = sys.argv[1:]
with open(labels_path, "r", encoding="utf-8") as f:
    labels = json.load(f)

expected = {
    "backend": "incus",
    "os": "linux",
    "lifecycle": "snapshot-restore",
    "project": project,
    "base_instance": base_instance,
    "snapshot": snapshot_name,
}
failures = []
for key, value in expected.items():
    if labels.get(key) != value:
        failures.append(f"label {key}={labels.get(key)!r}, expected {value!r}")
if actual_base_artifact_id != expected_base_artifact_id:
    failures.append(
        f"base artifact {actual_base_artifact_id!r}, expected {expected_base_artifact_id!r}"
    )
if actual_resource_id != expected_resource_id:
    failures.append(f"resource {actual_resource_id!r}, expected {expected_resource_id!r}")
if failures:
    raise SystemExit("\n".join(failures))
PY
}

write_worker_summary() {
  local worker_dir=$1
  local restore_removed_mutation=$2
  local clone_started=$3
  local guest_validation_passed=$4
  local clone_deleted=$5
  local clone_readback=$6
  python3 - "$worker_dir/worker-summary.json" "$restore_removed_mutation" "$clone_started" "$guest_validation_passed" "$clone_deleted" "$clone_readback" "$AH_PREPARED_GUEST_LEASE_FILE" <<'PY'
import datetime as dt
import json
import sys

(
    path,
    restore_removed_mutation,
    clone_started,
    guest_validation_passed,
    clone_deleted,
    clone_readback,
    lease_file,
) = sys.argv[1:]
payload = {
    "restore_removed_mutation": restore_removed_mutation == "true",
    "disposable_clone_started": clone_started == "true",
    "guest_validation_passed": guest_validation_passed == "true",
    "clone_deleted": clone_deleted == "true",
    "clone_readback": clone_readback,
    "lease_file": lease_file,
    "worker_completed_at": dt.datetime.now(dt.timezone.utc)
    .isoformat(timespec="milliseconds")
    .replace("+00:00", "Z"),
}
with open(path, "w", encoding="utf-8") as f:
    json.dump(payload, f, indent=2, sort_keys=True)
    f.write("\n")
PY
}

lease_worker() {
  local worker_dir=$1
  local base_instance=$2
  local snapshot_name=$3
  local clone_instance=$4
  local project=$5
  local mutation_path=$6
  local clone_evidence_path=$7
  local expected_payload=$8
  INCUS_PROJECT="$project"

  mkdir -p "$worker_dir"
  cp "$AH_PREPARED_GUEST_LEASE_FILE" "$worker_dir/active-lease-during-worker.json"
  validate_selected_lease "$worker_dir" "$base_instance" "$snapshot_name" "$project"

  local restore_removed_mutation=false
  local clone_started=false
  local guest_validation_passed=false
  local clone_deleted=false
  local clone_readback=""

  trap 'delete_instance_with_evidence "$clone_instance" "$worker_dir/trap-cleanup" "clone" || true' EXIT

  run_incus_capture "$worker_dir" "base-mutate" exec "$base_instance" -- sh -lc "mkdir -p /root && printf '%s' '$expected_payload' > '$mutation_path'"
  run_incus_capture "$worker_dir" "base-mutation-present" exec "$base_instance" -- test -f "$mutation_path"
  stop_instance "$base_instance" "$worker_dir" "base-before-restore"
  run_incus_capture "$worker_dir" "base-snapshot-restore" snapshot restore "$base_instance" "$snapshot_name"
  run_incus_capture "$worker_dir" "base-start-after-restore" start "$base_instance"
  wait_exec_ready "$base_instance" "$worker_dir" "base-after-restore"
  inspect_instance "$worker_dir" "base-after-restore" "$base_instance"

  if run_incus_capture "$worker_dir" "base-mutation-absent-after-restore" exec "$base_instance" -- test ! -e "$mutation_path"; then
    restore_removed_mutation=true
  fi

  run_incus_capture "$worker_dir" "clone-copy-from-snapshot" copy "$base_instance/$snapshot_name" "$clone_instance"
  CREATED_CLONE=1
  inspect_instance "$worker_dir" "clone-created" "$clone_instance"
  run_incus_capture "$worker_dir" "clone-start" start "$clone_instance"
  wait_exec_ready "$clone_instance" "$worker_dir" "clone"
  inspect_instance "$worker_dir" "clone-started" "$clone_instance"
  clone_started=true

  if run_incus_capture "$worker_dir" "clone-basic-guest-validation" exec "$clone_instance" -- sh -lc 'set -eu; command -v sh; command -v cat; command -v test; uname -s; id -u'; then
    guest_validation_passed=true
  fi

  run_incus_capture "$worker_dir" "clone-write-read-evidence" exec "$clone_instance" -- sh -lc "printf '%s' '$expected_payload' > '$clone_evidence_path' && cat '$clone_evidence_path'"
  clone_readback=$(tr -d '\n' <"$worker_dir/clone-write-read-evidence.stdout.log")
  if [ "$clone_readback" != "$expected_payload" ]; then
    guest_validation_passed=false
  fi

  delete_instance_with_evidence "$clone_instance" "$worker_dir" "clone"
  CREATED_CLONE=0
  if ! instance_exists "$clone_instance"; then
    clone_deleted=true
  fi
  cp "$AH_PREPARED_GUEST_LEASE_FILE" "$worker_dir/lease-before-worker-exit.json"
  trap - EXIT

  write_worker_summary "$worker_dir" "$restore_removed_mutation" "$clone_started" "$guest_validation_passed" "$clone_deleted" "$clone_readback"

  if [ "$restore_removed_mutation" != true ] || [ "$clone_started" != true ] || [ "$guest_validation_passed" != true ] || [ "$clone_deleted" != true ]; then
    return 1
  fi
}

capture_base_delete_preconditions() {
  python3 - "$EVIDENCE_DIR/base-delete-preconditions.json" "$WORKER_DIR/clone-cleanup.json" "$STATE_DIR" "$CLONE_INSTANCE" <<'PY'
import glob
import json
import os
import sys
from pathlib import Path

path = Path(sys.argv[1])
worker_cleanup = Path(sys.argv[2])
state_dir = Path(sys.argv[3])
clone_instance = sys.argv[4]
archive_files = sorted(glob.glob(str(state_dir / "lease-archive" / "*.json")))
active_leases = sorted(glob.glob(str(state_dir / "leases" / "*.json")))
payload = {
    "worker_cleanup_evidence_exists": worker_cleanup.exists(),
    "archive_files": archive_files,
    "active_leases": active_leases,
    "clone_instance": clone_instance,
}
with path.open("w", encoding="utf-8") as f:
    json.dump(payload, f, indent=2, sort_keys=True)
    f.write("\n")

if not worker_cleanup.exists():
    raise SystemExit("base deletion precondition failed: worker cleanup evidence is missing")
if not archive_files:
    raise SystemExit("base deletion precondition failed: lease archive is missing")
if active_leases:
    raise SystemExit(f"base deletion precondition failed: active leases remain: {active_leases}")
PY
  if instance_exists "$CLONE_INSTANCE"; then
    printf 'base deletion precondition failed: clone still exists: %s\n' "$CLONE_INSTANCE" >&2
    exit 1
  fi
}

cleanup_base_after_lease() {
  capture_base_delete_preconditions
  delete_instance_with_evidence "$BASE_INSTANCE" "$EVIDENCE_DIR" "base"
  CREATED_BASE=0
}

write_assertions() {
  mkdir -p "$EVIDENCE_DIR"
  python3 - "$ASSERTIONS_JSON" "$EVIDENCE_DIR" "$DAEMON_PROBE_JSON" "$SELECTED_IMAGE_JSON" "$STATE_DIR" "$BASE_INSTANCE" "$CLONE_INSTANCE" <<'PY'
import glob
import json
import os
import sys
from pathlib import Path
from typing import Any

(
    assertions_path,
    evidence_dir,
    daemon_probe_path,
    selected_image_path,
    state_dir,
    base_instance,
    clone_instance,
) = sys.argv[1:]

evidence = Path(evidence_dir)
state = Path(state_dir)


def load_json(path: Path, default: Any) -> Any:
    try:
        with path.open("r", encoding="utf-8") as f:
            return json.load(f)
    except (FileNotFoundError, json.JSONDecodeError):
        return default


daemon_probe = load_json(Path(daemon_probe_path), {})
selected_image = load_json(Path(selected_image_path), {})
selected_image_metadata = selected_image.get("metadata") or {}
selected_image_override = selected_image.get("override")
default_image_came_from_cached_pool = bool(selected_image_override) or (
    selected_image.get("selected_from_cached_pool") is True
    and selected_image_metadata.get("cached") is True
)
base_launched = load_json(evidence / "base-launched.json", {})
snapshot_created = load_json(evidence / "snapshot-created.json", {})
worker_summary = load_json(evidence / "worker" / "worker-summary.json", {})
clone_cleanup = load_json(evidence / "worker" / "clone-cleanup.json", {})
base_cleanup = load_json(evidence / "base-cleanup.json", {})

archive_records = []
for path in sorted(glob.glob(str(state / "lease-archive" / "*.json"))):
    record = load_json(Path(path), {})
    record["_archive_path"] = path
    archive_records.append(record)
active_leases = sorted(glob.glob(str(state / "leases" / "*.json")))

lease_archive = archive_records[0] if archive_records else {}
cleanup_completed_at = clone_cleanup.get("cleanup_completed_at")
released_at = lease_archive.get("released_at")
cleanup_before_release = bool(
    cleanup_completed_at and released_at and cleanup_completed_at <= released_at
)

checks = {
    "daemon_reachable": daemon_probe.get("success") is True,
    "local_prepared_image_selected": selected_image.get("selected") is True
    and selected_image.get("local_selected") is True
    and selected_image_metadata.get("type") == "container"
    and default_image_came_from_cached_pool,
    "base_launched": base_launched.get("base_instance") == base_instance
    and base_launched.get("exec_ready") is True,
    "snapshot_created": snapshot_created.get("snapshot") is True,
    "restore_removed_mutation": worker_summary.get("restore_removed_mutation") is True,
    "disposable_clone_started": worker_summary.get("disposable_clone_started") is True,
    "guest_validation_passed": worker_summary.get("guest_validation_passed") is True,
    "cleanup_deleted_clone_base": clone_cleanup.get("exists_after_cleanup") is False
    and base_cleanup.get("exists_after_cleanup") is False,
    "lease_archived": bool(archive_records)
    and lease_archive.get("state") == "released"
    and lease_archive.get("command_exit_status") == 0
    and cleanup_before_release,
    "no_active_leases_remain": not active_leases,
}
failures = [name for name, passed in checks.items() if not passed]

payload = {
    "status": "passed" if not failures else "failed",
    "evidence_dir": evidence_dir,
    "base_instance": base_instance,
    "clone_instance": clone_instance,
    "archive_records": archive_records,
    "active_leases": active_leases,
    "cleanup_completed_before_lease_release": cleanup_before_release,
    "failures": failures,
    "checks": checks,
}
payload.update(checks)

with open(assertions_path, "w", encoding="utf-8") as f:
    json.dump(payload, f, indent=2, sort_keys=True)
    f.write("\n")

if failures:
    raise SystemExit("\n".join(failures))
PY
}

main() {
  if [ "${1:-}" = "--lease-worker" ]; then
    shift
    lease_worker "$@"
    return
  fi

  mkdir -p "$EVIDENCE_DIR" "$PROBE_DIR" "$STATE_DIR" "$WORKER_DIR"
  : >"$HOST_LOG"
  trap on_exit EXIT

  log "prepared Incus guest lifecycle evidence dir: $EVIDENCE_DIR"
  need python3
  need incus
  need flock
  need sed
  need tr

  log "probing Incus daemon"
  probe_incus_daemon

  if [ -z "$INCUS_PROJECT" ]; then
    INCUS_PROJECT=$(incus project get-current)
  fi
  printf '%s\n' "$INCUS_PROJECT" >"$EVIDENCE_DIR/incus-project.txt"

  log "selecting local cached Incus container image"
  select_local_image

  assert_instance_absent "$BASE_INSTANCE"
  assert_instance_absent "$CLONE_INSTANCE"

  log "initializing base instance $BASE_INSTANCE from $SELECTED_INCUS_IMAGE_REF"
  run_incus_capture "$EVIDENCE_DIR" "base-init" init "$SELECTED_INCUS_IMAGE_REF" "$BASE_INSTANCE"
  CREATED_BASE=1
  inspect_instance "$EVIDENCE_DIR" "base-initialized" "$BASE_INSTANCE"

  log "starting base instance"
  run_incus_capture "$EVIDENCE_DIR" "base-start" start "$BASE_INSTANCE"
  wait_exec_ready "$BASE_INSTANCE" "$EVIDENCE_DIR" "base"
  inspect_instance "$EVIDENCE_DIR" "base-started" "$BASE_INSTANCE"
  python3 - "$EVIDENCE_DIR/base-launched.json" "$BASE_INSTANCE" "$SELECTED_INCUS_IMAGE_REF" "$SELECTED_INCUS_IMAGE_FINGERPRINT" <<'PY'
import datetime as dt
import json
import sys

path, base_instance, image_ref, fingerprint = sys.argv[1:]
payload = {
    "base_instance": base_instance,
    "image_ref": image_ref,
    "image_fingerprint": fingerprint,
    "exec_ready": True,
    "launched_at": dt.datetime.now(dt.timezone.utc)
    .isoformat(timespec="milliseconds")
    .replace("+00:00", "Z"),
}
with open(path, "w", encoding="utf-8") as f:
    json.dump(payload, f, indent=2, sort_keys=True)
    f.write("\n")
PY

  log "creating base snapshot $SNAPSHOT_NAME"
  stop_instance "$BASE_INSTANCE" "$EVIDENCE_DIR" "base-before-snapshot"
  run_incus_capture "$EVIDENCE_DIR" "snapshot-create" snapshot create "$BASE_INSTANCE" "$SNAPSHOT_NAME"
  run_incus_capture "$EVIDENCE_DIR" "base-info-after-snapshot" info "$BASE_INSTANCE"
  python3 - "$EVIDENCE_DIR/snapshot-created.json" "$BASE_INSTANCE" "$SNAPSHOT_NAME" <<'PY'
import datetime as dt
import json
import sys

path, base_instance, snapshot_name = sys.argv[1:]
payload = {
    "base_instance": base_instance,
    "snapshot_name": snapshot_name,
    "snapshot": True,
    "created_at": dt.datetime.now(dt.timezone.utc)
    .isoformat(timespec="milliseconds")
    .replace("+00:00", "Z"),
}
with open(path, "w", encoding="utf-8") as f:
    json.dump(payload, f, indent=2, sort_keys=True)
    f.write("\n")
PY
  run_incus_capture "$EVIDENCE_DIR" "base-start-after-snapshot" start "$BASE_INSTANCE"
  wait_exec_ready "$BASE_INSTANCE" "$EVIDENCE_DIR" "base-after-snapshot"

  log "writing prepared Incus lease pool"
  write_pool

  log "running leased Incus restore/clone lifecycle worker"
  local lease_status=0
  set +e
  AH_PREPARED_GUEST_HEARTBEAT_INTERVAL=0.25 \
    AH_PREPARED_INCUS_LIFECYCLE_RUN_ID="$run_id" \
    "$LEASE_HELPER" \
    --pool "$POOL_JSON" \
    --state-dir "$STATE_DIR" \
    --run-id "$run_id-incus" \
    --require backend=incus \
    --require os=linux \
    --require lifecycle=snapshot-restore \
    -- "$0" --lease-worker "$WORKER_DIR" "$BASE_INSTANCE" "$SNAPSHOT_NAME" "$CLONE_INSTANCE" "$INCUS_PROJECT" "$MUTATION_PATH" "$CLONE_EVIDENCE_PATH" "$run_id" \
    >"$EVIDENCE_DIR/lease.stdout.log" \
    2>"$EVIDENCE_DIR/lease.stderr.log"
  lease_status=$?
  set -e
  printf '%s\n' "$lease_status" >"$EVIDENCE_DIR/lease-status.txt"
  if [ "$lease_status" -ne 0 ]; then
    write_assertions >/dev/null 2>&1 || true
    exit "$lease_status"
  fi

  log "deleting base instance after lease cleanup evidence"
  cleanup_base_after_lease

  write_assertions

  trap - EXIT
  printf 'prepared_incus_guest_lifecycle passed\n'
  printf 'evidence: %s\n' "$EVIDENCE_DIR"
}

main "$@"
