#!/usr/bin/env bash
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

set -euo pipefail

SCRIPT_DIR=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)
REPO_ROOT=$(cd "$SCRIPT_DIR/../.." && pwd)
SCRIPT_NAME=$(basename "$0")

KEEP_RESOURCES=false

usage() {
  cat >&2 <<USAGE
usage: $SCRIPT_NAME [--keep]

  --keep  Preserve the generated base instance and snapshot for a workload.
          The disposable validation clone is still deleted.
USAGE
}

while [ "$#" -gt 0 ]; do
  case "$1" in
  --keep)
    KEEP_RESOURCES=true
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

run_id="${AH_INCUS_APK_BASE_RUN_ID:-$(date -u +%Y%m%dT%H%M%SZ)-$$}"
run_tag_component=$(printf '%s' "$run_id" | tr '[:upper:]' '[:lower:]' | tr -c 'a-z0-9-' '-' | sed 's/^-*//; s/-*$//')
if [ -z "$run_tag_component" ]; then
  printf '%s: run id does not contain Incus-safe characters: %s\n' "$SCRIPT_NAME" "$run_id" >&2
  exit 2
fi

generated_at="$(date -u +%Y-%m-%dT%H:%M:%SZ)"
EVIDENCE_DIR="$REPO_ROOT/target/test-logs/incus-apk-package-base/$run_id"
PREPARE_DIR="$EVIDENCE_DIR/prepare"
VALIDATE_DIR="$EVIDENCE_DIR/validate"
CLEANUP_DIR="$EVIDENCE_DIR/cleanup"
PROBE_DIR="$EVIDENCE_DIR/probes"
PREREQ_APK_DIR="$EVIDENCE_DIR/prereq-apks"
PREREQ_REPO_DIR="$EVIDENCE_DIR/prereq-repo"
PREREQ_FETCH_ROOT="$EVIDENCE_DIR/prereq-fetch-root"
HOST_LOG="$EVIDENCE_DIR/host.log"
ENV_FILE="$EVIDENCE_DIR/env.sh"
PREPARE_RECORD_JSON="$EVIDENCE_DIR/prepare-record.json"
ASSERTIONS_JSON="$EVIDENCE_DIR/assertions.json"
SELECTED_IMAGE_JSON="$EVIDENCE_DIR/selected-image.json"
MARKER_JSON="$EVIDENCE_DIR/prepared-marker.json"
MARKER_PATH="/var/lib/agent-harbor/incus-apk-package-base-marker.json"

INCUS_PROJECT="${AH_INCUS_APK_PROJECT:-}"
IMAGE_REF="${AH_INCUS_APK_IMAGE_REF:-images:alpine/edge}"
IMAGE_REF_SOURCE=remote_default
BASE_INSTANCE="ah-incus-apk-base-$run_tag_component"
SNAPSHOT_NAME="apk-base-snapshot-$run_tag_component"
VALIDATION_CLONE="ah-incus-apk-clone-$run_tag_component"
NETWORK_NAME="ahapk$(($$ % 100000000))"
NETWORK_ADDRESS=""
NETWORK_GATEWAY=""
STATIC_ADDRESS=""
BASE_ARTIFACT_ID=""
RESOURCE_ID="incus-instance:$BASE_INSTANCE"
CREATED_BASE=0
CREATED_VALIDATION_CLONE=0
CREATED_NETWORK=0

# The name under which the guest trusts the key that signs the local index.
PREREQ_KEY_NAME="agent-harbor-local-prereqs-$run_tag_component.rsa.pub"
PREREQ_PACKAGES=(jq procps procps-ng ca-certificates tar bash busybox-extras fuse3 tmux)
ALPINE_MIRROR_URL="https://dl-cdn.alpinelinux.org/alpine/edge/main"

mkdir -p "$PREPARE_DIR" "$VALIDATE_DIR" "$CLEANUP_DIR" "$PROBE_DIR" "$PREREQ_APK_DIR" "$PREREQ_REPO_DIR" "$PREREQ_FETCH_ROOT"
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

print_log_summary() {
  find "$EVIDENCE_DIR" -maxdepth 5 -type f -printf 'log: %p (%s bytes)\n' 2>/dev/null | sort >&2 || true
}

is_generated_instance_name() {
  case "$1" in
  ah-incus-apk-base-* | ah-incus-apk-clone-*) return 0 ;;
  *) return 1 ;;
  esac
}

is_generated_network_name() {
  case "$1" in
  ahapk*) return 0 ;;
  *) return 1 ;;
  esac
}

