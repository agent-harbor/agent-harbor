#!/usr/bin/env bash
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

set -euo pipefail

SCRIPT_DIR=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)
REPO_ROOT=$(cd "$SCRIPT_DIR/../.." && pwd)
BASE_IMAGE_SCRIPT="$REPO_ROOT/tests/native-linux-package-upgrade/prepare-linux-native-package-base-images.sh"
LEASE_HELPER="$REPO_ROOT/tests/prepared-guest-leases/with-prepared-guest-lease.sh"

run_id="${AH_PREPARED_DOCKER_LIFECYCLE_RUN_ID:-$(date -u +%Y%m%dT%H%M%SZ)-$$}"
run_tag_component=$(printf '%s' "$run_id" | tr '[:upper:]' '[:lower:]' | tr -c 'a-z0-9_.-' '-')
EVIDENCE_DIR="$REPO_ROOT/target/test-logs/prepared-docker-guest-lifecycle/$run_id"
HOST_LOG="$EVIDENCE_DIR/host.log"
PREPARE_LOG="$EVIDENCE_DIR/prepare-base-images.log"
POOL_JSON="$EVIDENCE_DIR/prepared-docker-pool.json"
STATE_DIR="$EVIDENCE_DIR/lease-state"
ASSERTIONS_JSON="$EVIDENCE_DIR/assertions.json"
ENV_FILE_COPY="$EVIDENCE_DIR/prepared-image-env.sh"
IMAGES_JSON_COPY="$EVIDENCE_DIR/prepared-images.json"

KINDS=(deb rpm apk pacman)

failure_report() {
  local status=$?
  if [ "$status" -eq 0 ]; then
    return
  fi

  printf 'prepared_docker_guest_lifecycle failed\n' >&2
  printf 'evidence: %s\n' "$EVIDENCE_DIR" >&2
  find "$EVIDENCE_DIR" -maxdepth 3 -type f -printf 'log: %p (%s bytes)\n' 2>/dev/null | sort >&2 || true
}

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

parse_line_value() {
  local prefix=$1
  local log_file=$2
  awk -v prefix="$prefix" 'index($0, prefix) == 1 { value = substr($0, length(prefix) + 1) } END { if (value != "") print value }' "$log_file"
}

write_pool() {
  python3 - "$IMAGES_JSON_COPY" "$POOL_JSON" "$run_id" <<'PY'
import json
import sys

images_path, pool_path, run_id = sys.argv[1:]
required = ["deb", "rpm", "apk", "pacman"]

with open(images_path, "r", encoding="utf-8") as f:
    payload = json.load(f)

records = {record["kind"]: record for record in payload.get("images", [])}
missing = [kind for kind in required if kind not in records]
if missing:
    raise SystemExit(f"prepared image metadata is missing package families: {missing}")

guests = []
for kind in required:
    record = records[kind]
    image_tag = record["run_tag"]
    fingerprint = record["fingerprint"]
    base_artifact_id = f"docker-image:{image_tag}@agent-harbor-fingerprint:{fingerprint}"
    labels = {
        "backend": "docker",
        "os": "linux",
        "package": kind,
        "image_tag": image_tag,
        "fingerprint": fingerprint,
        "source_image": record["source_image"],
        "source_image_id": record["source_image_id"],
    }
    guests.append(
        {
            "guest_id": f"docker-{kind}-{run_id}",
            "base_artifact_id": base_artifact_id,
            "resource_id": image_tag,
            "labels": labels,
            "docker": {
                "image_tag": image_tag,
                "fingerprint": fingerprint,
                "inspect_json": record["inspect_json"],
            },
        }
    )

pool = {
    "run_id": run_id,
    "source_images_json": images_path,
    "guests": guests,
}
with open(pool_path, "w", encoding="utf-8") as f:
    json.dump(pool, f, indent=2, sort_keys=True)
    f.write("\n")
PY
}

