#!/usr/bin/env bash
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

set -euo pipefail

SCRIPT_DIR=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)
REPO_ROOT=$(cd "$SCRIPT_DIR/../.." && pwd)

ENV_FILE=${1:-${AH_NATIVE_LINUX_PACKAGE_BASE_IMAGES_ENV_FILE:-}}
if [ "$#" -gt 1 ]; then
  printf 'usage: %s [env-file]\n' "$0" >&2
  exit 2
fi

run_id="$(date -u +%Y%m%dT%H%M%SZ)-$$"
EVIDENCE_DIR="$REPO_ROOT/target/test-logs/native-linux-package-base-images-validation/$run_id"
HOST_LOG="$EVIDENCE_DIR/host.log"
SUMMARY_JSON="$EVIDENCE_DIR/validation-summary.json"
RECORDS_JSONL="$EVIDENCE_DIR/records.jsonl"

mkdir -p "$EVIDENCE_DIR"
: >"$HOST_LOG"
: >"$RECORDS_JSONL"

failure_report() {
  local status=$?
  if [ "$status" -eq 0 ]; then
    return
  fi

  printf 'linux_native_package_base_images_validate failed\n' >&2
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

load_env() {
  if [ -n "$ENV_FILE" ]; then
    if [ ! -f "$ENV_FILE" ]; then
      log "env file does not exist: $ENV_FILE"
      exit 1
    fi
    # shellcheck source=/dev/null
    source "$ENV_FILE"
  fi

  AH_DEB_UPGRADE_DISTRO=${AH_DEB_UPGRADE_DISTRO:-agent-harbor/native-linux-package-base:deb}
  AH_RPM_UPGRADE_DISTRO=${AH_RPM_UPGRADE_DISTRO:-agent-harbor/native-linux-package-base:rpm}
  AH_APK_UPGRADE_DISTRO=${AH_APK_UPGRADE_DISTRO:-agent-harbor/native-linux-package-base:apk}
  AH_PACMAN_UPGRADE_DISTRO=${AH_PACMAN_UPGRADE_DISTRO:-agent-harbor/native-linux-package-base:pacman}
  AH_DEB_AI_TOOLS_UPGRADE_DISTRO=${AH_DEB_AI_TOOLS_UPGRADE_DISTRO:-$AH_DEB_UPGRADE_DISTRO}
  AH_RPM_AI_TOOLS_UPGRADE_DISTRO=${AH_RPM_AI_TOOLS_UPGRADE_DISTRO:-$AH_RPM_UPGRADE_DISTRO}
  AH_APK_AI_TOOLS_UPGRADE_DISTRO=${AH_APK_AI_TOOLS_UPGRADE_DISTRO:-$AH_APK_UPGRADE_DISTRO}
  AH_PACMAN_AI_TOOLS_UPGRADE_DISTRO=${AH_PACMAN_AI_TOOLS_UPGRADE_DISTRO:-$AH_PACMAN_UPGRADE_DISTRO}
}

append_record() {
  local entry=$1
  local kind=$2
  local env_var=$3
  local image=$4
  local status=$5
  local inspect_json=$6
  local stdout_log=$7
  local stderr_log=$8

  python3 - "$RECORDS_JSONL" "$entry" "$kind" "$env_var" "$image" "$status" \
    "$inspect_json" "$stdout_log" "$stderr_log" <<'PY'
import json
import sys

records_path, entry, kind, env_var, image, status, inspect_json, stdout_log, stderr_log = sys.argv[1:]
record = {
    "entry": entry,
    "kind": kind,
    "env_var": env_var,
    "image": image,
    "status": status,
    "inspect_json": inspect_json,
    "stdout_log": stdout_log,
    "stderr_log": stderr_log,
}
with open(records_path, "a", encoding="utf-8") as f:
    f.write(json.dumps(record, sort_keys=True) + "\n")
PY
}

write_summary() {
  python3 - "$RECORDS_JSONL" "$SUMMARY_JSON" "$run_id" "$EVIDENCE_DIR" "$ENV_FILE" <<'PY'
import json
import sys

records_path, summary_path, run_id, evidence_dir, env_file = sys.argv[1:]
records = []
with open(records_path, "r", encoding="utf-8") as f:
    for line in f:
        line = line.strip()
        if line:
            records.append(json.loads(line))
payload = {
    "run_id": run_id,
    "evidence_dir": evidence_dir,
    "env_file": env_file or None,
    "results": records,
}
with open(summary_path, "w", encoding="utf-8") as f:
    json.dump(payload, f, indent=2, sort_keys=True)
    f.write("\n")
PY
}

validate_labels() {
  local inspect_json=$1
  local kind=$2
  local image=$3

  python3 - "$inspect_json" "$kind" "$image" <<'PY'
import json
import sys

inspect_path, expected_kind, image = sys.argv[1:]
with open(inspect_path, "r", encoding="utf-8") as f:
    data = json.load(f)
if not data:
    raise SystemExit(f"docker inspect returned no image metadata for {image}")
labels = (data[0].get("Config") or {}).get("Labels") or {}
required = {
    "org.agent-harbor.package-test.kind": expected_kind,
}
for key, expected in required.items():
    actual = labels.get(key)
    if actual != expected:
        raise SystemExit(f"{image} label {key}={actual!r}, expected {expected!r}")
for key in [
    "org.agent-harbor.package-test.source-image",
    "org.agent-harbor.package-test.source-image-id",
    "org.agent-harbor.package-test.fingerprint",
    "org.agent-harbor.package-test.generated-at",
    "org.agent-harbor.package-test.packages",
]:
    if not labels.get(key):
        raise SystemExit(f"{image} is missing required label {key}")
PY
}

validate_container() {
  local kind=$1
  local image=$2
  local stdout_log=$3
  local stderr_log=$4

  case "$kind" in
  deb)
    docker run --rm "$image" bash -lc \
      'set -euo pipefail; command -v apt-get; command -v bash; command -v dpkg-query; command -v jq; command -v ps; command -v tmux; dpkg-query -W bash ca-certificates fuse3 jq procps tmux >/dev/null' \
      >"$stdout_log" 2>"$stderr_log"
    ;;
  rpm)
    docker run --rm "$image" bash -lc \
      'set -euo pipefail; command -v bash; command -v dnf; command -v jq; command -v ps; command -v rpm; command -v tmux; rpm -q bash ca-certificates fuse3 jq procps-ng tmux >/dev/null' \
      >"$stdout_log" 2>"$stderr_log"
    ;;
  apk)
    docker run --rm "$image" bash -lc \
      'set -euo pipefail; command -v apk; command -v bash; command -v jq; command -v ps; command -v tmux; apk info -e bash ca-certificates fuse3 jq procps tmux >/dev/null' \
      >"$stdout_log" 2>"$stderr_log"
    ;;
  pacman)
    docker run --rm "$image" bash -lc \
      'set -euo pipefail; command -v bash; command -v bsdtar; command -v jq; command -v pacman; command -v ps; command -v tmux; pacman -Q bash ca-certificates fuse3 jq libarchive procps-ng tmux >/dev/null' \
      >"$stdout_log" 2>"$stderr_log"
    ;;
  *)
    printf 'unknown validation kind: %s\n' "$kind" >&2
    exit 1
    ;;
  esac
}

