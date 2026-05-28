#!/usr/bin/env bash
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

set -euo pipefail

SCRIPT_DIR=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)
REPO_ROOT=$(cd "$SCRIPT_DIR/../.." && pwd)
LEASE_HELPER="$REPO_ROOT/tests/prepared-guest-leases/with-prepared-guest-lease.sh"

SCRIPT_NAME=$(basename "$0")
KEEP_BASE=false
ENV_FILE="${AH_PREPARED_INCUS_SNAPSHOT_ENV_FILE:-}"

usage() {
  cat >&2 <<USAGE
usage: $SCRIPT_NAME [--keep] [env-file]

  --keep    Preserve the generated base instance and snapshot after validation.
USAGE
}

if [ "${1:-}" != "--lease-worker" ]; then
  while [ "$#" -gt 0 ]; do
    case "$1" in
    --keep)
      KEEP_BASE=true
      shift
      ;;
    -h | --help)
      usage
      exit 0
      ;;
    *)
      if [ -n "$ENV_FILE" ]; then
        usage
        printf '%s: unexpected argument: %s\n' "$SCRIPT_NAME" "$1" >&2
        exit 2
      fi
      ENV_FILE=$1
      shift
      ;;
    esac
  done
fi

validation_run_id="$(date -u +%Y%m%dT%H%M%SZ)-$$"
EVIDENCE_DIR="$REPO_ROOT/target/test-logs/prepared-incus-snapshot-recipe-validation/$validation_run_id"
VALIDATION_DIR=""
PROBE_DIR=""
HOST_LOG=""
STATE_DIR=""
WORKER_DIR=""
SUMMARY_JSON=""
ASSERTIONS_JSON=""
DAEMON_PROBE_JSON=""
ENV_LOADED_JSON=""
PREPARE_RECORD_JSON=""
SELECTED_IMAGE_JSON=""

RUN_ID=""
INCUS_PROJECT=""
BASE_INSTANCE=""
SNAPSHOT_NAME=""
CLONE_INSTANCE=""
BASE_ARTIFACT_ID=""
RESOURCE_ID=""
SELECTED_INCUS_IMAGE_REF=""
SOURCE_IMAGE_FINGERPRINT=""
RECIPE_HASH=""
RECIPE_FINGERPRINT=""
GENERATED_AT=""
MARKER_PATH=""
POOL_JSON=""

refresh_paths() {
  VALIDATION_DIR="$EVIDENCE_DIR/validation"
  PROBE_DIR="$VALIDATION_DIR/probes"
  HOST_LOG="$VALIDATION_DIR/host.log"
  STATE_DIR="$VALIDATION_DIR/lease-state"
  WORKER_DIR="$VALIDATION_DIR/worker"
  SUMMARY_JSON="$VALIDATION_DIR/validation-summary.json"
  ASSERTIONS_JSON="$VALIDATION_DIR/assertions.json"
  DAEMON_PROBE_JSON="$VALIDATION_DIR/daemon-probe.json"
  ENV_LOADED_JSON="$VALIDATION_DIR/env-loaded.json"
  PREPARE_RECORD_JSON="$EVIDENCE_DIR/prepare-record.json"
  SELECTED_IMAGE_JSON="$EVIDENCE_DIR/selected-image.json"
}

init_evidence() {
  refresh_paths
  mkdir -p "$VALIDATION_DIR" "$PROBE_DIR" "$STATE_DIR" "$WORKER_DIR"
  : >"$HOST_LOG"
}

log() {
  printf '%s %s\n' "$(date -u +%Y-%m-%dT%H:%M:%SZ)" "$*" >>"$HOST_LOG"
}

need() {
  if ! command -v "$1" >/dev/null 2>&1; then
    log "missing required command: $1"
    printf '%s: missing required command: %s\n' "$SCRIPT_NAME" "$1" >&2
    exit 1
  fi
}

now_utc() {
  date -u +%Y-%m-%dT%H:%M:%SZ
}

incus_cmd() {
  incus --project "$INCUS_PROJECT" "$@"
}

run_capture() {
  local out_dir=$1
  local key=$2
  shift 2
  mkdir -p "$out_dir"
  "$@" >"$out_dir/$key.stdout.log" 2>"$out_dir/$key.stderr.log"
}

run_incus_capture() {
  local out_dir=$1
  local key=$2
  shift 2
  mkdir -p "$out_dir"
  incus_cmd "$@" >"$out_dir/$key.stdout.log" 2>"$out_dir/$key.stderr.log"
}

is_generated_base_name() {
  case "$1" in
  ah-prepared-incus-base-*) return 0 ;;
  *) return 1 ;;
  esac
}

is_generated_clone_name() {
  case "$1" in
  ah-prepared-incus-clone-*) return 0 ;;
  *) return 1 ;;
  esac
}

is_generated_snapshot_name() {
  case "$1" in
  prepared-snapshot-*) return 0 ;;
  *) return 1 ;;
  esac
}

is_generated_instance_name() {
  is_generated_base_name "$1" || is_generated_clone_name "$1"
}

validate_generated_names() {
  if ! is_generated_base_name "$BASE_INSTANCE"; then
    printf '%s: refusing non-generated base instance name: %s\n' "$SCRIPT_NAME" "$BASE_INSTANCE" >&2
    exit 1
  fi
  if ! is_generated_clone_name "$CLONE_INSTANCE"; then
    printf '%s: refusing non-generated clone instance name: %s\n' "$SCRIPT_NAME" "$CLONE_INSTANCE" >&2
    exit 1
  fi
  if ! is_generated_snapshot_name "$SNAPSHOT_NAME"; then
    printf '%s: refusing non-generated snapshot name: %s\n' "$SCRIPT_NAME" "$SNAPSHOT_NAME" >&2
    exit 1
  fi
}