write_selected_env() {
  local family_dir=$1
  local kind=$2
  python3 - "$family_dir/selected-labels.json" "$kind" "$AH_PREPARED_GUEST_BASE_ARTIFACT_ID" "$AH_PREPARED_GUEST_RESOURCE_ID" <<'PY'
import json
import shlex
import sys

labels_path, expected_kind, base_artifact_id, resource_id = sys.argv[1:]
with open(labels_path, "r", encoding="utf-8") as f:
    labels = json.load(f)

for key in ["backend", "os", "package", "image_tag", "fingerprint"]:
    if not labels.get(key):
        raise SystemExit(f"selected guest labels are missing {key}")
if labels["backend"] != "docker":
    raise SystemExit(f"selected backend={labels['backend']!r}, expected 'docker'")
if labels["package"] != expected_kind:
    raise SystemExit(f"selected package={labels['package']!r}, expected {expected_kind!r}")
if resource_id != labels["image_tag"]:
    raise SystemExit(
        f"resource id {resource_id!r} does not match selected image {labels['image_tag']!r}"
    )

expected_base_artifact_id = (
    f"docker-image:{labels['image_tag']}@agent-harbor-fingerprint:{labels['fingerprint']}"
)
if base_artifact_id != expected_base_artifact_id:
    raise SystemExit(
        f"base artifact id {base_artifact_id!r} does not match {expected_base_artifact_id!r}"
    )

for key, value in [
    ("SELECTED_IMAGE_TAG", labels["image_tag"]),
    ("SELECTED_FINGERPRINT", labels["fingerprint"]),
    ("EXPECTED_BASE_ARTIFACT_ID", expected_base_artifact_id),
]:
    print(f"{key}={shlex.quote(value)}")
PY
}

validate_image_labels() {
  local family_dir=$1
  local kind=$2
  local image_tag=$3
  local fingerprint=$4

  python3 - "$family_dir/image.inspect.json" "$kind" "$image_tag" "$fingerprint" <<'PY'
import json
import sys

inspect_path, expected_kind, image_tag, expected_fingerprint = sys.argv[1:]
with open(inspect_path, "r", encoding="utf-8") as f:
    data = json.load(f)
if not data:
    raise SystemExit(f"docker image inspect returned no metadata for {image_tag}")
labels = (data[0].get("Config") or {}).get("Labels") or {}
expected = {
    "org.agent-harbor.package-test.kind": expected_kind,
    "org.agent-harbor.package-test.fingerprint": expected_fingerprint,
}
for key, value in expected.items():
    actual = labels.get(key)
    if actual != value:
        raise SystemExit(f"{image_tag} label {key}={actual!r}, expected {value!r}")
for key in [
    "org.agent-harbor.package-test.source-image",
    "org.agent-harbor.package-test.source-image-id",
    "org.agent-harbor.package-test.generated-at",
    "org.agent-harbor.package-test.packages",
]:
    if not labels.get(key):
        raise SystemExit(f"{image_tag} is missing required label {key}")
PY
}

guest_check_command() {
  local kind=$1

  case "$kind" in
  deb)
    printf '%s\n' \
      'set -euo pipefail' \
      'command -v apt-get; command -v bash; command -v dpkg-query; command -v jq; command -v ps; command -v tmux' \
      'dpkg-query -W bash ca-certificates coreutils findutils fuse3 jq procps tmux util-linux >/dev/null'
    ;;
  rpm)
    printf '%s\n' \
      'set -euo pipefail' \
      'command -v bash; command -v dnf; command -v jq; command -v ps; command -v rpm; command -v tmux' \
      'rpm -q bash ca-certificates coreutils findutils fuse3 jq procps-ng tmux util-linux >/dev/null'
    ;;
  apk)
    printf '%s\n' \
      'set -euo pipefail' \
      'command -v apk; command -v bash; command -v jq; command -v ps; command -v tmux' \
      'apk info -e bash ca-certificates coreutils findutils fuse3 jq procps tmux util-linux >/dev/null'
    ;;
  pacman)
    printf '%s\n' \
      'set -euo pipefail' \
      'command -v bash; command -v bsdtar; command -v jq; command -v pacman; command -v ps; command -v tmux' \
      'pacman -Q bash ca-certificates coreutils findutils fuse3 jq libarchive procps-ng tmux util-linux >/dev/null'
    ;;
  *)
    printf 'unknown package family: %s\n' "$kind" >&2
    return 1
    ;;
  esac
}

container_exists() {
  local container_name=$1
  docker container inspect "$container_name" >/dev/null 2>&1
}