validate_entry() {
  local entry=$1
  local kind=$2
  local env_var=$3
  local image=$4
  local inspect_json="$EVIDENCE_DIR/$entry.inspect.json"
  local stdout_log="$EVIDENCE_DIR/$entry.stdout.log"
  local stderr_log="$EVIDENCE_DIR/$entry.stderr.log"

  log "validating $entry kind=$kind image=$image"
  docker image inspect "$image" >"$inspect_json"
  validate_labels "$inspect_json" "$kind" "$image"
  validate_container "$kind" "$image" "$stdout_log" "$stderr_log"
  append_record "$entry" "$kind" "$env_var" "$image" "passed" "$inspect_json" "$stdout_log" "$stderr_log"
  write_summary
}

main() {
  log "base image validation evidence dir: $EVIDENCE_DIR"
  need docker
  need python3

  if ! docker info >>"$HOST_LOG" 2>&1; then
    log "Docker is required for this target and is not available or not running."
    exit 1
  fi

  load_env
  write_summary

  validate_entry deb-core deb AH_DEB_UPGRADE_DISTRO "$AH_DEB_UPGRADE_DISTRO"
  validate_entry rpm-core rpm AH_RPM_UPGRADE_DISTRO "$AH_RPM_UPGRADE_DISTRO"
  validate_entry apk-core apk AH_APK_UPGRADE_DISTRO "$AH_APK_UPGRADE_DISTRO"
  validate_entry pacman-core pacman AH_PACMAN_UPGRADE_DISTRO "$AH_PACMAN_UPGRADE_DISTRO"
  validate_entry deb-ai-tools deb AH_DEB_AI_TOOLS_UPGRADE_DISTRO "$AH_DEB_AI_TOOLS_UPGRADE_DISTRO"
  validate_entry rpm-ai-tools rpm AH_RPM_AI_TOOLS_UPGRADE_DISTRO "$AH_RPM_AI_TOOLS_UPGRADE_DISTRO"
  validate_entry apk-ai-tools apk AH_APK_AI_TOOLS_UPGRADE_DISTRO "$AH_APK_AI_TOOLS_UPGRADE_DISTRO"
  validate_entry pacman-ai-tools pacman AH_PACMAN_AI_TOOLS_UPGRADE_DISTRO "$AH_PACMAN_AI_TOOLS_UPGRADE_DISTRO"

  trap - EXIT
  printf 'linux_native_package_base_images_validate passed\n'
  printf 'evidence: %s\n' "$EVIDENCE_DIR"
}

main "$@"
