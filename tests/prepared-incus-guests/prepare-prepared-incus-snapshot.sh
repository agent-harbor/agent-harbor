#!/usr/bin/env bash
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

set -euo pipefail

SCRIPT_DIR=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)
REPO_ROOT=$(cd "$SCRIPT_DIR/../.." && pwd)
DESIGN_DOC="$SCRIPT_DIR/Prepared-Incus-Snapshot-Recipe-Test-Design.md"
VALIDATE_SCRIPT="$SCRIPT_DIR/validate-prepared-incus-snapshot.sh"

SCRIPT_NAME=$(basename "$0")
VALIDATE_AFTER_PREPARE=false
KEEP_AFTER_VALIDATE=false

usage() {
  cat >&2 <<USAGE
usage: $SCRIPT_NAME [--validate] [--keep]

  --validate  Run validate-prepared-incus-snapshot.sh after preparation.
  --keep      Preserve the generated base snapshot after validation.
USAGE
}

while [ "$#" -gt 0 ]; do
  case "$1" in
  --validate)
    VALIDATE_AFTER_PREPARE=true
    shift
    ;;
  --keep)
    KEEP_AFTER_VALIDATE=true
    shift
    ;;
  -h | --help)
    usage
    exit 0
    ;;
  *)
    usage
    printf '%s: unknown argument: %s\n' "$SCRIPT_NAME" "$1" >&2
    exit 2
    ;;
  esac
done

run_id="${AH_PREPARED_INCUS_SNAPSHOT_RUN_ID:-$(date -u +%Y%m%dT%H%M%SZ)-$$}"
run_tag_component=$(printf '%s' "$run_id" | tr '[:upper:]' '[:lower:]' | tr -c 'a-z0-9-' '-' | sed 's/^-*//; s/-*$//')
if [ -z "$run_tag_component" ]; then
  printf '%s: run id does not contain any Incus-safe characters: %s\n' "$SCRIPT_NAME" "$run_id" >&2
  exit 2
fi

generated_at="$(date -u +%Y-%m-%dT%H:%M:%SZ)"
EVIDENCE_DIR="$REPO_ROOT/target/test-logs/prepared-incus-snapshot-recipe/$run_id"
PREPARE_DIR="$EVIDENCE_DIR/prepare"
PROBE_DIR="$PREPARE_DIR/probes"
HOST_LOG="$PREPARE_DIR/host.log"
ENV_FILE="$EVIDENCE_DIR/env.sh"
POOL_JSON="$EVIDENCE_DIR/prepared-incus-snapshot-pool.json"
PREPARE_RECORD_JSON="$EVIDENCE_DIR/prepare-record.json"
SELECTED_IMAGE_JSON="$EVIDENCE_DIR/selected-image.json"
IMAGE_LIST_JSON="$PREPARE_DIR/incus-image-list.json"
DAEMON_PROBE_JSON="$PREPARE_DIR/daemon-probe.json"
MARKER_JSON="$PREPARE_DIR/prepared-marker.json"

INCUS_PROJECT="${AH_PREPARED_INCUS_PROJECT:-default}"
BASE_INSTANCE="ah-prepared-incus-base-$run_tag_component"
SNAPSHOT_NAME="prepared-snapshot-$run_tag_component"
CLONE_INSTANCE="ah-prepared-incus-clone-$run_tag_component"
MARKER_PATH="/var/lib/agent-harbor/prepared-incus-snapshot-marker.json"
BASE_ARTIFACT_ID=""
RESOURCE_ID="incus-instance:$BASE_INSTANCE"
SELECTED_INCUS_IMAGE_REF=""
SELECTED_INCUS_IMAGE_FINGERPRINT=""
RECIPE_HASH=""
RECIPE_FINGERPRINT=""
CREATED_BASE=0

mkdir -p "$PREPARE_DIR" "$PROBE_DIR"
: >"$HOST_LOG"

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