cleanup_container() {
  local family_dir=$1
  local container_name=$2
  local cleanup_json="$family_dir/container-cleanup.json"

  local existed_before=false
  local removed=false
  local exists_after=false

  if container_exists "$container_name"; then
    existed_before=true
    docker container inspect "$container_name" >"$family_dir/container-before-cleanup.inspect.json" 2>"$family_dir/container-before-cleanup.inspect.err" || true
    if docker rm -f "$container_name" >"$family_dir/docker-rm.stdout.log" 2>"$family_dir/docker-rm.stderr.log"; then
      removed=true
    fi
  fi

  if container_exists "$container_name"; then
    exists_after=true
    docker container inspect "$container_name" >"$family_dir/container-after-cleanup.inspect.json" 2>"$family_dir/container-after-cleanup.inspect.err" || true
  else
    docker container inspect "$container_name" >"$family_dir/container-after-cleanup.inspect.json" 2>"$family_dir/container-after-cleanup.inspect.err" || true
  fi

  python3 - "$cleanup_json" "$container_name" "$existed_before" "$removed" "$exists_after" <<'PY'
import json
import sys

path, container_name, existed_before, removed, exists_after = sys.argv[1:]
payload = {
    "container_name": container_name,
    "existed_before_cleanup": existed_before == "true",
    "removed": removed == "true",
    "exists_after_cleanup": exists_after == "true",
}
with open(path, "w", encoding="utf-8") as f:
    json.dump(payload, f, indent=2, sort_keys=True)
    f.write("\n")
PY
}

write_worker_summary() {
  local family_dir=$1
  local kind=$2
  local image_tag=$3
  local fingerprint=$4
  local container_name=$5
  local container_id=$6
  local check_status=$7

  python3 - "$family_dir/worker-summary.json" "$kind" "$image_tag" "$fingerprint" "$container_name" "$container_id" "$check_status" "$AH_PREPARED_GUEST_ID" "$AH_PREPARED_GUEST_BASE_ARTIFACT_ID" "$AH_PREPARED_GUEST_LEASE_FILE" <<'PY'
import json
import sys

(
    path,
    kind,
    image_tag,
    fingerprint,
    container_name,
    container_id,
    check_status,
    guest_id,
    base_artifact_id,
    lease_file,
) = sys.argv[1:]
payload = {
    "kind": kind,
    "image_tag": image_tag,
    "fingerprint": fingerprint,
    "container_name": container_name,
    "container_id": container_id,
    "guest_id": guest_id,
    "base_artifact_id": base_artifact_id,
    "lease_file": lease_file,
    "checks_passed": int(check_status) == 0,
    "check_exit_status": int(check_status),
}
with open(path, "w", encoding="utf-8") as f:
    json.dump(payload, f, indent=2, sort_keys=True)
    f.write("\n")
PY
}

lease_worker() {
  local kind=$1
  local family_dir=$2
  mkdir -p "$family_dir"

  printf '%s\n' "$AH_PREPARED_GUEST_LABELS_JSON" >"$family_dir/selected-labels.json"
  write_selected_env "$family_dir" "$kind" >"$family_dir/selected.env"
  # shellcheck disable=SC1090
  source "$family_dir/selected.env"

  docker image inspect "$SELECTED_IMAGE_TAG" >"$family_dir/image.inspect.json"
  validate_image_labels "$family_dir" "$kind" "$SELECTED_IMAGE_TAG" "$SELECTED_FINGERPRINT"

  local container_name="ah-prepared-docker-${run_tag_component}-${kind}-$$"
  local container_id=""
  trap 'cleanup_container "$family_dir" "$container_name"' EXIT

  container_id=$(docker create \
    --name "$container_name" \
    --label "org.agent-harbor.test=prepared-docker-guest-lifecycle" \
    --label "org.agent-harbor.test.run-id=$run_id" \
    --label "org.agent-harbor.test.package=$kind" \
    "$SELECTED_IMAGE_TAG" \
    sleep infinity)
  printf '%s\n' "$container_id" >"$family_dir/container-id.txt"
  docker container inspect "$container_name" >"$family_dir/container-created.inspect.json"
  docker start "$container_name" >"$family_dir/docker-start.stdout.log" 2>"$family_dir/docker-start.stderr.log"
  docker container inspect "$container_name" >"$family_dir/container-started.inspect.json"

  local check_status=0
  local check_script="$family_dir/guest-check.sh"
  guest_check_command "$kind" >"$check_script"
  if ! docker exec "$container_name" bash -lc "$(<"$check_script")" >"$family_dir/guest-check.stdout.log" 2>"$family_dir/guest-check.stderr.log"; then
    check_status=$?
    if [ "$check_status" -eq 0 ]; then
      check_status=1
    fi
  fi

  cleanup_container "$family_dir" "$container_name"
  trap - EXIT
  write_worker_summary "$family_dir" "$kind" "$SELECTED_IMAGE_TAG" "$SELECTED_FINGERPRINT" "$container_name" "$container_id" "$check_status"
  return "$check_status"
}

