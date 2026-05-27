#!/usr/bin/env bash
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

set -euo pipefail

SCRIPT_DIR=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)
REPO_ROOT=$(cd "$SCRIPT_DIR/../.." && pwd)

VALIDATE_AFTER_BUILD=false
if [ "${1:-}" = "--validate" ]; then
  VALIDATE_AFTER_BUILD=true
  shift
fi
if [ "$#" -ne 0 ]; then
  printf 'usage: %s [--validate]\n' "$0" >&2
  exit 2
fi

run_id="$(date -u +%Y%m%dT%H%M%SZ)-$$"
run_tag_component=$(printf '%s' "$run_id" | tr '[:upper:]' '[:lower:]')
generated_at="$(date -u +%Y-%m-%dT%H:%M:%SZ)"
EVIDENCE_DIR="$REPO_ROOT/target/test-logs/native-linux-package-base-images/$run_id"
LOCK_DIR="$REPO_ROOT/target/test-locks"
LOCK_FILE="$LOCK_DIR/native-linux-package-base-images.lock"
HOST_LOG="$EVIDENCE_DIR/host.log"
RECORDS_JSONL="$EVIDENCE_DIR/images.jsonl"
IMAGES_JSON="$EVIDENCE_DIR/images.json"
ENV_FILE="$EVIDENCE_DIR/env.sh"
IMAGE_REPO=${AH_NATIVE_LINUX_PACKAGE_BASE_IMAGE_REPO:-agent-harbor/native-linux-package-base}

mkdir -p "$EVIDENCE_DIR" "$LOCK_DIR"
: >"$HOST_LOG"
: >"$RECORDS_JSONL"

failure_report() {
  local status=$?
  if [ "$status" -eq 0 ]; then
    return
  fi

  printf 'linux_native_package_base_images_prepare failed\n' >&2
  printf 'evidence: %s\n' "$EVIDENCE_DIR" >&2
  find "$EVIDENCE_DIR" -maxdepth 2 -type f -printf 'log: %p (%s bytes)\n' 2>/dev/null | sort >&2 || true
}
trap failure_report EXIT

log() {
  printf '%s %s\n' "$(date -u +%Y-%m-%dT%H:%M:%SZ)" "$*" >>"$HOST_LOG"
}

need() {
  if ! command -v "$1" >/dev/null 2>&1; then
    log "missing required command: $1"
    exit 1
  fi
}

sha256_file() {
  sha256sum "$1" | awk '{ print $1 }'
}

fingerprint_for() {
  local kind=$1
  local source_image=$2
  local source_image_id=$3
  local packages=$4
  local script_hash=$5

  {
    printf 'kind=%s\n' "$kind"
    printf 'source_image=%s\n' "$source_image"
    printf 'source_image_id=%s\n' "$source_image_id"
    printf 'packages=%s\n' "$packages"
    printf 'script_hash=%s\n' "$script_hash"
  } | sha256sum | awk '{ print substr($1, 1, 16) }'
}

write_dockerfile() {
  local kind=$1
  local dockerfile=$2

  case "$kind" in
  deb)
    cat >"$dockerfile" <<'DOCKERFILE'
ARG SOURCE_IMAGE
FROM ${SOURCE_IMAGE}