sha256_file() {
  sha256sum "$1" | awk '{ print $1 }'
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

select_local_image() {
  local override="${AH_PREPARED_INCUS_IMAGE_REF:-}"
  if [ -n "$override" ] && [[ "$override" == *:* ]]; then
    printf '%s: AH_PREPARED_INCUS_IMAGE_REF must be a local alias/fingerprint, not a remote reference: %s\n' "$SCRIPT_NAME" "$override" >&2
    exit 1
  fi

  if [ -n "$override" ]; then
    run_incus_capture "$PREPARE_DIR" "incus-image-list" image list "$override" --format=json
  else
    run_incus_capture "$PREPARE_DIR" "incus-image-list" image list --format=json
  fi
  cp "$PREPARE_DIR/incus-image-list.stdout.log" "$IMAGE_LIST_JSON"

  python3 - "$IMAGE_LIST_JSON" "$SELECTED_IMAGE_JSON" "$PREPARE_DIR/selected-image.env" "$override" <<'PY'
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

candidates = [
    image
    for image in images
    if image.get("type") == "container" and image.get("cached") is True
]

if not candidates:
    reason = (
        f"override {override!r} did not match a cached local container image"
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
    "local_cached_selected": True,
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
  source "$PREPARE_DIR/selected-image.env"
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
    printf '%s: refusing to reuse existing Incus instance: %s\n' "$SCRIPT_NAME" "$instance_name" >&2
    exit 1
  fi
}

is_generated_instance_name() {
  case "$1" in
  ah-prepared-incus-base-* | ah-prepared-incus-clone-*) return 0 ;;
  *) return 1 ;;
  esac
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

cleanup_on_failure() {
  local cleanup_dir="$PREPARE_DIR/failure-cleanup"
  if [ "$KEEP_AFTER_VALIDATE" = true ]; then
    log "keeping generated Incus resources after failure because --keep was requested"
    return
  fi
  delete_instance_with_evidence "$CLONE_INSTANCE" "$cleanup_dir" "clone" || true
  if [ "$CREATED_BASE" -eq 1 ] || instance_exists "$BASE_INSTANCE"; then
    delete_instance_with_evidence "$BASE_INSTANCE" "$cleanup_dir" "base" || true
  fi
}

on_exit() {
  local status=$?
  if [ "$status" -ne 0 ]; then
    cleanup_on_failure
    printf 'prepared_incus_snapshot_recipe_prepare failed\n' >&2
    printf 'evidence: %s\n' "$EVIDENCE_DIR" >&2
    find "$EVIDENCE_DIR" -maxdepth 5 -type f -printf 'log: %p (%s bytes)\n' 2>/dev/null | sort >&2 || true
  fi
  exit "$status"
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

stop_instance() {
  local instance_name=$1
  local out_dir=$2
  local key=$3
  if ! run_incus_capture "$out_dir" "$key-stop" stop "$instance_name" --timeout=30; then
    run_incus_capture "$out_dir" "$key-stop-force" stop "$instance_name" --force
  fi
}

compute_recipe_hash() {
  local prepare_hash=$1
  local validate_hash=$2
  local design_hash=$3
  local image_fingerprint=$4

  {
    printf 'source_image_fingerprint=%s\n' "$image_fingerprint"
    printf 'prepare_script_hash=%s\n' "$prepare_hash"
    printf 'validate_script_hash=%s\n' "$validate_hash"
    printf 'design_doc_hash=%s\n' "$design_hash"
    printf 'prepared_marker_path=%s\n' "$MARKER_PATH"
  } | sha256sum | awk '{ print $1 }'
}

write_marker() {
  python3 - "$MARKER_JSON" "$run_id" "$generated_at" "$BASE_ARTIFACT_ID" "$SELECTED_INCUS_IMAGE_FINGERPRINT" "$RECIPE_HASH" "$RECIPE_FINGERPRINT" "$EVIDENCE_DIR" "$MARKER_PATH" <<'PY'
import json
import sys

(
    path,
    run_id,
    generated_at,
    base_artifact_id,
    source_image_fingerprint,
    recipe_hash,
    recipe_fingerprint,
    evidence_dir,
    marker_path,
) = sys.argv[1:]
payload = {
    "schema": "agent-harbor.prepared-incus-snapshot.marker.v1",
    "run_id": run_id,
    "generated_at": generated_at,
    "base_artifact_id": base_artifact_id,
    "source_image_fingerprint": source_image_fingerprint,
    "recipe_hash": recipe_hash,
    "recipe_fingerprint": recipe_fingerprint,
    "evidence_dir": evidence_dir,
    "marker_path": marker_path,
}
with open(path, "w", encoding="utf-8") as f:
    json.dump(payload, f, indent=2, sort_keys=True)
    f.write("\n")
PY
}

set_agent_metadata() {
  local target=$1
  local key=$2
  run_incus_capture "$PREPARE_DIR" "$key-config-set-agent-metadata" config set "$target" \
    "user.agent-harbor.source-image-fingerprint=$SELECTED_INCUS_IMAGE_FINGERPRINT" \
    "user.agent-harbor.recipe-fingerprint=$RECIPE_FINGERPRINT" \
    "user.agent-harbor.recipe-hash=$RECIPE_HASH" \
    "user.agent-harbor.generated-at=$generated_at" \
    "user.agent-harbor.base-artifact-id=$BASE_ARTIFACT_ID" \
    "user.agent-harbor.evidence-dir=$EVIDENCE_DIR" \
    "user.agent-harbor.prepared-marker-path=$MARKER_PATH" \
    "user.agent-harbor.run-id=$run_id"
}

capture_and_validate_metadata() {
  local target=$1
  local kind=$2
  local out_json=$3

  python3 - "$out_json" "$INCUS_PROJECT" "$target" "$kind" "$SELECTED_INCUS_IMAGE_FINGERPRINT" "$RECIPE_FINGERPRINT" "$RECIPE_HASH" "$generated_at" "$BASE_ARTIFACT_ID" "$EVIDENCE_DIR" "$MARKER_PATH" "$run_id" <<'PY'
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
        failures.append(f"{target} {key} config get failed with status {output.returncode}: {output.stderr.strip()}")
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

write_pool_and_env() {
  python3 - "$POOL_JSON" "$ENV_FILE" "$run_id" "$INCUS_PROJECT" "$BASE_INSTANCE" "$SNAPSHOT_NAME" "$CLONE_INSTANCE" "$BASE_ARTIFACT_ID" "$RESOURCE_ID" "$SELECTED_INCUS_IMAGE_REF" "$SELECTED_INCUS_IMAGE_FINGERPRINT" "$RECIPE_HASH" "$RECIPE_FINGERPRINT" "$generated_at" "$EVIDENCE_DIR" "$MARKER_PATH" <<'PY'
import json
import shlex
import sys

(
    pool_path,
    env_path,
    run_id,
    project,
    base_instance,
    snapshot_name,
    clone_instance,
    base_artifact_id,
    resource_id,
    image_ref,
    image_fingerprint,
    recipe_hash,
    recipe_fingerprint,
    generated_at,
    evidence_dir,
    marker_path,
) = sys.argv[1:]

labels = {
    "backend": "incus",
    "os": "linux",
    "lifecycle": "snapshot-restore",
    "artifact_kind": "prepared-incus-snapshot",
    "project": project,
    "base_instance": base_instance,
    "snapshot": snapshot_name,
    "source_image_fingerprint": image_fingerprint,
    "recipe_fingerprint": recipe_fingerprint,
}
pool = {
    "run_id": run_id,
    "recipe": "prepared-incus-snapshot",
    "guests": [
        {
            "guest_id": f"incus-snapshot-{base_instance}",
            "base_artifact_id": base_artifact_id,
            "resource_id": resource_id,
            "labels": labels,
            "incus": {
                "project": project,
                "base_instance": base_instance,
                "snapshot": snapshot_name,
                "clone_instance": clone_instance,
                "image_ref": image_ref,
                "source_image_fingerprint": image_fingerprint,
                "recipe_hash": recipe_hash,
                "recipe_fingerprint": recipe_fingerprint,
                "prepared_marker_path": marker_path,
            },
        }
    ],
}
with open(pool_path, "w", encoding="utf-8") as f:
    json.dump(pool, f, indent=2, sort_keys=True)
    f.write("\n")

env_vars = {
    "AH_PREPARED_INCUS_SNAPSHOT_RUN_ID": run_id,
    "AH_PREPARED_INCUS_SNAPSHOT_EVIDENCE_DIR": evidence_dir,
    "AH_PREPARED_INCUS_PROJECT": project,
    "AH_PREPARED_INCUS_BASE_INSTANCE": base_instance,
    "AH_PREPARED_INCUS_SNAPSHOT_NAME": snapshot_name,
    "AH_PREPARED_INCUS_CLONE_INSTANCE": clone_instance,
    "AH_PREPARED_INCUS_BASE_ARTIFACT_ID": base_artifact_id,
    "AH_PREPARED_INCUS_RESOURCE_ID": resource_id,
    "AH_PREPARED_INCUS_IMAGE_REF": image_ref,
    "AH_PREPARED_INCUS_SOURCE_IMAGE_FINGERPRINT": image_fingerprint,
    "AH_PREPARED_INCUS_RECIPE_HASH": recipe_hash,
    "AH_PREPARED_INCUS_RECIPE_FINGERPRINT": recipe_fingerprint,
    "AH_PREPARED_INCUS_GENERATED_AT": generated_at,
    "AH_PREPARED_INCUS_MARKER_PATH": marker_path,
    "AH_PREPARED_INCUS_POOL_FILE": pool_path,
}
with open(env_path, "w", encoding="utf-8") as f:
    f.write("# Generated by prepare-prepared-incus-snapshot.sh\n")
    f.write(f"# evidence_dir={evidence_dir}\n")
    for key in sorted(env_vars):
        f.write(f"export {key}={shlex.quote(str(env_vars[key]))}\n")
PY
}

write_prepare_record() {
  python3 - "$PREPARE_RECORD_JSON" "$run_id" "$generated_at" "$INCUS_PROJECT" "$BASE_INSTANCE" "$SNAPSHOT_NAME" "$CLONE_INSTANCE" "$BASE_ARTIFACT_ID" "$RESOURCE_ID" "$SELECTED_IMAGE_JSON" "$RECIPE_HASH" "$RECIPE_FINGERPRINT" "$ENV_FILE" "$POOL_JSON" "$EVIDENCE_DIR" "$MARKER_PATH" "$VALIDATE_AFTER_PREPARE" "$KEEP_AFTER_VALIDATE" <<'PY'
import json
import sys
from pathlib import Path

(
    record_path,
    run_id,
    generated_at,
    project,
    base_instance,
    snapshot_name,
    clone_instance,
    base_artifact_id,
    resource_id,
    selected_image_path,
    recipe_hash,
    recipe_fingerprint,
    env_file,
    pool_file,
    evidence_dir,
    marker_path,
    validate_after_prepare,
    keep_after_validate,
) = sys.argv[1:]

with open(selected_image_path, "r", encoding="utf-8") as f:
    selected_image = json.load(f)

payload = {
    "status": "prepared",
    "run_id": run_id,
    "generated_at": generated_at,
    "project": project,
    "base_instance": base_instance,
    "snapshot_name": snapshot_name,
    "clone_instance": clone_instance,
    "base_artifact_id": base_artifact_id,
    "resource_id": resource_id,
    "selected_image": selected_image,
    "recipe_hash": recipe_hash,
    "recipe_fingerprint": recipe_fingerprint,
    "prepared_marker_path": marker_path,
    "evidence_dir": evidence_dir,
    "env_file": env_file,
    "pool_file": pool_file,
    "prepare_dir": str(Path(evidence_dir) / "prepare"),
    "validation_requested": validate_after_prepare == "true",
    "keep_requested": keep_after_validate == "true",
    "metadata_keys": [
        "user.agent-harbor.source-image-fingerprint",
        "user.agent-harbor.recipe-fingerprint",
        "user.agent-harbor.recipe-hash",
        "user.agent-harbor.generated-at",
        "user.agent-harbor.base-artifact-id",
        "user.agent-harbor.evidence-dir",
        "user.agent-harbor.prepared-marker-path",
        "user.agent-harbor.run-id",
    ],
}
with open(record_path, "w", encoding="utf-8") as f:
    json.dump(payload, f, indent=2, sort_keys=True)
    f.write("\n")
PY
}

main() {
  trap on_exit EXIT

  log "prepared Incus snapshot recipe evidence dir: $EVIDENCE_DIR"
  need incus
  need python3
  need sha256sum
  need awk
  need sed
  need tr

  log "probing Incus daemon"
  probe_incus_daemon

  if [ -z "${AH_PREPARED_INCUS_PROJECT:-}" ]; then
    if run_capture "$PREPARE_DIR" "incus-project-current" incus project get-current; then
      INCUS_PROJECT=$(tr -d '\n' <"$PREPARE_DIR/incus-project-current.stdout.log")
      [ -n "$INCUS_PROJECT" ] || INCUS_PROJECT=default
    fi
  fi
  printf '%s\n' "$INCUS_PROJECT" >"$EVIDENCE_DIR/incus-project.txt"
  BASE_ARTIFACT_ID="incus-snapshot:$INCUS_PROJECT/$BASE_INSTANCE@$SNAPSHOT_NAME"

  log "selecting local cached Incus container image"
  select_local_image

  local prepare_script_hash validate_script_hash design_doc_hash
  prepare_script_hash=$(sha256_file "$0")
  validate_script_hash=$(sha256_file "$VALIDATE_SCRIPT")
  design_doc_hash=$(sha256_file "$DESIGN_DOC")
  RECIPE_HASH=$(compute_recipe_hash "$prepare_script_hash" "$validate_script_hash" "$design_doc_hash" "$SELECTED_INCUS_IMAGE_FINGERPRINT")
  RECIPE_FINGERPRINT=$(printf '%s' "$RECIPE_HASH" | awk '{ print substr($1, 1, 16) }')

  {
    printf 'run_id=%s\n' "$run_id"
    printf 'generated_at=%s\n' "$generated_at"
    printf 'repo_root=%s\n' "$REPO_ROOT"
    printf 'incus_project=%s\n' "$INCUS_PROJECT"
    printf 'base_instance=%s\n' "$BASE_INSTANCE"
    printf 'snapshot_name=%s\n' "$SNAPSHOT_NAME"
    printf 'clone_instance=%s\n' "$CLONE_INSTANCE"
    printf 'source_image_fingerprint=%s\n' "$SELECTED_INCUS_IMAGE_FINGERPRINT"
    printf 'prepare_script_hash=%s\n' "$prepare_script_hash"
    printf 'validate_script_hash=%s\n' "$validate_script_hash"
    printf 'design_doc_hash=%s\n' "$design_doc_hash"
    printf 'recipe_hash=%s\n' "$RECIPE_HASH"
    printf 'recipe_fingerprint=%s\n' "$RECIPE_FINGERPRINT"
  } >"$PREPARE_DIR/host-environment.txt"
  run_incus_capture "$PREPARE_DIR" "incus-version" version
  run_incus_capture "$PREPARE_DIR" "incus-info" info

  write_marker
  assert_instance_absent "$BASE_INSTANCE"
  assert_instance_absent "$CLONE_INSTANCE"

  log "initializing base instance $BASE_INSTANCE from $SELECTED_INCUS_IMAGE_REF"
  run_incus_capture "$PREPARE_DIR" "base-init" init "$SELECTED_INCUS_IMAGE_REF" "$BASE_INSTANCE"
  CREATED_BASE=1
  run_incus_capture "$PREPARE_DIR" "base-config-after-init" config show "$BASE_INSTANCE"

  log "starting base instance and writing prepared marker"
  run_incus_capture "$PREPARE_DIR" "base-start" start "$BASE_INSTANCE"
  wait_exec_ready "$BASE_INSTANCE" "$PREPARE_DIR" "base"
  run_incus_capture "$PREPARE_DIR" "base-file-push-marker" file push --create-dirs "$MARKER_JSON" "$BASE_INSTANCE$MARKER_PATH"
  run_incus_capture "$PREPARE_DIR" "base-file-pull-marker" file pull "$BASE_INSTANCE$MARKER_PATH" "$PREPARE_DIR/base-marker-readback.json"
  set_agent_metadata "$BASE_INSTANCE" "base"
  run_incus_capture "$PREPARE_DIR" "base-config-after-metadata" config show "$BASE_INSTANCE"
  capture_and_validate_metadata "$BASE_INSTANCE" "base" "$PREPARE_DIR/base-metadata.json"

  log "stopping base instance and creating snapshot $SNAPSHOT_NAME"
  stop_instance "$BASE_INSTANCE" "$PREPARE_DIR" "base-before-snapshot"
  run_incus_capture "$PREPARE_DIR" "snapshot-create" snapshot create "$BASE_INSTANCE" "$SNAPSHOT_NAME"
  run_incus_capture "$PREPARE_DIR" "snapshot-show" snapshot show "$BASE_INSTANCE" "$SNAPSHOT_NAME"
  run_incus_capture "$PREPARE_DIR" "snapshot-config-after-create" config show "$BASE_INSTANCE/$SNAPSHOT_NAME"
  capture_and_validate_metadata "$BASE_INSTANCE/$SNAPSHOT_NAME" "snapshot" "$PREPARE_DIR/snapshot-metadata.json"

  write_pool_and_env
  write_prepare_record

  if [ "$VALIDATE_AFTER_PREPARE" = true ]; then
    log "running validation script"
    local validate_status=0
    local validate_args=()
    if [ "$KEEP_AFTER_VALIDATE" = true ]; then
      validate_args+=(--keep)
    fi
    set +e
    "$VALIDATE_SCRIPT" "${validate_args[@]}" "$ENV_FILE" \
      >"$EVIDENCE_DIR/validation.stdout.log" \
      2>"$EVIDENCE_DIR/validation.stderr.log"
    validate_status=$?
    set -e
    printf '%s\n' "$validate_status" >"$EVIDENCE_DIR/validation-status.txt"
    if [ "$validate_status" -ne 0 ]; then
      exit "$validate_status"
    fi
  fi

  trap - EXIT
  if [ "$VALIDATE_AFTER_PREPARE" = true ]; then
    printf 'prepared_incus_snapshot_recipe passed\n'
  else
    printf 'prepared_incus_snapshot_recipe prepared\n'
  fi
  printf 'evidence: %s\n' "$EVIDENCE_DIR"
  printf 'env_file: %s\n' "$ENV_FILE"
}

main "$@"