load_env() {
  if [ -z "$ENV_FILE" ]; then
    printf '%s: env file is required\n' "$SCRIPT_NAME" >&2
    exit 2
  fi
  if [ ! -f "$ENV_FILE" ]; then
    printf '%s: env file does not exist: %s\n' "$SCRIPT_NAME" "$ENV_FILE" >&2
    exit 2
  fi

  # shellcheck source=/dev/null
  source "$ENV_FILE"

  local required=(
    AH_PREPARED_INCUS_SNAPSHOT_RUN_ID
    AH_PREPARED_INCUS_SNAPSHOT_EVIDENCE_DIR
    AH_PREPARED_INCUS_PROJECT
    AH_PREPARED_INCUS_BASE_INSTANCE
    AH_PREPARED_INCUS_SNAPSHOT_NAME
    AH_PREPARED_INCUS_CLONE_INSTANCE
    AH_PREPARED_INCUS_BASE_ARTIFACT_ID
    AH_PREPARED_INCUS_RESOURCE_ID
    AH_PREPARED_INCUS_IMAGE_REF
    AH_PREPARED_INCUS_SOURCE_IMAGE_FINGERPRINT
    AH_PREPARED_INCUS_RECIPE_HASH
    AH_PREPARED_INCUS_RECIPE_FINGERPRINT
    AH_PREPARED_INCUS_GENERATED_AT
    AH_PREPARED_INCUS_MARKER_PATH
    AH_PREPARED_INCUS_POOL_FILE
  )
  local missing=()
  local name
  for name in "${required[@]}"; do
    if [ -z "${!name:-}" ]; then
      missing+=("$name")
    fi
  done
  if [ "${#missing[@]}" -gt 0 ]; then
    printf '%s: env file is missing required variables: %s\n' "$SCRIPT_NAME" "${missing[*]}" >&2
    exit 2
  fi

  RUN_ID="$AH_PREPARED_INCUS_SNAPSHOT_RUN_ID"
  EVIDENCE_DIR="$AH_PREPARED_INCUS_SNAPSHOT_EVIDENCE_DIR"
  INCUS_PROJECT="$AH_PREPARED_INCUS_PROJECT"
  BASE_INSTANCE="$AH_PREPARED_INCUS_BASE_INSTANCE"
  SNAPSHOT_NAME="$AH_PREPARED_INCUS_SNAPSHOT_NAME"
  CLONE_INSTANCE="$AH_PREPARED_INCUS_CLONE_INSTANCE"
  BASE_ARTIFACT_ID="$AH_PREPARED_INCUS_BASE_ARTIFACT_ID"
  RESOURCE_ID="$AH_PREPARED_INCUS_RESOURCE_ID"
  SELECTED_INCUS_IMAGE_REF="$AH_PREPARED_INCUS_IMAGE_REF"
  SOURCE_IMAGE_FINGERPRINT="$AH_PREPARED_INCUS_SOURCE_IMAGE_FINGERPRINT"
  RECIPE_HASH="$AH_PREPARED_INCUS_RECIPE_HASH"
  RECIPE_FINGERPRINT="$AH_PREPARED_INCUS_RECIPE_FINGERPRINT"
  GENERATED_AT="$AH_PREPARED_INCUS_GENERATED_AT"
  MARKER_PATH="$AH_PREPARED_INCUS_MARKER_PATH"
  POOL_JSON="$AH_PREPARED_INCUS_POOL_FILE"

  init_evidence
  python3 - "$ENV_LOADED_JSON" "$ENV_FILE" "$RUN_ID" "$EVIDENCE_DIR" "$INCUS_PROJECT" "$BASE_INSTANCE" "$SNAPSHOT_NAME" "$CLONE_INSTANCE" "$BASE_ARTIFACT_ID" "$RESOURCE_ID" "$POOL_JSON" "$KEEP_BASE" <<'PY'
import json
import sys

(
    path,
    env_file,
    run_id,
    evidence_dir,
    project,
    base_instance,
    snapshot_name,
    clone_instance,
    base_artifact_id,
    resource_id,
    pool_file,
    keep_base,
) = sys.argv[1:]
payload = {
    "valid": True,
    "env_file": env_file,
    "run_id": run_id,
    "evidence_dir": evidence_dir,
    "project": project,
    "base_instance": base_instance,
    "snapshot_name": snapshot_name,
    "clone_instance": clone_instance,
    "base_artifact_id": base_artifact_id,
    "resource_id": resource_id,
    "pool_file": pool_file,
    "keep_base": keep_base == "true",
}
with open(path, "w", encoding="utf-8") as f:
    json.dump(payload, f, indent=2, sort_keys=True)
    f.write("\n")
PY
}