write_assertions() {
  python3 - "$ASSERTIONS_JSON" "$POOL_JSON" "$STATE_DIR" "$EVIDENCE_DIR" "${KINDS[@]}" <<'PY'
import glob
import json
import os
import sys

assertions_path, pool_path, state_dir, evidence_dir, *kinds = sys.argv[1:]

with open(pool_path, "r", encoding="utf-8") as f:
    pool = json.load(f)
pool_by_kind = {
    guest["labels"]["package"]: guest
    for guest in pool["guests"]
}

archive_records = []
for path in sorted(glob.glob(os.path.join(state_dir, "lease-archive", "*.json"))):
    with open(path, "r", encoding="utf-8") as f:
        record = json.load(f)
    record["_archive_path"] = path
    archive_records.append(record)
archives_by_guest = {record["guest_id"]: record for record in archive_records}

active_leases = sorted(glob.glob(os.path.join(state_dir, "leases", "*.json")))
quarantine_records = sorted(glob.glob(os.path.join(state_dir, "quarantine", "*.json")))

results = []
failures = []
for kind in kinds:
    family_dir = os.path.join(evidence_dir, "families", kind)
    status_path = os.path.join(family_dir, "lease-status.txt")
    try:
        with open(status_path, "r", encoding="utf-8") as f:
            lease_status = int(f.read().strip())
    except FileNotFoundError:
        lease_status = None
        failures.append(f"{kind}: missing lease-status.txt")

    guest = pool_by_kind[kind]
    expected_image = guest["labels"]["image_tag"]
    expected_fingerprint = guest["labels"]["fingerprint"]
    expected_base_artifact_id = guest["base_artifact_id"]
    summary_path = os.path.join(family_dir, "worker-summary.json")
    cleanup_path = os.path.join(family_dir, "container-cleanup.json")
    created_inspect_path = os.path.join(family_dir, "container-created.inspect.json")
    image_inspect_path = os.path.join(family_dir, "image.inspect.json")

    summary = {}
    cleanup = {}
    created = []
    image = []
    for path, target, label in [
        (summary_path, "summary", "worker summary"),
        (cleanup_path, "cleanup", "cleanup evidence"),
        (created_inspect_path, "created", "container create inspect"),
        (image_inspect_path, "image", "image inspect"),
    ]:
        if not os.path.exists(path):
            failures.append(f"{kind}: missing {label} at {path}")
            continue
        with open(path, "r", encoding="utf-8") as f:
            value = json.load(f)
        if target == "summary":
            summary = value
        elif target == "cleanup":
            cleanup = value
        elif target == "created":
            created = value
        elif target == "image":
            image = value

    archive = archives_by_guest.get(guest["guest_id"])
    if archive is None:
        failures.append(f"{kind}: missing archived lease for {guest['guest_id']}")
    else:
        if archive.get("state") != "released":
            failures.append(f"{kind}: archived lease state is {archive.get('state')!r}")
        if archive.get("command_exit_status") != 0:
            failures.append(f"{kind}: archived lease command status is {archive.get('command_exit_status')!r}")
        if archive.get("base_artifact_id") != expected_base_artifact_id:
            failures.append(f"{kind}: archived lease base artifact id drifted")

    if lease_status != 0:
        failures.append(f"{kind}: lease helper exited with {lease_status!r}")
    if summary.get("image_tag") != expected_image:
        failures.append(f"{kind}: worker used image {summary.get('image_tag')!r}, expected {expected_image!r}")
    if summary.get("fingerprint") != expected_fingerprint:
        failures.append(f"{kind}: worker fingerprint {summary.get('fingerprint')!r}, expected {expected_fingerprint!r}")
    if summary.get("base_artifact_id") != expected_base_artifact_id:
        failures.append(f"{kind}: worker base artifact id drifted")
    if not summary.get("checks_passed"):
        failures.append(f"{kind}: guest prerequisite/package-manager checks failed")
    if cleanup.get("exists_after_cleanup"):
        failures.append(f"{kind}: container still exists after cleanup")
    if not cleanup.get("existed_before_cleanup"):
        failures.append(f"{kind}: cleanup did not observe a created container")

    if created:
        config_image = ((created[0].get("Config") or {}).get("Image"))
        if config_image != expected_image:
            failures.append(f"{kind}: container Config.Image={config_image!r}, expected {expected_image!r}")
    if image:
        labels = (image[0].get("Config") or {}).get("Labels") or {}
        if labels.get("org.agent-harbor.package-test.kind") != kind:
            failures.append(f"{kind}: prepared image kind label mismatch")
        if labels.get("org.agent-harbor.package-test.fingerprint") != expected_fingerprint:
            failures.append(f"{kind}: prepared image fingerprint label mismatch")

    results.append(
        {
            "kind": kind,
            "guest_id": guest["guest_id"],
            "image_tag": expected_image,
            "fingerprint": expected_fingerprint,
            "base_artifact_id": expected_base_artifact_id,
            "lease_status": lease_status,
            "archive": archive.get("_archive_path") if archive else None,
            "checks_passed": bool(summary.get("checks_passed")),
            "container_removed": not bool(cleanup.get("exists_after_cleanup")),
        }
    )

if active_leases:
    failures.append(f"active leases remain after lifecycle run: {active_leases}")
if quarantine_records:
    failures.append(f"unexpected quarantine records: {quarantine_records}")
if len(archive_records) != len(kinds):
    failures.append(f"expected {len(kinds)} archived leases, found {len(archive_records)}")

payload = {
    "status": "passed" if not failures else "failed",
    "pool": pool_path,
    "state_dir": state_dir,
    "results": results,
    "active_leases": active_leases,
    "archive_count": len(archive_records),
    "quarantine_records": quarantine_records,
    "failures": failures,
}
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

  mkdir -p "$EVIDENCE_DIR" "$STATE_DIR"
  : >"$HOST_LOG"
  trap failure_report EXIT

  log "prepared Docker guest lifecycle evidence dir: $EVIDENCE_DIR"
  need docker
  need flock
  need python3
  need awk

  if ! docker info >>"$HOST_LOG" 2>&1; then
    log "Docker is required for this target and is not available or not running."
    printf 'Docker is required for this target and is not available or not running.\n' >&2
    exit 1
  fi
  docker version >"$EVIDENCE_DIR/docker-version.txt" 2>&1
  docker info >"$EVIDENCE_DIR/docker-info.txt" 2>&1

  log "preparing and validating Docker base images"
  "$BASE_IMAGE_SCRIPT" --validate >"$PREPARE_LOG" 2>&1

  local prepare_evidence env_file images_json
  prepare_evidence=$(parse_line_value "evidence: " "$PREPARE_LOG")
  env_file=$(parse_line_value "env_file: " "$PREPARE_LOG")
  images_json="$prepare_evidence/images.json"
  if [ -z "$prepare_evidence" ] || [ -z "$env_file" ] || [ ! -f "$env_file" ] || [ ! -f "$images_json" ]; then
    printf 'prepare step did not produce a usable evidence/images/env-file contract\n' >>"$PREPARE_LOG"
    exit 1
  fi
  cp "$env_file" "$ENV_FILE_COPY"
  cp "$images_json" "$IMAGES_JSON_COPY"
  printf '%s\n' "$prepare_evidence" >"$EVIDENCE_DIR/prepare-evidence-dir.txt"

  log "building prepared Docker guest lease pool"
  write_pool

  mkdir -p "$EVIDENCE_DIR/families"
  local kind family_dir lease_status
  local any_failed=0
  for kind in "${KINDS[@]}"; do
    family_dir="$EVIDENCE_DIR/families/$kind"
    mkdir -p "$family_dir"
    log "running Docker prepared guest lifecycle for package=$kind"
    set +e
    AH_PREPARED_DOCKER_LIFECYCLE_RUN_ID="$run_id" \
      "$LEASE_HELPER" \
      --pool "$POOL_JSON" \
      --state-dir "$STATE_DIR" \
      --run-id "$run_id-$kind" \
      --require backend=docker \
      --require os=linux \
      --require package="$kind" \
      -- "$0" --lease-worker "$kind" "$family_dir" \
      >"$family_dir/lease.stdout.log" \
      2>"$family_dir/lease.stderr.log"
    lease_status=$?
    set -e
    printf '%s\n' "$lease_status" >"$family_dir/lease-status.txt"
    if [ "$lease_status" -ne 0 ]; then
      any_failed=1
    fi
  done

  write_assertions
  if [ "$any_failed" -ne 0 ]; then
    exit 1
  fi

  trap - EXIT
  printf 'prepared_docker_guest_lifecycle passed\n'
  printf 'evidence: %s\n' "$EVIDENCE_DIR"
}

main "$@"