RUN set -eux; \
    apt-get update -qq; \
    apt-get install -y --no-install-recommends \
      bash \
      ca-certificates \
      coreutils \
      findutils \
      fuse3 \
      jq \
      procps \
      tmux \
      util-linux; \
    command -v bash; \
    command -v dpkg-query; \
    command -v jq; \
    command -v ps; \
    command -v tmux; \
    dpkg-query -W bash ca-certificates fuse3 jq procps tmux >/dev/null; \
    rm -rf /var/lib/apt/lists/*
DOCKERFILE
    ;;
  rpm)
    cat >"$dockerfile" <<'DOCKERFILE'
ARG SOURCE_IMAGE
FROM ${SOURCE_IMAGE}

RUN set -eux; \
    dnf install -y \
      bash \
      ca-certificates \
      coreutils \
      findutils \
      fuse3 \
      jq \
      procps-ng \
      tmux \
      util-linux; \
    command -v bash; \
    command -v dnf; \
    command -v jq; \
    command -v ps; \
    command -v rpm; \
    command -v tmux; \
    rpm -q bash ca-certificates fuse3 jq procps-ng tmux >/dev/null; \
    dnf clean all; \
    rm -rf /var/cache/dnf
DOCKERFILE
    ;;
  apk)
    cat >"$dockerfile" <<'DOCKERFILE'
ARG SOURCE_IMAGE
FROM ${SOURCE_IMAGE}

RUN set -eux; \
    apk add --no-cache \
      bash \
      ca-certificates \
      coreutils \
      findutils \
      fuse3 \
      jq \
      procps \
      tmux \
      util-linux; \
    command -v apk; \
    command -v bash; \
    command -v jq; \
    command -v ps; \
    command -v tmux; \
    apk info -e bash ca-certificates fuse3 jq procps tmux >/dev/null
DOCKERFILE
    ;;
  pacman)
    cat >"$dockerfile" <<'DOCKERFILE'
ARG SOURCE_IMAGE
FROM ${SOURCE_IMAGE}

RUN set -eux; \
    pacman -Sy --noconfirm --needed \
      bash \
      ca-certificates \
      coreutils \
      findutils \
      fuse3 \
      jq \
      libarchive \
      procps-ng \
      tmux \
      util-linux; \
    command -v bash; \
    command -v bsdtar; \
    command -v jq; \
    command -v pacman; \
    command -v ps; \
    command -v tmux; \
    pacman -Q bash ca-certificates fuse3 jq libarchive procps-ng tmux >/dev/null; \
    pacman -Scc --noconfirm
DOCKERFILE
    ;;
  *)
    printf 'unknown image kind: %s\n' "$kind" >&2
    exit 1
    ;;
  esac
}

append_image_record() {
  local kind=$1
  local source_image=$2
  local source_image_id=$3
  local packages=$4
  local fingerprint=$5
  local stable_tag=$6
  local fingerprint_tag=$7
  local run_tag=$8
  local dockerfile=$9
  local build_log=${10}
  local inspect_json=${11}

  python3 - "$RECORDS_JSONL" "$kind" "$source_image" "$source_image_id" \
    "$packages" "$fingerprint" "$stable_tag" "$fingerprint_tag" "$run_tag" \
    "$dockerfile" "$build_log" "$inspect_json" <<'PY'
import json
import sys

(
    records_path,
    kind,
    source_image,
    source_image_id,
    packages,
    fingerprint,
    stable_tag,
    fingerprint_tag,
    run_tag,
    dockerfile,
    build_log,
    inspect_json,
) = sys.argv[1:]
record = {
    "kind": kind,
    "source_image": source_image,
    "source_image_id": source_image_id,
    "packages": packages.split(),
    "fingerprint": fingerprint,
    "stable_tag": stable_tag,
    "fingerprint_tag": fingerprint_tag,
    "run_tag": run_tag,
    "dockerfile": dockerfile,
    "build_log": build_log,
    "inspect_json": inspect_json,
}
with open(records_path, "a", encoding="utf-8") as f:
    f.write(json.dumps(record, sort_keys=True) + "\n")
PY
}

write_outputs() {
  python3 - "$RECORDS_JSONL" "$IMAGES_JSON" "$ENV_FILE" "$run_id" "$generated_at" "$EVIDENCE_DIR" <<'PY'
import json
import shlex
import sys

records_path, images_path, env_path, run_id, generated_at, evidence_dir = sys.argv[1:]
records = []
with open(records_path, "r", encoding="utf-8") as f:
    for line in f:
        line = line.strip()
        if line:
            records.append(json.loads(line))

by_kind = {record["kind"]: record for record in records}
required = ["deb", "rpm", "apk", "pacman"]
missing = [kind for kind in required if kind not in by_kind]
if missing:
    raise SystemExit(f"missing image records: {', '.join(missing)}")

image_vars = {
    "AH_DEB_UPGRADE_DISTRO": by_kind["deb"]["run_tag"],
    "AH_RPM_UPGRADE_DISTRO": by_kind["rpm"]["run_tag"],
    "AH_APK_UPGRADE_DISTRO": by_kind["apk"]["run_tag"],
    "AH_PACMAN_UPGRADE_DISTRO": by_kind["pacman"]["run_tag"],
    "AH_DEB_AI_TOOLS_UPGRADE_DISTRO": by_kind["deb"]["run_tag"],
    "AH_RPM_AI_TOOLS_UPGRADE_DISTRO": by_kind["rpm"]["run_tag"],
    "AH_APK_AI_TOOLS_UPGRADE_DISTRO": by_kind["apk"]["run_tag"],
    "AH_PACMAN_AI_TOOLS_UPGRADE_DISTRO": by_kind["pacman"]["run_tag"],
}
payload = {
    "run_id": run_id,
    "generated_at": generated_at,
    "evidence_dir": evidence_dir,
    "images": records,
    "image_variables": image_vars,
}
with open(images_path, "w", encoding="utf-8") as f:
    json.dump(payload, f, indent=2, sort_keys=True)
    f.write("\n")

with open(env_path, "w", encoding="utf-8") as f:
    f.write("# Generated by prepare-linux-native-package-base-images.sh\n")
    f.write(f"# evidence_dir={evidence_dir}\n")
    for key in sorted(image_vars):
        f.write(f"export {key}={shlex.quote(image_vars[key])}\n")
PY
}

build_image() {
  local kind=$1
  local source_image=$2
  local packages=$3
  local script_hash=$4

  local source_log="$EVIDENCE_DIR/docker-pull-$kind.log"
  log "pulling $source_image for $kind"
  docker pull "$source_image" >"$source_log" 2>&1

  local source_image_id
  source_image_id=$(docker image inspect "$source_image" --format '{{.Id}}')

  local fingerprint stable_tag fingerprint_tag run_tag dockerfile build_log inspect_json
  fingerprint=$(fingerprint_for "$kind" "$source_image" "$source_image_id" "$packages" "$script_hash")
  stable_tag="$IMAGE_REPO:$kind"
  fingerprint_tag="$IMAGE_REPO:$kind-$fingerprint"
  run_tag="$IMAGE_REPO:$kind-$fingerprint-$run_tag_component"
  dockerfile="$EVIDENCE_DIR/Dockerfile.$kind"
  build_log="$EVIDENCE_DIR/docker-build-$kind.log"
  inspect_json="$EVIDENCE_DIR/docker-inspect-$kind.json"

  write_dockerfile "$kind" "$dockerfile"
  log "building $run_tag from $source_image"
  docker build \
    --build-arg "SOURCE_IMAGE=$source_image" \
    --label "org.opencontainers.image.title=Agent Harbor native Linux package test base" \
    --label "org.opencontainers.image.created=$generated_at" \
    --label "org.agent-harbor.package-test.kind=$kind" \
    --label "org.agent-harbor.package-test.source-image=$source_image" \
    --label "org.agent-harbor.package-test.source-image-id=$source_image_id" \
    --label "org.agent-harbor.package-test.fingerprint=$fingerprint" \
    --label "org.agent-harbor.package-test.generated-at=$generated_at" \
    --label "org.agent-harbor.package-test.packages=$packages" \
    --tag "$stable_tag" \
    --tag "$fingerprint_tag" \
    --tag "$run_tag" \
    --file "$dockerfile" \
    "$EVIDENCE_DIR" \
    >"$build_log" 2>&1

  docker image inspect "$run_tag" >"$inspect_json"
  append_image_record "$kind" "$source_image" "$source_image_id" "$packages" \
    "$fingerprint" "$stable_tag" "$fingerprint_tag" "$run_tag" "$dockerfile" \
    "$build_log" "$inspect_json"
}

main() {
  log "base image evidence dir: $EVIDENCE_DIR"
  need docker
  need flock
  need python3
  need sha256sum
  need awk

  if ! docker info >>"$HOST_LOG" 2>&1; then
    log "Docker is required for this target and is not available or not running."
    exit 1
  fi

  exec 9>"$LOCK_FILE"
  log "waiting for lock $LOCK_FILE"
  flock -x 9
  log "acquired lock $LOCK_FILE"

  local script_hash
  script_hash=$(sha256_file "$0")
  printf 'run_id=%s\n' "$run_id" >"$EVIDENCE_DIR/host-environment.txt"
  printf 'generated_at=%s\n' "$generated_at" >>"$EVIDENCE_DIR/host-environment.txt"
  printf 'repo_root=%s\n' "$REPO_ROOT" >>"$EVIDENCE_DIR/host-environment.txt"
  printf 'image_repo=%s\n' "$IMAGE_REPO" >>"$EVIDENCE_DIR/host-environment.txt"
  printf 'prepare_script_hash=%s\n' "$script_hash" >>"$EVIDENCE_DIR/host-environment.txt"
  docker version >"$EVIDENCE_DIR/docker-version.txt" 2>&1
  docker info >"$EVIDENCE_DIR/docker-info.txt" 2>&1

  build_image deb "${AH_NATIVE_LINUX_DEB_SOURCE_IMAGE:-ubuntu:24.04}" \
    "bash ca-certificates coreutils findutils fuse3 jq procps tmux util-linux" "$script_hash"
  build_image rpm "${AH_NATIVE_LINUX_RPM_SOURCE_IMAGE:-fedora:40}" \
    "bash ca-certificates coreutils findutils fuse3 jq procps-ng tmux util-linux" "$script_hash"
  build_image apk "${AH_NATIVE_LINUX_APK_SOURCE_IMAGE:-alpine:3.20}" \
    "bash ca-certificates coreutils findutils fuse3 jq procps tmux util-linux" "$script_hash"
  build_image pacman "${AH_NATIVE_LINUX_PACMAN_SOURCE_IMAGE:-archlinux:latest}" \
    "bash ca-certificates coreutils findutils fuse3 jq libarchive procps-ng tmux util-linux" "$script_hash"

  write_outputs

  if [ "$VALIDATE_AFTER_BUILD" = true ]; then
    "$SCRIPT_DIR/validate-linux-native-package-base-images.sh" "$ENV_FILE" \
      >"$EVIDENCE_DIR/validation.stdout.log" \
      2>"$EVIDENCE_DIR/validation.stderr.log"
  fi

  trap - EXIT
  printf 'linux_native_package_base_images prepared\n'
  printf 'evidence: %s\n' "$EVIDENCE_DIR"
  printf 'env_file: %s\n' "$ENV_FILE"
}

main "$@"