network_exists() {
  local network_name=$1
  incus_cmd network show "$network_name" >/dev/null 2>&1
}

assert_network_absent() {
  local network_name=$1
  if network_exists "$network_name"; then
    printf '%s: refusing to reuse existing Incus network: %s\n' "$SCRIPT_NAME" "$network_name" >&2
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

assert_instance_absent() {
  local instance_name=$1
  if instance_exists "$instance_name"; then
    printf '%s: refusing to reuse existing Incus instance: %s\n' "$SCRIPT_NAME" "$instance_name" >&2
    exit 1
  fi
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
    incus_cmd info "$instance_name" --show-log >"$out_dir/$key-before-delete-info.stdout.log" 2>"$out_dir/$key-before-delete-info.stderr.log" || true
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

delete_network_with_evidence() {
  local network_name=$1
  local out_dir=$2
  local key=$3
  mkdir -p "$out_dir"

  if ! is_generated_network_name "$network_name"; then
    printf '%s: refusing to clean non-generated Incus network name: %s\n' "$SCRIPT_NAME" "$network_name" >&2
    return 1
  fi

  local existed_before=false
  local deleted=false
  local exists_after=false

  if network_exists "$network_name"; then
    existed_before=true
    incus_cmd network show "$network_name" >"$out_dir/$key-before-delete-network.stdout.log" 2>"$out_dir/$key-before-delete-network.stderr.log" || true
    if incus_cmd network delete "$network_name" >"$out_dir/$key-delete-network.stdout.log" 2>"$out_dir/$key-delete-network.stderr.log"; then
      deleted=true
    fi
  else
    incus_cmd network show "$network_name" >"$out_dir/$key-before-delete-network.stdout.log" 2>"$out_dir/$key-before-delete-network.stderr.log" || true
  fi

  if network_exists "$network_name"; then
    exists_after=true
    incus_cmd network show "$network_name" >"$out_dir/$key-after-delete-network.stdout.log" 2>"$out_dir/$key-after-delete-network.stderr.log" || true
  else
    incus_cmd network show "$network_name" >"$out_dir/$key-after-delete-network.stdout.log" 2>"$out_dir/$key-after-delete-network.stderr.log" || true
  fi

  python3 - "$out_dir/$key-network-cleanup.json" "$network_name" "$existed_before" "$deleted" "$exists_after" <<'PY'
import datetime as dt
import json
import sys

path, network_name, existed_before, deleted, exists_after = sys.argv[1:]
payload = {
    "network": network_name,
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

# --keep hands a finished base to a workload runner. A failed preparation has
# nothing to hand over, and its caller never learns the names, so everything
# goes, whatever --keep says.
cleanup_on_failure() {
  # Only what this run created: a name that was taken belongs to somebody else.
  if [ "$CREATED_VALIDATION_CLONE" -eq 1 ]; then
    delete_instance_with_evidence "$VALIDATION_CLONE" "$CLEANUP_DIR/failure" "validation-clone" || true
  fi
  if [ "$CREATED_BASE" -eq 1 ]; then
    delete_instance_with_evidence "$BASE_INSTANCE" "$CLEANUP_DIR/failure" "base" || true
  fi
  if [ "$CREATED_NETWORK" -eq 1 ]; then
    delete_network_with_evidence "$NETWORK_NAME" "$CLEANUP_DIR/failure" "network" || true
  fi
}

on_exit() {
  local status=$?
  if [ "$status" -ne 0 ]; then
    cleanup_on_failure
    printf 'incus_apk_package_base_prepare failed\n' >&2
    printf 'evidence: %s\n' "$EVIDENCE_DIR" >&2
    print_log_summary
  fi
  exit "$status"
}

probe_incus_daemon() {
  local status=0
  set +e
  run_capture "$PROBE_DIR" "incus-version" incus version
  status=$?
  set -e
  if [ "$status" -ne 0 ]; then
    printf '%s: Incus command or daemon is unavailable\n' "$SCRIPT_NAME" >&2
    exit 1
  fi

  set +e
  # Reachability only: on a shared host the server's settings and its projects
  # describe other people's machines, so they stay out of the evidence.
  incus info >/dev/null 2>"$PROBE_DIR/incus-info.stderr.log"
  status=$?
  set -e
  if [ "$status" -ne 0 ]; then
    printf '%s: Incus daemon is not reachable\n' "$SCRIPT_NAME" >&2
    exit 1
  fi
}

select_project() {
  if [ -n "$INCUS_PROJECT" ]; then
    return
  fi
  run_capture "$PREPARE_DIR" "incus-project-current" incus project get-current
  INCUS_PROJECT=$(tr -d '\n' <"$PREPARE_DIR/incus-project-current.stdout.log")
  [ -n "$INCUS_PROJECT" ] || INCUS_PROJECT=default
}

select_image() {
  if [ -n "${AH_INCUS_APK_IMAGE_REF:-}" ]; then
    IMAGE_REF_SOURCE=env_local_cached
    if [[ "$IMAGE_REF" == *:* ]]; then
      printf '%s: AH_INCUS_APK_IMAGE_REF must be a local cached alias or fingerprint, not a remote reference: %s\n' "$SCRIPT_NAME" "$IMAGE_REF" >&2
      exit 1
    fi
    run_incus_capture "$PREPARE_DIR" "incus-image-list-selected" image list "$IMAGE_REF" --format=json
    python3 - "$PREPARE_DIR/incus-image-list-selected.stdout.log" "$SELECTED_IMAGE_JSON" "$IMAGE_REF" "$IMAGE_REF_SOURCE" <<'PY'
import json
import sys

image_list_path, selected_path, image_ref, source = sys.argv[1:]
with open(image_list_path, "r", encoding="utf-8") as f:
    images = json.load(f)
if not isinstance(images, list):
    raise SystemExit("incus image list did not return a JSON list")
candidates = [image for image in images if image.get("type") == "container"]
if not candidates:
    raise SystemExit(f"local cached Incus image {image_ref!r} was not found")
selected = candidates[0]
payload = {
    "selected": True,
    "image_ref": image_ref,
    "image_ref_source": source,
    "local_cached_required": True,
    "fingerprint": selected.get("fingerprint"),
    "metadata": selected,
}
with open(selected_path, "w", encoding="utf-8") as f:
    json.dump(payload, f, indent=2, sort_keys=True)
    f.write("\n")
PY
  else
    IMAGE_REF_SOURCE=remote_default_alpine_edge
    python3 - "$SELECTED_IMAGE_JSON" "$IMAGE_REF" "$IMAGE_REF_SOURCE" <<'PY'
import json
import sys

path, image_ref, source = sys.argv[1:]
payload = {
    "selected": True,
    "image_ref": image_ref,
    "image_ref_source": source,
    "local_cached_required": False,
    "documented_remote_default": "images:alpine/edge",
}
with open(path, "w", encoding="utf-8") as f:
    json.dump(payload, f, indent=2, sort_keys=True)
    f.write("\n")
PY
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

instance_is_stopped() {
  incus_cmd list "$1" --format=json | python3 -c '
import json, sys
found = [i for i in json.load(sys.stdin) if i.get("name") == sys.argv[1]]
sys.exit(0 if found and found[0].get("status") == "Stopped" else 1)
' "$1"
}

stop_instance() {
  local instance_name=$1
  local out_dir=$2
  local key=$3
  if ! run_incus_capture "$out_dir" "$key-stop" stop "$instance_name" --timeout=30; then
    # A slow guest can finish its own shutdown just after the timeout. The
    # forced stop then fails because nothing runs any more, which is no failure.
    run_incus_capture "$out_dir" "$key-stop-force" stop "$instance_name" --force ||
      instance_is_stopped "$instance_name"
  fi
}

create_network() {
  assert_network_absent "$NETWORK_NAME"
  CREATED_NETWORK=1
  run_incus_capture "$PREPARE_DIR" "network-create" network create "$NETWORK_NAME" ipv4.address=auto ipv4.nat=true ipv6.address=none
  run_incus_capture "$PREPARE_DIR" "network-show-after-create" network show "$NETWORK_NAME"
  NETWORK_ADDRESS=$(incus_cmd network get "$NETWORK_NAME" ipv4.address)
  NETWORK_GATEWAY=${NETWORK_ADDRESS%%/*}
  local prefix
  prefix=$(printf '%s\n' "$NETWORK_GATEWAY" | sed -E 's/^([0-9]+[.][0-9]+[.][0-9]+)[.][0-9]+$/\1/')
  if [ "$prefix" = "$NETWORK_GATEWAY" ]; then
    printf '%s: unable to derive IPv4 prefix from generated Incus network address: %s\n' "$SCRIPT_NAME" "$NETWORK_ADDRESS" >&2
    exit 1
  fi
  STATIC_ADDRESS="$prefix.20/24"
}

fetch_prereq_apks() {
  # Build a minimal host-side apk root so `apk fetch --root` does not touch
  # the real host system, then fetch the prerequisite closure from the
  # Alpine edge mirror by URL with --allow-untrusted so unsigned mirror
  # downloads succeed even on hosts without the Alpine signing keys.
  mkdir -p "$PREREQ_FETCH_ROOT/etc/apk" "$PREREQ_FETCH_ROOT/lib/apk/db" "$PREREQ_FETCH_ROOT/var/cache/apk"
  : >"$PREREQ_FETCH_ROOT/lib/apk/db/installed"
  : >"$PREREQ_FETCH_ROOT/lib/apk/db/lock"
  : >"$PREREQ_FETCH_ROOT/lib/apk/db/scripts.tar"
  : >"$PREREQ_FETCH_ROOT/lib/apk/db/triggers"
  printf '%s\n' "$ALPINE_MIRROR_URL" >"$PREREQ_FETCH_ROOT/etc/apk/repositories"

  (
    cd "$PREREQ_APK_DIR"
    apk fetch \
      --no-cache \
      --quiet \
      --root "$PREREQ_FETCH_ROOT" \
      --arch x86_64 \
      --repositories-file "$PREREQ_FETCH_ROOT/etc/apk/repositories" \
      --allow-untrusted \
      --recursive \
      "${PREREQ_PACKAGES[@]}"
  ) >"$EVIDENCE_DIR/prereq-apk-fetch.stdout.log" 2>"$EVIDENCE_DIR/prereq-apk-fetch.stderr.log"

  if ! ls "$PREREQ_APK_DIR"/*.apk >/dev/null 2>&1; then
    printf '%s: host apk fetch did not produce any .apk files\n' "$SCRIPT_NAME" >&2
    exit 1
  fi
  find "$PREREQ_APK_DIR" -name '*.apk' -type f -printf '%p %s bytes\n' | sort >"$EVIDENCE_DIR/prereq-apks.txt"
}

# Sign the local index with a key made for this run; push_prereq_repo installs
# the public half in the guest, so the drivers' plain `apk add` trusts the
# repository without --allow-untrusted. The packages in it keep Alpine's own
# signatures. Format: a gzipped tar segment without end-of-archive blocks,
# holding .SIGN.RSA256.<key name>, put before the index
# (https://wiki.alpinelinux.org/wiki/Apk_spec, "Signature").
sign_prereq_index() {
  local index=$1
  local key_dir
  key_dir=$(mktemp -d)
  (
    # The key signs this one index and must not outlive the step, also when it fails.
    trap 'rm -rf -- "${key_dir:?}"' EXIT
    openssl genrsa -out "$key_dir/key.pem" 4096 2>/dev/null
    openssl rsa -in "$key_dir/key.pem" -pubout -out "$PREREQ_REPO_DIR/$PREREQ_KEY_NAME" 2>/dev/null
    openssl dgst -sha256 -sign "$key_dir/key.pem" -out "$key_dir/signature" "$index"
    python3 -I - "$index" "$key_dir/signature" ".SIGN.RSA256.$PREREQ_KEY_NAME" <<'PY'
import gzip
import sys
import tarfile

index_path, signature_path, member = sys.argv[1:]
with open(index_path, "rb") as f:
    index = f.read()
with open(signature_path, "rb") as f:
    signature = f.read()
info = tarfile.TarInfo(member)
info.size = len(signature)
info.mode = 0o644
segment = info.tobuf(format=tarfile.USTAR_FORMAT) + signature
segment += b"\0" * (-len(segment) % tarfile.BLOCKSIZE)
with open(index_path, "wb") as f:
    f.write(gzip.compress(segment, mtime=0) + index)
PY
  )
}

build_prereq_repo() {
  # apk 3.x resolves <repo>/<arch>/APKINDEX.tar.gz when the repository entry
  # is a directory path. The upstream Alpine mirror co-locates noarch .apk
  # files inside the x86_64 directory and the upstream index rewrites every
  # package's recorded arch to the host arch so apk fetches each .apk from
  # the same directory. Mirror that layout: copy every .apk into x86_64/
  # and pass --rewrite-arch x86_64 to apk index so noarch entries are not
  # left pointing at a noarch/ subdirectory that does not exist.
  local arch_dir="$PREREQ_REPO_DIR/x86_64"
  mkdir -p "$arch_dir"
  cp "$PREREQ_APK_DIR"/*.apk "$arch_dir/"
  (
    cd "$arch_dir"
    apk index \
      --allow-untrusted \
      --rewrite-arch x86_64 \
      --output APKINDEX.tar.gz \
      *.apk
  ) >"$EVIDENCE_DIR/prereq-repo-apk-index.stdout.log" 2>"$EVIDENCE_DIR/prereq-repo-apk-index.stderr.log"
  test -f "$arch_dir/APKINDEX.tar.gz"
  sign_prereq_index "$arch_dir/APKINDEX.tar.gz"
  find "$PREREQ_REPO_DIR" -type f -printf '%p %s bytes\n' | sort >"$EVIDENCE_DIR/prereq-repo.txt"
}

push_prereq_repo() {
  local instance_name=$1
  local out_dir=$2
  run_incus_capture "$out_dir" "base-prereq-repo-dir" exec "$instance_name" -- mkdir -p /opt/agent-harbor-apk-prereq-repo
  run_incus_capture "$out_dir" "base-prereq-repo-push" file push --recursive --create-dirs "$PREREQ_REPO_DIR"/* "$instance_name/opt/agent-harbor-apk-prereq-repo/"
  # Replace /etc/apk/repositories with only the local file repo. apk reads
  # one line per repository; prefixing a file path with no scheme is the
  # canonical apk-tools way to enable a local directory repo.
  run_incus_capture "$out_dir" "base-prereq-repo-configure" exec "$instance_name" -- sh -lc 'set -eu
mkdir -p /etc/apk
cp -f /etc/apk/repositories /etc/apk/repositories.orig 2>/dev/null || true
printf "%s\n" "/opt/agent-harbor-apk-prereq-repo" >/etc/apk/repositories
mkdir -p /etc/apk/keys
cp /opt/agent-harbor-apk-prereq-repo/*.rsa.pub /etc/apk/keys/
cat /etc/apk/repositories'
}

write_marker() {
  python3 - "$MARKER_JSON" "$run_id" "$generated_at" "$BASE_ARTIFACT_ID" "$IMAGE_REF" "$IMAGE_REF_SOURCE" "$EVIDENCE_DIR" "$MARKER_PATH" <<'PY'
import json
import sys

(
    path,
    run_id,
    generated_at,
    base_artifact_id,
    image_ref,
    image_ref_source,
    evidence_dir,
    marker_path,
) = sys.argv[1:]
payload = {
    "schema": "agent-harbor.incus-apk-package-base.marker.v1",
    "run_id": run_id,
    "generated_at": generated_at,
    "base_artifact_id": base_artifact_id,
    "image_ref": image_ref,
    "image_ref_source": image_ref_source,
    "evidence_dir": evidence_dir,
    "marker_path": marker_path,
}
with open(path, "w", encoding="utf-8") as f:
    json.dump(payload, f, indent=2, sort_keys=True)
    f.write("\n")
PY
}

write_env_file() {
  python3 - "$ENV_FILE" "$run_id" "$EVIDENCE_DIR" "$INCUS_PROJECT" "$BASE_INSTANCE" "$SNAPSHOT_NAME" "$VALIDATION_CLONE" "$BASE_ARTIFACT_ID" "$RESOURCE_ID" "$IMAGE_REF" "$IMAGE_REF_SOURCE" "$MARKER_PATH" "$NETWORK_NAME" "$NETWORK_ADDRESS" "$NETWORK_GATEWAY" "$STATIC_ADDRESS" <<'PY'
import shlex
import sys

(
    env_file,
    run_id,
    evidence_dir,
    project,
    base_instance,
    snapshot_name,
    validation_clone,
    base_artifact_id,
    resource_id,
    image_ref,
    image_ref_source,
    marker_path,
    network_name,
    network_address,
    network_gateway,
    static_address,
) = sys.argv[1:]

env_vars = {
    "AH_INCUS_APK_BASE_RUN_ID": run_id,
    "AH_INCUS_APK_BASE_EVIDENCE_DIR": evidence_dir,
    "AH_INCUS_APK_PROJECT": project,
    "AH_INCUS_APK_BASE_INSTANCE": base_instance,
    "AH_INCUS_APK_SNAPSHOT_NAME": snapshot_name,
    "AH_INCUS_APK_CLONE_INSTANCE": validation_clone,
    "AH_INCUS_APK_BASE_ARTIFACT_ID": base_artifact_id,
    "AH_INCUS_APK_RESOURCE_ID": resource_id,
    "AH_INCUS_APK_IMAGE_REF": image_ref,
    "AH_INCUS_APK_IMAGE_REF_SOURCE": image_ref_source,
    "AH_INCUS_APK_MARKER_PATH": marker_path,
    "AH_INCUS_APK_NETWORK_NAME": network_name,
    "AH_INCUS_APK_NETWORK_ADDRESS": network_address,
    "AH_INCUS_APK_NETWORK_GATEWAY": network_gateway,
    "AH_INCUS_APK_STATIC_ADDRESS": static_address,
}
with open(env_file, "w", encoding="utf-8") as f:
    f.write("# Generated by prepare-incus-apk-package-base.sh\n")
    f.write(f"# evidence_dir={evidence_dir}\n")
    for key in sorted(env_vars):
        f.write(f"export {key}={shlex.quote(str(env_vars[key]))}\n")
PY
}

write_prepare_record() {
  python3 - "$PREPARE_RECORD_JSON" "$run_id" "$generated_at" "$INCUS_PROJECT" "$BASE_INSTANCE" "$SNAPSHOT_NAME" "$VALIDATION_CLONE" "$BASE_ARTIFACT_ID" "$RESOURCE_ID" "$IMAGE_REF" "$IMAGE_REF_SOURCE" "$EVIDENCE_DIR" "$ENV_FILE" "$KEEP_RESOURCES" "$MARKER_PATH" "$NETWORK_NAME" "$NETWORK_ADDRESS" "$NETWORK_GATEWAY" "$STATIC_ADDRESS" <<'PY'
import json
import sys

(
    record_path,
    run_id,
    generated_at,
    project,
    base_instance,
    snapshot_name,
    validation_clone,
    base_artifact_id,
    resource_id,
    image_ref,
    image_ref_source,
    evidence_dir,
    env_file,
    keep_resources,
    marker_path,
    network_name,
    network_address,
    network_gateway,
    static_address,
) = sys.argv[1:]
payload = {
    "status": "prepared",
    "run_id": run_id,
    "generated_at": generated_at,
    "project": project,
    "base_instance": base_instance,
    "snapshot_name": snapshot_name,
    "validation_clone": validation_clone,
    "base_artifact_id": base_artifact_id,
    "resource_id": resource_id,
    "image_ref": image_ref,
    "image_ref_source": image_ref_source,
    "evidence_dir": evidence_dir,
    "env_file": env_file,
    "keep_requested": keep_resources == "true",
    "prepared_marker_path": marker_path,
    "network_name": network_name,
    "network_address": network_address,
    "network_gateway": network_gateway,
    "static_address": static_address,
    "package_manager": "apk",
    "distribution": "alpine",
}
with open(record_path, "w", encoding="utf-8") as f:
    json.dump(payload, f, indent=2, sort_keys=True)
    f.write("\n")
PY
}

write_keep_record() {
  python3 - "$CLEANUP_DIR/base-kept.json" "$BASE_INSTANCE" "$SNAPSHOT_NAME" "$BASE_ARTIFACT_ID" "$NETWORK_NAME" <<'PY'
import datetime as dt
import json
import sys

path, base_instance, snapshot_name, base_artifact_id, network_name = sys.argv[1:]
payload = {
    "base_instance": base_instance,
    "snapshot_name": snapshot_name,
    "base_artifact_id": base_artifact_id,
    "network_name": network_name,
    "kept": True,
    "recorded_at": dt.datetime.now(dt.timezone.utc)
    .isoformat(timespec="milliseconds")
    .replace("+00:00", "Z"),
}
with open(path, "w", encoding="utf-8") as f:
    json.dump(payload, f, indent=2, sort_keys=True)
    f.write("\n")
PY
}

write_assertions() {
  python3 - "$ASSERTIONS_JSON" "$EVIDENCE_DIR" "$SELECTED_IMAGE_JSON" "$PREPARE_RECORD_JSON" "$CLEANUP_DIR" "$KEEP_RESOURCES" "$BASE_INSTANCE" "$VALIDATION_CLONE" "$BASE_ARTIFACT_ID" "$NETWORK_NAME" <<'PY'
import json
import sys
from pathlib import Path
from typing import Any

(
    assertions_path,
    evidence_dir,
    selected_image_path,
    prepare_record_path,
    cleanup_dir,
    keep_resources,
    base_instance,
    validation_clone,
    base_artifact_id,
    network_name,
) = sys.argv[1:]


def load_json(path: Path, default: Any) -> Any:
    try:
        with path.open("r", encoding="utf-8") as f:
            return json.load(f)
    except (FileNotFoundError, json.JSONDecodeError):
        return default


cleanup = Path(cleanup_dir)
selected = load_json(Path(selected_image_path), {})
prepare = load_json(Path(prepare_record_path), {})
clone_cleanup = load_json(cleanup / "validation-clone-cleanup.json", {})
base_cleanup = load_json(cleanup / "base-cleanup.json", {})
network_cleanup = load_json(cleanup / "network-network-cleanup.json", {})
base_kept = load_json(cleanup / "base-kept.json", {})

keep = keep_resources == "true"
checks = {
    "image_selected": selected.get("selected") is True,
    "prepared_record_written": prepare.get("status") == "prepared",
    "base_artifact_id_incus_snapshot": str(base_artifact_id).startswith("incus-snapshot:"),
    "validation_clone_generated": str(validation_clone).startswith("ah-incus-apk-clone-"),
    "validation_clone_deleted": clone_cleanup.get("exists_after_cleanup") is False,
    "base_kept_or_deleted": (
        base_kept.get("kept") is True
        if keep
        else base_cleanup.get("exists_after_cleanup") is False
    ),
    "network_generated": str(network_name).startswith("ahapk"),
    "network_kept_or_deleted": (
        base_kept.get("network_name") == network_name
        if keep
        else network_cleanup.get("exists_after_cleanup") is False
    ),
}
failures = [name for name, passed in checks.items() if not passed]
payload = {
    "status": "passed" if not failures else "failed",
    "evidence_dir": evidence_dir,
    "base_instance": base_instance,
    "validation_clone": validation_clone,
    "base_artifact_id": base_artifact_id,
    "network_name": network_name,
    "keep_requested": keep,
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
  trap on_exit EXIT
  need apk
  need openssl
  need curl
  need incus
  need python3
  need sed
  need tr

  log "Incus APK package base evidence dir: $EVIDENCE_DIR"
  probe_incus_daemon
  select_project
  BASE_ARTIFACT_ID="incus-snapshot:$INCUS_PROJECT/$BASE_INSTANCE@$SNAPSHOT_NAME"
  printf '%s\n' "$INCUS_PROJECT" >"$EVIDENCE_DIR/incus-project.txt"

  log "selecting Incus image $IMAGE_REF"
  select_image

  assert_instance_absent "$BASE_INSTANCE"
  assert_instance_absent "$VALIDATION_CLONE"
  create_network
  fetch_prereq_apks
  build_prereq_repo
  write_marker
  write_env_file

  {
    printf 'run_id=%s\n' "$run_id"
    printf 'generated_at=%s\n' "$generated_at"
    printf 'repo_root=%s\n' "$REPO_ROOT"
    printf 'incus_project=%s\n' "$INCUS_PROJECT"
    printf 'image_ref=%s\n' "$IMAGE_REF"
    printf 'image_ref_source=%s\n' "$IMAGE_REF_SOURCE"
    printf 'base_instance=%s\n' "$BASE_INSTANCE"
    printf 'snapshot_name=%s\n' "$SNAPSHOT_NAME"
    printf 'validation_clone=%s\n' "$VALIDATION_CLONE"
    printf 'network_name=%s\n' "$NETWORK_NAME"
    printf 'network_address=%s\n' "$NETWORK_ADDRESS"
    printf 'network_gateway=%s\n' "$NETWORK_GATEWAY"
    printf 'static_address=%s\n' "$STATIC_ADDRESS"
    printf 'base_artifact_id=%s\n' "$BASE_ARTIFACT_ID"
  } >"$EVIDENCE_DIR/host-environment.txt"

  log "initializing base instance $BASE_INSTANCE from $IMAGE_REF"
  CREATED_BASE=1
  run_incus_capture "$PREPARE_DIR" "base-init" init "$IMAGE_REF" "$BASE_INSTANCE" --no-profiles --network "$NETWORK_NAME" --storage default
  run_incus_capture "$PREPARE_DIR" "base-config-after-init" config show "$BASE_INSTANCE"

  log "starting base instance and installing APK prerequisites"
  run_incus_capture "$PREPARE_DIR" "base-start" start "$BASE_INSTANCE"
  wait_exec_ready "$BASE_INSTANCE" "$PREPARE_DIR" "base"
  run_incus_capture "$PREPARE_DIR" "base-os-release" exec "$BASE_INSTANCE" -- cat /etc/os-release
  push_prereq_repo "$BASE_INSTANCE" "$PREPARE_DIR"
  run_incus_capture "$PREPARE_DIR" "base-apk-update" exec "$BASE_INSTANCE" -- apk update --allow-untrusted
  run_incus_capture "$PREPARE_DIR" "base-apk-prereqs" exec "$BASE_INSTANCE" -- sh -lc 'set -eu; apk add --allow-untrusted --no-cache jq procps-ng ca-certificates tar bash busybox-extras fuse3 tmux'
  run_incus_capture "$PREPARE_DIR" "base-apk-driver-prereqs" exec "$BASE_INSTANCE" -- sh -lc 'set -eu; apk add --allow-untrusted --no-cache --quiet jq procps-ng ca-certificates fuse3 tmux'
  run_incus_capture "$PREPARE_DIR" "base-apk-repositories" exec "$BASE_INSTANCE" -- cat /etc/apk/repositories
  run_incus_capture "$PREPARE_DIR" "base-prereq-validation" exec "$BASE_INSTANCE" -- sh -lc 'set -eu; . /etc/os-release; case "${ID:-}" in alpine) ;; *) echo "expected Alpine Linux, got ID=${ID:-unknown}" >&2; exit 20;; esac; case "${NAME:-}" in "Alpine Linux") ;; *) echo "expected NAME=Alpine Linux, got NAME=${NAME:-unknown}" >&2; exit 21;; esac; command -v apk; command -v jq; command -v ps; command -v tar; command -v bash; command -v fusermount3 || apk info -e fuse3; apk info -e jq; apk info -e ca-certificates; apk info -e tar; apk info -e bash; apk info -e fuse3; apk info -e tmux; test -f /opt/agent-harbor-apk-prereq-repo/x86_64/APKINDEX.tar.gz; grep -q "^/opt/agent-harbor-apk-prereq-repo" /etc/apk/repositories; ! grep -q "^https://" /etc/apk/repositories || { echo "external Alpine mirror still enabled" >&2; exit 22; }'
  run_incus_capture "$PREPARE_DIR" "base-file-push-marker" file push --create-dirs "$MARKER_JSON" "$BASE_INSTANCE$MARKER_PATH"
  run_incus_capture "$PREPARE_DIR" "base-file-pull-marker" file pull "$BASE_INSTANCE$MARKER_PATH" "$PREPARE_DIR/base-marker-readback.json"

  log "stopping base instance and creating snapshot $SNAPSHOT_NAME"
  stop_instance "$BASE_INSTANCE" "$PREPARE_DIR" "base-before-snapshot"
  run_incus_capture "$PREPARE_DIR" "snapshot-create" snapshot create "$BASE_INSTANCE" "$SNAPSHOT_NAME"
  run_incus_capture "$PREPARE_DIR" "snapshot-show" snapshot show "$BASE_INSTANCE" "$SNAPSHOT_NAME"
  run_incus_capture "$PREPARE_DIR" "base-info-after-snapshot" info "$BASE_INSTANCE"

  log "validating disposable clone $VALIDATION_CLONE"
  CREATED_VALIDATION_CLONE=1
  run_incus_capture "$VALIDATE_DIR" "clone-copy-from-snapshot" copy "$BASE_INSTANCE/$SNAPSHOT_NAME" "$VALIDATION_CLONE"
  run_incus_capture "$VALIDATE_DIR" "clone-start" start "$VALIDATION_CLONE"
  wait_exec_ready "$VALIDATION_CLONE" "$VALIDATE_DIR" "clone"
  run_incus_capture "$VALIDATE_DIR" "clone-prereq-validation" exec "$VALIDATION_CLONE" -- sh -lc 'set -eu; . /etc/os-release; case "${ID:-}" in alpine) ;; *) echo "expected Alpine Linux, got ID=${ID:-unknown}" >&2; exit 20;; esac; command -v apk; command -v jq; command -v ps; command -v tar; command -v bash; command -v fusermount3 || apk info -e fuse3; test -f /opt/agent-harbor-apk-prereq-repo/x86_64/APKINDEX.tar.gz; grep -q "^/opt/agent-harbor-apk-prereq-repo" /etc/apk/repositories; apk add --allow-untrusted --no-cache --quiet jq procps-ng ca-certificates fuse3 tmux; test -f /var/lib/agent-harbor/incus-apk-package-base-marker.json'
  run_incus_capture "$VALIDATE_DIR" "clone-marker-readback" file pull "$VALIDATION_CLONE$MARKER_PATH" "$VALIDATE_DIR/clone-marker-readback.json"
  delete_instance_with_evidence "$VALIDATION_CLONE" "$CLEANUP_DIR" "validation-clone"
  CREATED_VALIDATION_CLONE=0

  write_prepare_record
  if [ "$KEEP_RESOURCES" = true ]; then
    write_keep_record
  else
    delete_instance_with_evidence "$BASE_INSTANCE" "$CLEANUP_DIR" "base"
    CREATED_BASE=0
    delete_network_with_evidence "$NETWORK_NAME" "$CLEANUP_DIR" "network"
    CREATED_NETWORK=0
  fi
  write_assertions

  trap - EXIT
  printf 'incus_apk_package_base_prepare passed\n'
  printf 'evidence: %s\n' "$EVIDENCE_DIR"
  printf 'env_file: %s\n' "$ENV_FILE"
}

main "$@"