probe_incus_daemon() {
  local selected_key=""
  local selected_stdout=""
  local selected_stderr=""
  local status=1

  set +e
  run_capture "$PROBE_DIR" "incus-project-list" incus project list --format=json
  status=$?
  set -e
  if [ "$status" -eq 0 ]; then
    selected_key="incus_project_list"
    selected_stdout="probes/incus-project-list.stdout.log"
    selected_stderr="probes/incus-project-list.stderr.log"
  else
    set +e
    run_capture "$PROBE_DIR" "incus-info-json" incus info --format json
    status=$?
    set -e
    if [ "$status" -eq 0 ]; then
      selected_key="incus_info_json"
      selected_stdout="probes/incus-info-json.stdout.log"
      selected_stderr="probes/incus-info-json.stderr.log"
    else
      set +e
      run_capture "$PROBE_DIR" "incus-info-plain" incus info
      status=$?
      set -e
      if [ "$status" -eq 0 ]; then
        selected_key="incus_info_plain"
        selected_stdout="probes/incus-info-plain.stdout.log"
        selected_stderr="probes/incus-info-plain.stderr.log"
      fi
    fi
  fi

  python3 - "$DAEMON_PROBE_JSON" "$status" "$selected_key" "$selected_stdout" "$selected_stderr" <<'PY'
import json
import sys

path, status, selected_key, selected_stdout, selected_stderr = sys.argv[1:]
status_code = int(status)
payload = {
    "success": status_code == 0,
    "selected_command_key": selected_key or None,
    "stdout_log": selected_stdout or None,
    "stderr_log": selected_stderr or None,
    "attempted_command_keys": [
        "incus_project_list",
        "incus_info_json",
        "incus_info_plain",
    ],
}
if status_code != 0:
    payload["failure_reason"] = "Incus daemon is not reachable"
with open(path, "w", encoding="utf-8") as f:
    json.dump(payload, f, indent=2, sort_keys=True)
    f.write("\n")
PY

  if [ "$status" -ne 0 ]; then
    printf '%s: Incus daemon is not reachable; see %s\n' "$SCRIPT_NAME" "$DAEMON_PROBE_JSON" >&2
    exit 1
  fi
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

snapshot_exists() {
  local instance_name=$1
  local snapshot_name=$2
  local list_json
  list_json=$(mktemp)
  if ! incus_cmd snapshot list "$instance_name" --format=json >"$list_json" 2>/dev/null; then
    rm -f "$list_json"
    return 2
  fi
  python3 - "$list_json" "$snapshot_name" <<'PY'
import json
import sys

with open(sys.argv[1], "r", encoding="utf-8") as f:
    snapshots = json.load(f)
needle = sys.argv[2]
raise SystemExit(0 if any(item.get("name") == needle for item in snapshots) else 1)
PY
  local status=$?
  rm -f "$list_json"
  return "$status"
}

assert_instance_absent() {
  local instance_name=$1
  if instance_exists "$instance_name"; then
    printf '%s: refusing to reuse existing Incus instance: %s\n' "$SCRIPT_NAME" "$instance_name" >&2
    exit 1
  fi
}

write_presence_record() {
  local out_json="$VALIDATION_DIR/base-snapshot-presence.json"
  local base_exists=false
  local snap_exists=false

  if instance_exists "$BASE_INSTANCE"; then
    base_exists=true
    run_incus_capture "$VALIDATION_DIR" "base-config-before-validation" config show "$BASE_INSTANCE"
  fi
  if [ "$base_exists" = true ] && snapshot_exists "$BASE_INSTANCE" "$SNAPSHOT_NAME"; then
    snap_exists=true
    run_incus_capture "$VALIDATION_DIR" "snapshot-show-before-validation" snapshot show "$BASE_INSTANCE" "$SNAPSHOT_NAME"
    run_incus_capture "$VALIDATION_DIR" "snapshot-config-before-validation" config show "$BASE_INSTANCE/$SNAPSHOT_NAME"
  fi

  python3 - "$out_json" "$BASE_INSTANCE" "$SNAPSHOT_NAME" "$base_exists" "$snap_exists" <<'PY'
import json
import sys

path, base_instance, snapshot_name, base_exists, snapshot_exists = sys.argv[1:]
payload = {
    "base_instance": base_instance,
    "snapshot_name": snapshot_name,
    "base_instance_exists": base_exists == "true",
    "snapshot_exists": snapshot_exists == "true",
}
with open(path, "w", encoding="utf-8") as f:
    json.dump(payload, f, indent=2, sort_keys=True)
    f.write("\n")
PY

  if [ "$base_exists" != true ] || [ "$snap_exists" != true ]; then
    printf '%s: prepared base or snapshot is missing; see %s\n' "$SCRIPT_NAME" "$out_json" >&2
    exit 1
  fi
}

validate_prepare_record() {
  python3 - "$VALIDATION_DIR/prepare-record-validation.json" "$PREPARE_RECORD_JSON" "$SELECTED_IMAGE_JSON" "$RUN_ID" "$BASE_INSTANCE" "$SNAPSHOT_NAME" "$BASE_ARTIFACT_ID" "$RESOURCE_ID" "$SOURCE_IMAGE_FINGERPRINT" "$RECIPE_HASH" "$RECIPE_FINGERPRINT" "$EVIDENCE_DIR" <<'PY'
import json
import sys
from pathlib import Path

(
    out_path,
    prepare_record_path,
    selected_image_path,
    run_id,
    base_instance,
    snapshot_name,
    base_artifact_id,
    resource_id,
    source_image_fingerprint,
    recipe_hash,
    recipe_fingerprint,
    evidence_dir,
) = sys.argv[1:]

failures: list[str] = []

def load_json(path: str) -> dict:
    try:
        with open(path, "r", encoding="utf-8") as f:
            value = json.load(f)
    except FileNotFoundError:
        failures.append(f"missing JSON file: {path}")
        return {}
    if not isinstance(value, dict):
        failures.append(f"JSON file is not an object: {path}")
        return {}
    return value

record = load_json(prepare_record_path)
selected = load_json(selected_image_path)
selected_metadata = selected.get("metadata") if isinstance(selected.get("metadata"), dict) else {}

expected_record = {
    "run_id": run_id,
    "base_instance": base_instance,
    "snapshot_name": snapshot_name,
    "base_artifact_id": base_artifact_id,
    "resource_id": resource_id,
    "recipe_hash": recipe_hash,
    "recipe_fingerprint": recipe_fingerprint,
    "evidence_dir": evidence_dir,
}
for key, expected in expected_record.items():
    if record.get(key) != expected:
        failures.append(f"prepare-record {key}={record.get(key)!r}, expected {expected!r}")

if selected.get("selected") is not True:
    failures.append("selected-image.json does not mark an image as selected")
if selected.get("fingerprint") != source_image_fingerprint:
    failures.append(
        f"selected image fingerprint={selected.get('fingerprint')!r}, expected {source_image_fingerprint!r}"
    )
if selected.get("local_cached_selected") is not True:
    failures.append("selected-image.json does not prove a local cached image was selected")
if selected_metadata.get("cached") is not True:
    failures.append("selected image metadata is not cached=true")
if selected_metadata.get("type") != "container":
    failures.append(f"selected image type={selected_metadata.get('type')!r}, expected 'container'")

payload = {
    "valid": not failures,
    "failures": failures,
    "prepare_record": str(Path(prepare_record_path)),
    "selected_image": str(Path(selected_image_path)),
}
with open(out_path, "w", encoding="utf-8") as f:
    json.dump(payload, f, indent=2, sort_keys=True)
    f.write("\n")

if failures:
    raise SystemExit("\n".join(failures))
PY
}

validate_metadata() {
  local target=$1
  local kind=$2
  local out_json=$3

  python3 - "$out_json" "$INCUS_PROJECT" "$target" "$kind" "$SOURCE_IMAGE_FINGERPRINT" "$RECIPE_FINGERPRINT" "$RECIPE_HASH" "$GENERATED_AT" "$BASE_ARTIFACT_ID" "$EVIDENCE_DIR" "$MARKER_PATH" "$RUN_ID" <<'PY'
import json
import subprocess
import sys

(
    out_path,
    project,
    target,
    kind,
    source_image_fingerprint,
    recipe_fingerprint,
    recipe_hash,
    generated_at,
    base_artifact_id,
    evidence_dir,
    marker_path,
    run_id,
) = sys.argv[1:]

expected = {
    "user.agent-harbor.source-image-fingerprint": source_image_fingerprint,
    "user.agent-harbor.recipe-fingerprint": recipe_fingerprint,
    "user.agent-harbor.recipe-hash": recipe_hash,
    "user.agent-harbor.generated-at": generated_at,
    "user.agent-harbor.base-artifact-id": base_artifact_id,
    "user.agent-harbor.evidence-dir": evidence_dir,
    "user.agent-harbor.prepared-marker-path": marker_path,
    "user.agent-harbor.run-id": run_id,
}

actual: dict[str, str] = {}
failures: list[str] = []
for key, expected_value in expected.items():
    command = ["incus", "--project", project, "config", "get", target, key]
    output = subprocess.run(command, capture_output=True, check=False, text=True)
    value = output.stdout.rstrip("\n")
    actual[key] = value
    if output.returncode != 0:
        failures.append(
            f"{target} {key} config get failed with status {output.returncode}: {output.stderr.strip()}"
        )
    elif value != expected_value:
        failures.append(f"{target} {key}={value!r}, expected {expected_value!r}")

payload = {
    "kind": kind,
    "target": target,
    "expected": expected,
    "actual": actual,
    "valid": not failures,
    "failures": failures,
}
with open(out_path, "w", encoding="utf-8") as f:
    json.dump(payload, f, indent=2, sort_keys=True)
    f.write("\n")

if failures:
    raise SystemExit("\n".join(failures))
PY
}

delete_instance_with_evidence() {
  local instance_name=$1
  local out_dir=$2
  local key=$3
  mkdir -p "$out_dir"

  if ! is_generated_instance_name "$instance_name"; then
    printf '%s: refusing to clean non-generated Incus instance name: %s\n' "$SCRIPT_NAME" "$instance_name" >&2
    return 1
  fi

  local existed_before=false
  local deleted=false
  local exists_after=false

  if instance_exists "$instance_name"; then
    existed_before=true
    incus_cmd config show "$instance_name" >"$out_dir/$key-before-delete-config.stdout.log" 2>"$out_dir/$key-before-delete-config.stderr.log" || true
    if incus_cmd delete "$instance_name" --force >"$out_dir/$key-delete.stdout.log" 2>"$out_dir/$key-delete.stderr.log"; then
      deleted=true
    fi
  else
    incus_cmd list "$instance_name" --format=json >"$out_dir/$key-before-delete-list.stdout.log" 2>"$out_dir/$key-before-delete-list.stderr.log" || true
  fi

  if instance_exists "$instance_name"; then
    exists_after=true
    incus_cmd config show "$instance_name" >"$out_dir/$key-after-delete-config.stdout.log" 2>"$out_dir/$key-after-delete-config.stderr.log" || true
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
  for attempt in $(seq 1 90); do
    printf '%s attempt=%s\n' "$(now_utc)" "$attempt" >>"$attempts_log"
    if incus_cmd exec "$instance_name" -- true >>"$stdout_log" 2>>"$stderr_log"; then
      printf '%s ready_after_attempt=%s\n' "$(now_utc)" "$attempt" >>"$attempts_log"
      return 0
    fi
    sleep 1
  done

  return 1
}

validate_selected_lease() {
  local worker_dir=$1
  local expected_base_artifact_id=$2
  local expected_resource_id=$3
  local project=$4
  local base_instance=$5
  local snapshot_name=$6

  printf '%s\n' "$AH_PREPARED_GUEST_LABELS_JSON" >"$worker_dir/selected-labels.json"
  python3 - "$worker_dir/lease-selection.json" "$worker_dir/selected-labels.json" "$AH_PREPARED_GUEST_BASE_ARTIFACT_ID" "$AH_PREPARED_GUEST_RESOURCE_ID" "$expected_base_artifact_id" "$expected_resource_id" "$project" "$base_instance" "$snapshot_name" "$RECIPE_FINGERPRINT" "$SOURCE_IMAGE_FINGERPRINT" <<'PY'
import json
import sys

(
    out_path,
    labels_path,
    actual_base_artifact_id,
    actual_resource_id,
    expected_base_artifact_id,
    expected_resource_id,
    project,
    base_instance,
    snapshot_name,
    recipe_fingerprint,
    source_image_fingerprint,
) = sys.argv[1:]
with open(labels_path, "r", encoding="utf-8") as f:
    labels = json.load(f)

expected_labels = {
    "backend": "incus",
    "os": "linux",
    "lifecycle": "snapshot-restore",
    "artifact_kind": "prepared-incus-snapshot",
    "project": project,
    "base_instance": base_instance,
    "snapshot": snapshot_name,
    "recipe_fingerprint": recipe_fingerprint,
    "source_image_fingerprint": source_image_fingerprint,
}
failures = []
for key, expected in expected_labels.items():
    if labels.get(key) != expected:
        failures.append(f"label {key}={labels.get(key)!r}, expected {expected!r}")
if actual_base_artifact_id != expected_base_artifact_id:
    failures.append(
        f"base artifact {actual_base_artifact_id!r}, expected {expected_base_artifact_id!r}"
    )
if actual_resource_id != expected_resource_id:
    failures.append(f"resource {actual_resource_id!r}, expected {expected_resource_id!r}")

payload = {
    "valid": not failures,
    "failures": failures,
    "labels": labels,
    "actual_base_artifact_id": actual_base_artifact_id,
    "actual_resource_id": actual_resource_id,
    "expected_base_artifact_id": expected_base_artifact_id,
    "expected_resource_id": expected_resource_id,
}
with open(out_path, "w", encoding="utf-8") as f:
    json.dump(payload, f, indent=2, sort_keys=True)
    f.write("\n")
if failures:
    raise SystemExit("\n".join(failures))
PY
}

validate_marker() {
  local marker_json=$1
  local out_json=$2

  python3 - "$out_json" "$marker_json" "$RUN_ID" "$GENERATED_AT" "$BASE_ARTIFACT_ID" "$SOURCE_IMAGE_FINGERPRINT" "$RECIPE_HASH" "$RECIPE_FINGERPRINT" "$EVIDENCE_DIR" "$MARKER_PATH" <<'PY'
import json
import sys

(
    out_path,
    marker_path_on_host,
    run_id,
    generated_at,
    base_artifact_id,
    source_image_fingerprint,
    recipe_hash,
    recipe_fingerprint,
    evidence_dir,
    marker_path_in_guest,
) = sys.argv[1:]

with open(marker_path_on_host, "r", encoding="utf-8") as f:
    marker = json.load(f)

expected = {
    "schema": "agent-harbor.prepared-incus-snapshot.marker.v1",
    "run_id": run_id,
    "generated_at": generated_at,
    "base_artifact_id": base_artifact_id,
    "source_image_fingerprint": source_image_fingerprint,
    "recipe_hash": recipe_hash,
    "recipe_fingerprint": recipe_fingerprint,
    "evidence_dir": evidence_dir,
    "marker_path": marker_path_in_guest,
}
failures = []
for key, expected_value in expected.items():
    if marker.get(key) != expected_value:
        failures.append(f"marker {key}={marker.get(key)!r}, expected {expected_value!r}")

payload = {
    "valid": not failures,
    "failures": failures,
    "expected": expected,
    "actual": marker,
}
with open(out_path, "w", encoding="utf-8") as f:
    json.dump(payload, f, indent=2, sort_keys=True)
    f.write("\n")
if failures:
    raise SystemExit("\n".join(failures))
PY
}

write_worker_summary() {
  local worker_dir=$1
  local clone_started=$2
  local clone_metadata_valid=$3
  local guest_commands_passed=$4
  local marker_valid=$5
  local clone_deleted=$6

  python3 - "$worker_dir/worker-summary.json" "$clone_started" "$clone_metadata_valid" "$guest_commands_passed" "$marker_valid" "$clone_deleted" "$AH_PREPARED_GUEST_LEASE_FILE" <<'PY'
import datetime as dt
import json
import sys

(
    path,
    clone_started,
    clone_metadata_valid,
    guest_commands_passed,
    marker_valid,
    clone_deleted,
    lease_file,
) = sys.argv[1:]
payload = {
    "disposable_clone_started": clone_started == "true",
    "clone_metadata_valid": clone_metadata_valid == "true",
    "guest_commands_passed": guest_commands_passed == "true",
    "prepared_marker_valid": marker_valid == "true",
    "clone_deleted": clone_deleted == "true",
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
  local project=$2
  local base_instance=$3
  local snapshot_name=$4
  local clone_instance=$5
  local base_artifact_id=$6
  local resource_id=$7
  local source_image_fingerprint=$8
  local recipe_hash=$9
  local recipe_fingerprint=${10}
  local generated_at=${11}
  local evidence_dir=${12}
  local marker_path=${13}
  local run_id=${14}

  INCUS_PROJECT="$project"
  BASE_INSTANCE="$base_instance"
  SNAPSHOT_NAME="$snapshot_name"
  CLONE_INSTANCE="$clone_instance"
  BASE_ARTIFACT_ID="$base_artifact_id"
  RESOURCE_ID="$resource_id"
  SOURCE_IMAGE_FINGERPRINT="$source_image_fingerprint"
  RECIPE_HASH="$recipe_hash"
  RECIPE_FINGERPRINT="$recipe_fingerprint"
  GENERATED_AT="$generated_at"
  EVIDENCE_DIR="$evidence_dir"
  MARKER_PATH="$marker_path"
  RUN_ID="$run_id"

  mkdir -p "$worker_dir"
  cp "$AH_PREPARED_GUEST_LEASE_FILE" "$worker_dir/active-lease-during-worker.json"
  validate_selected_lease "$worker_dir" "$base_artifact_id" "$resource_id" "$project" "$base_instance" "$snapshot_name"

  local clone_started=false
  local clone_metadata_valid=false
  local guest_commands_passed=false
  local marker_valid=false
  local clone_deleted=false

  trap 'delete_instance_with_evidence "$clone_instance" "$worker_dir/trap-cleanup" "clone" || true' EXIT

  assert_instance_absent "$clone_instance"
  run_incus_capture "$worker_dir" "clone-copy-from-snapshot" copy "$base_instance/$snapshot_name" "$clone_instance"
  run_incus_capture "$worker_dir" "clone-config-after-copy" config show "$clone_instance"
  run_incus_capture "$worker_dir" "clone-start" start "$clone_instance"
  wait_exec_ready "$clone_instance" "$worker_dir" "clone"
  run_incus_capture "$worker_dir" "clone-config-started" config show "$clone_instance"
  clone_started=true

  if validate_metadata "$clone_instance" "clone" "$worker_dir/clone-metadata.json"; then
    clone_metadata_valid=true
  fi

  if run_incus_capture "$worker_dir" "clone-basic-guest-validation" exec "$clone_instance" -- sh -lc "set -eu; test -f '$marker_path'; command -v sh; command -v cat; command -v test; uname -s; id -u"; then
    guest_commands_passed=true
  fi

  if run_incus_capture "$worker_dir" "clone-file-pull-marker" file pull "$clone_instance$marker_path" "$worker_dir/clone-marker.json"; then
    if validate_marker "$worker_dir/clone-marker.json" "$worker_dir/marker-validation.json"; then
      marker_valid=true
    fi
  fi

  delete_instance_with_evidence "$clone_instance" "$worker_dir" "clone"
  if ! instance_exists "$clone_instance"; then
    clone_deleted=true
  fi
  cp "$AH_PREPARED_GUEST_LEASE_FILE" "$worker_dir/lease-before-worker-exit.json"
  trap - EXIT

  write_worker_summary "$worker_dir" "$clone_started" "$clone_metadata_valid" "$guest_commands_passed" "$marker_valid" "$clone_deleted"

  if [ "$clone_started" != true ] || [ "$clone_metadata_valid" != true ] || [ "$guest_commands_passed" != true ] || [ "$marker_valid" != true ] || [ "$clone_deleted" != true ]; then
    return 1
  fi
}

capture_base_delete_preconditions() {
  python3 - "$VALIDATION_DIR/base-delete-preconditions.json" "$WORKER_DIR/clone-cleanup.json" "$STATE_DIR" "$CLONE_INSTANCE" <<'PY'
import glob
import json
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
    printf '%s: base deletion precondition failed: clone still exists: %s\n' "$SCRIPT_NAME" "$CLONE_INSTANCE" >&2
    exit 1
  fi
}

write_base_keep_record() {
  local base_exists=false
  local snap_exists=false
  if instance_exists "$BASE_INSTANCE"; then
    base_exists=true
  fi
  if [ "$base_exists" = true ] && snapshot_exists "$BASE_INSTANCE" "$SNAPSHOT_NAME"; then
    snap_exists=true
  fi
  python3 - "$VALIDATION_DIR/base-keep.json" "$BASE_INSTANCE" "$SNAPSHOT_NAME" "$base_exists" "$snap_exists" <<'PY'
import datetime as dt
import json
import sys

path, base_instance, snapshot_name, base_exists, snapshot_exists = sys.argv[1:]
payload = {
    "keep_requested": True,
    "base_instance": base_instance,
    "snapshot_name": snapshot_name,
    "base_exists_after_validation": base_exists == "true",
    "snapshot_exists_after_validation": snapshot_exists == "true",
    "recorded_at": dt.datetime.now(dt.timezone.utc)
    .isoformat(timespec="milliseconds")
    .replace("+00:00", "Z"),
}
with open(path, "w", encoding="utf-8") as f:
    json.dump(payload, f, indent=2, sort_keys=True)
    f.write("\n")
PY
  if [ "$base_exists" != true ] || [ "$snap_exists" != true ]; then
    return 1
  fi
}

cleanup_base_after_lease() {
  if [ "$KEEP_BASE" = true ]; then
    write_base_keep_record
    return
  fi

  capture_base_delete_preconditions
  delete_instance_with_evidence "$BASE_INSTANCE" "$VALIDATION_DIR" "base"
}

cleanup_on_exit() {
  if [ -n "$CLONE_INSTANCE" ] && is_generated_clone_name "$CLONE_INSTANCE" && instance_exists "$CLONE_INSTANCE"; then
    delete_instance_with_evidence "$CLONE_INSTANCE" "$VALIDATION_DIR/trap-cleanup" "clone" || true
  fi
  if [ "$KEEP_BASE" != true ] && [ -n "$BASE_INSTANCE" ] && is_generated_base_name "$BASE_INSTANCE" && instance_exists "$BASE_INSTANCE"; then
    delete_instance_with_evidence "$BASE_INSTANCE" "$VALIDATION_DIR/trap-cleanup" "base" || true
  fi
}

write_assertions() {
  mkdir -p "$VALIDATION_DIR"
  python3 - "$ASSERTIONS_JSON" "$SUMMARY_JSON" "$VALIDATION_DIR" "$DAEMON_PROBE_JSON" "$ENV_LOADED_JSON" "$SELECTED_IMAGE_JSON" "$PREPARE_RECORD_JSON" "$STATE_DIR" "$BASE_INSTANCE" "$SNAPSHOT_NAME" "$CLONE_INSTANCE" "$KEEP_BASE" <<'PY'
import glob
import json
import sys
from pathlib import Path
from typing import Any

(
    assertions_path,
    summary_path,
    validation_dir,
    daemon_probe_path,
    env_loaded_path,
    selected_image_path,
    prepare_record_path,
    state_dir,
    base_instance,
    snapshot_name,
    clone_instance,
    keep_base,
) = sys.argv[1:]

validation = Path(validation_dir)
state = Path(state_dir)

def load_json(path: Path, default: Any) -> Any:
    try:
        with path.open("r", encoding="utf-8") as f:
            return json.load(f)
    except (FileNotFoundError, json.JSONDecodeError):
        return default

daemon_probe = load_json(Path(daemon_probe_path), {})
env_loaded = load_json(Path(env_loaded_path), {})
selected_image = load_json(Path(selected_image_path), {})
prepare_record = load_json(Path(prepare_record_path), {})
prepare_record_validation = load_json(validation / "prepare-record-validation.json", {})
presence = load_json(validation / "base-snapshot-presence.json", {})
base_metadata = load_json(validation / "base-metadata.json", {})
snapshot_metadata = load_json(validation / "snapshot-metadata.json", {})
lease_selection = load_json(validation / "worker" / "lease-selection.json", {})
worker_summary = load_json(validation / "worker" / "worker-summary.json", {})
clone_metadata = load_json(validation / "worker" / "clone-metadata.json", {})
marker_validation = load_json(validation / "worker" / "marker-validation.json", {})
clone_cleanup = load_json(validation / "worker" / "clone-cleanup.json", {})
base_cleanup = load_json(validation / "base-cleanup.json", {})
base_keep = load_json(validation / "base-keep.json", {})

archive_records = []
for path in sorted(glob.glob(str(state / "lease-archive" / "*.json"))):
    record = load_json(Path(path), {})
    record["_archive_path"] = path
    archive_records.append(record)
active_leases = sorted(glob.glob(str(state / "leases" / "*.json")))
lease_archive = archive_records[0] if archive_records else {}
cleanup_completed_at = clone_cleanup.get("cleanup_completed_at")
released_at = lease_archive.get("released_at")
clone_deleted_before_release = bool(
    cleanup_completed_at
    and released_at
    and cleanup_completed_at <= released_at
    and clone_cleanup.get("exists_after_cleanup") is False
)

selected_metadata = selected_image.get("metadata") if isinstance(selected_image.get("metadata"), dict) else {}
base_cleanup_matches_mode = (
    base_keep.get("keep_requested") is True
    and base_keep.get("base_exists_after_validation") is True
    and base_keep.get("snapshot_exists_after_validation") is True
) if keep_base == "true" else base_cleanup.get("exists_after_cleanup") is False

checks = {
    "daemon_reachable": daemon_probe.get("success") is True,
    "env_file_loaded": env_loaded.get("valid") is True,
    "local_cached_image_recorded": selected_image.get("selected") is True
    and selected_image.get("local_cached_selected") is True
    and selected_metadata.get("cached") is True
    and selected_metadata.get("type") == "container",
    "prepare_record_valid": prepare_record.get("status") == "prepared"
    and prepare_record_validation.get("valid") is True,
    "base_instance_exists_before_validation": presence.get("base_instance") == base_instance
    and presence.get("base_instance_exists") is True,
    "snapshot_exists_before_validation": presence.get("snapshot_name") == snapshot_name
    and presence.get("snapshot_exists") is True,
    "base_metadata_valid": base_metadata.get("valid") is True,
    "snapshot_metadata_valid": snapshot_metadata.get("valid") is True,
    "lease_metadata_matched": lease_selection.get("valid") is True,
    "disposable_clone_started": worker_summary.get("disposable_clone_started") is True,
    "clone_metadata_valid": clone_metadata.get("valid") is True
    and worker_summary.get("clone_metadata_valid") is True,
    "guest_commands_passed": worker_summary.get("guest_commands_passed") is True,
    "prepared_marker_valid": marker_validation.get("valid") is True
    and worker_summary.get("prepared_marker_valid") is True,
    "clone_deleted_before_lease_release": clone_deleted_before_release,
    "no_active_leases_remain": not active_leases,
    "base_cleanup_matched_requested_mode": base_cleanup_matches_mode,
}
failures = [name for name, passed in checks.items() if not passed]

payload = {
    "status": "passed" if not failures else "failed",
    "evidence_dir": str(validation.parent),
    "validation_dir": validation_dir,
    "base_instance": base_instance,
    "snapshot_name": snapshot_name,
    "clone_instance": clone_instance,
    "keep_base": keep_base == "true",
    "archive_records": archive_records,
    "active_leases": active_leases,
    "cleanup_completed_before_lease_release": clone_deleted_before_release,
    "failures": failures,
    "checks": checks,
}
payload.update(checks)

for path in [Path(assertions_path), Path(summary_path)]:
    with path.open("w", encoding="utf-8") as f:
        json.dump(payload, f, indent=2, sort_keys=True)
        f.write("\n")

if failures:
    raise SystemExit("\n".join(failures))
PY
}

on_exit() {
  local status=$?
  if [ "$status" -ne 0 ]; then
    cleanup_on_exit
    write_assertions >/dev/null 2>&1 || true
    printf 'prepared_incus_snapshot_recipe_validate failed\n' >&2
    printf 'evidence: %s\n' "$EVIDENCE_DIR" >&2
    find "$EVIDENCE_DIR" -maxdepth 5 -type f -printf 'log: %p (%s bytes)\n' 2>/dev/null | sort >&2 || true
  fi
  exit "$status"
}

main() {
  if [ "${1:-}" = "--lease-worker" ]; then
    shift
    lease_worker "$@"
    return
  fi

  init_evidence
  trap on_exit EXIT

  load_env
  log "prepared Incus snapshot validation evidence dir: $VALIDATION_DIR"

  need incus
  need python3
  need flock
  need sed
  need tr

  validate_generated_names
  if [ "$BASE_ARTIFACT_ID" != "incus-snapshot:$INCUS_PROJECT/$BASE_INSTANCE@$SNAPSHOT_NAME" ]; then
    printf '%s: base artifact id does not match generated resource names: %s\n' "$SCRIPT_NAME" "$BASE_ARTIFACT_ID" >&2
    exit 1
  fi
  if [ "$RESOURCE_ID" != "incus-instance:$BASE_INSTANCE" ]; then
    printf '%s: resource id does not match generated base instance: %s\n' "$SCRIPT_NAME" "$RESOURCE_ID" >&2
    exit 1
  fi
  [ -f "$POOL_JSON" ] || {
    printf '%s: pool file does not exist: %s\n' "$SCRIPT_NAME" "$POOL_JSON" >&2
    exit 1
  }
  [ -x "$LEASE_HELPER" ] || {
    printf '%s: lease helper is not executable: %s\n' "$SCRIPT_NAME" "$LEASE_HELPER" >&2
    exit 1
  }

  log "probing Incus daemon"
  probe_incus_daemon
  run_incus_capture "$VALIDATION_DIR" "incus-version" version
  run_incus_capture "$VALIDATION_DIR" "incus-info" info

  log "validating prepare record and selected image"
  validate_prepare_record

  log "validating prepared base and snapshot presence"
  assert_instance_absent "$CLONE_INSTANCE"
  write_presence_record
  validate_metadata "$BASE_INSTANCE" "base" "$VALIDATION_DIR/base-metadata.json"
  validate_metadata "$BASE_INSTANCE/$SNAPSHOT_NAME" "snapshot" "$VALIDATION_DIR/snapshot-metadata.json"

  log "running leased disposable clone validation"
  local lease_status=0
  set +e
  AH_PREPARED_GUEST_HEARTBEAT_INTERVAL=0.25 \
    "$LEASE_HELPER" \
    --pool "$POOL_JSON" \
    --state-dir "$STATE_DIR" \
    --run-id "$RUN_ID-incus-snapshot" \
    --require backend=incus \
    --require os=linux \
    --require lifecycle=snapshot-restore \
    --require artifact_kind=prepared-incus-snapshot \
    -- "$0" --lease-worker "$WORKER_DIR" "$INCUS_PROJECT" "$BASE_INSTANCE" "$SNAPSHOT_NAME" "$CLONE_INSTANCE" "$BASE_ARTIFACT_ID" "$RESOURCE_ID" "$SOURCE_IMAGE_FINGERPRINT" "$RECIPE_HASH" "$RECIPE_FINGERPRINT" "$GENERATED_AT" "$EVIDENCE_DIR" "$MARKER_PATH" "$RUN_ID" \
    >"$VALIDATION_DIR/lease.stdout.log" \
    2>"$VALIDATION_DIR/lease.stderr.log"
  lease_status=$?
  set -e
  printf '%s\n' "$lease_status" >"$VALIDATION_DIR/lease-status.txt"
  if [ "$lease_status" -ne 0 ]; then
    write_assertions >/dev/null 2>&1 || true
    exit "$lease_status"
  fi

  log "cleaning generated base according to validation mode"
  cleanup_base_after_lease

  write_assertions

  trap - EXIT
  printf 'prepared_incus_snapshot_recipe_validate passed\n'
  printf 'evidence: %s\n' "$EVIDENCE_DIR"
  printf 'summary: %s\n' "$SUMMARY_JSON"
}

main "$@"
