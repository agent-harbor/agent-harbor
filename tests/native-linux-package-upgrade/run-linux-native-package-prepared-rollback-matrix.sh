#!/usr/bin/env bash
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

set -euo pipefail

SCRIPT_DIR=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)
REPO_ROOT=$(cd "$SCRIPT_DIR/../.." && pwd)

run_id="$(date -u +%Y%m%dT%H%M%SZ)-$$"
EVIDENCE_DIR="$REPO_ROOT/target/test-logs/native-linux-package-prepared-rollback-matrix/$run_id"
HOST_LOG="$EVIDENCE_DIR/host.log"
PREPARE_LOG="$EVIDENCE_DIR/prepare-base-images.log"
VALIDATE_LOG="$EVIDENCE_DIR/validate-base-images.log"
MATRIX_LOG="$EVIDENCE_DIR/rollback-matrix.log"
SUMMARY_JSON="$EVIDENCE_DIR/prepared-rollback-matrix-summary.json"
PREPARED_ENV_COPY="$EVIDENCE_DIR/prepared-image-env.sh"
ROLLBACK_ENV_FILE="$EVIDENCE_DIR/prepared-rollback-image-env.sh"

mkdir -p "$EVIDENCE_DIR"
: >"$HOST_LOG"

failure_report() {
  local status=$?
  if [ "$status" -eq 0 ]; then
    return
  fi

  printf 'linux_native_package_prepared_rollback_matrix failed\n' >&2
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

parse_line_value() {
  local prefix=$1
  local log_file=$2
  awk -v prefix="$prefix" 'index($0, prefix) == 1 { value = substr($0, length(prefix) + 1) } END { if (value != "") print value }' "$log_file"
}

write_rollback_env_file() {
  (
    set -euo pipefail
    # shellcheck source=/dev/null
    source "$PREPARED_ENV_COPY"
    cat >"$ROLLBACK_ENV_FILE" <<EOF
export AH_DEB_ROLLBACK_UPGRADE_DISTRO='${AH_DEB_UPGRADE_DISTRO}'
export AH_RPM_ROLLBACK_UPGRADE_DISTRO='${AH_RPM_UPGRADE_DISTRO}'
export AH_APK_ROLLBACK_UPGRADE_DISTRO='${AH_APK_UPGRADE_DISTRO}'
export AH_PACMAN_ROLLBACK_UPGRADE_DISTRO='${AH_PACMAN_UPGRADE_DISTRO}'
export AH_DEB_AI_TOOLS_ROLLBACK_UPGRADE_DISTRO='${AH_DEB_AI_TOOLS_UPGRADE_DISTRO}'
export AH_RPM_AI_TOOLS_ROLLBACK_UPGRADE_DISTRO='${AH_RPM_AI_TOOLS_UPGRADE_DISTRO}'
export AH_APK_AI_TOOLS_ROLLBACK_UPGRADE_DISTRO='${AH_APK_AI_TOOLS_UPGRADE_DISTRO}'
export AH_PACMAN_AI_TOOLS_ROLLBACK_UPGRADE_DISTRO='${AH_PACMAN_AI_TOOLS_UPGRADE_DISTRO}'
EOF
  )
}

write_summary() {
  local prepare_evidence=$1
  local validation_evidence=$2
  local matrix_evidence=$3

  python3 - "$SUMMARY_JSON" "$run_id" "$EVIDENCE_DIR" "$ROLLBACK_ENV_FILE" \
    "$prepare_evidence" "$validation_evidence" "$matrix_evidence" <<'PY'
import json
import os
import sys

summary_path, run_id, evidence_dir, env_file, prepare_evidence, validation_evidence, matrix_evidence = sys.argv[1:]


def read_env(path):
    values = {}
    with open(path, "r", encoding="utf-8") as f:
        for line in f:
            line = line.strip()
            if not line.startswith("export "):
                continue
            assignment = line[len("export "):]
            key, value = assignment.split("=", 1)
            values[key] = value.strip("'")
    return values


expected_env = read_env(env_file)
matrix_summary_path = os.path.join(matrix_evidence, "rollback-matrix-summary.json")
matrix_environment_path = os.path.join(matrix_evidence, "environment.json")
with open(matrix_summary_path, "r", encoding="utf-8") as f:
    matrix_summary = json.load(f)
with open(matrix_environment_path, "r", encoding="utf-8") as f:
    matrix_environment = json.load(f)

results = matrix_summary.get("results") or []
if len(results) != 8:
    raise SystemExit(f"expected 8 rollback matrix results, found {len(results)}")
failed = [record for record in results if record.get("status") != "passed"]
if failed:
    raise SystemExit(f"rollback matrix had failing results: {failed}")

effective = {
    record["env_var"]: record["effective"]
    for record in matrix_environment.get("image_variables", [])
}
missing = sorted(set(expected_env) - set(effective))
if missing:
    raise SystemExit(f"rollback matrix environment is missing image variables: {missing}")
mismatched = {
    key: {"expected": expected_env[key], "effective": effective.get(key)}
    for key in sorted(expected_env)
    if effective.get(key) != expected_env[key]
}
if mismatched:
    raise SystemExit(f"rollback matrix did not use prepared image variables: {mismatched}")
bad_tags = {
    key: value
    for key, value in expected_env.items()
    if not value.startswith("agent-harbor/native-linux-package-base:")
}
if bad_tags:
    raise SystemExit(f"prepared rollback image variables do not point at Agent Harbor base images: {bad_tags}")

payload = {
    "run_id": run_id,
    "evidence_dir": evidence_dir,
    "env_file": env_file,
    "prepare_evidence_dir": prepare_evidence,
    "validation_evidence_dir": validation_evidence,
    "matrix_evidence_dir": matrix_evidence,
    "matrix_summary": matrix_summary_path,
    "matrix_environment": matrix_environment_path,
    "matrix_passed_entries": len(results),
    "image_variables": expected_env,
}
with open(summary_path, "w", encoding="utf-8") as f:
    json.dump(payload, f, indent=2, sort_keys=True)
    f.write("\n")
PY
}

main() {
  log "prepared rollback matrix evidence dir: $EVIDENCE_DIR"
  need docker
  need python3

  if ! docker info >>"$HOST_LOG" 2>&1; then
    log "Docker is required for this target and is not available or not running."
    exit 1
  fi

  log "preparing Docker base images"
  "$SCRIPT_DIR/prepare-linux-native-package-base-images.sh" >"$PREPARE_LOG" 2>&1
  local prepare_evidence env_file
  prepare_evidence=$(parse_line_value "evidence: " "$PREPARE_LOG")
  env_file=$(parse_line_value "env_file: " "$PREPARE_LOG")
  if [ -z "$prepare_evidence" ] || [ -z "$env_file" ] || [ ! -f "$env_file" ]; then
    printf 'prepare step did not produce a usable evidence/env-file contract\n' >>"$PREPARE_LOG"
    exit 1
  fi
  cp "$env_file" "$PREPARED_ENV_COPY"
  write_rollback_env_file

  log "validating Docker base images"
  "$SCRIPT_DIR/validate-linux-native-package-base-images.sh" "$PREPARED_ENV_COPY" >"$VALIDATE_LOG" 2>&1
  local validation_evidence
  validation_evidence=$(parse_line_value "evidence: " "$VALIDATE_LOG")
  if [ -z "$validation_evidence" ]; then
    printf 'validation step did not produce an evidence line\n' >>"$VALIDATE_LOG"
    exit 1
  fi

  log "running native package rollback matrix with prepared images"
  (
    set -euo pipefail
    # shellcheck source=/dev/null
    source "$ROLLBACK_ENV_FILE"
    "$SCRIPT_DIR/run-linux-native-package-rollback-matrix.sh"
  ) >"$MATRIX_LOG" 2>&1

  local matrix_evidence
  matrix_evidence=$(parse_line_value "evidence: " "$MATRIX_LOG")
  if [ -z "$matrix_evidence" ]; then
    printf 'rollback matrix step did not produce an evidence line\n' >>"$MATRIX_LOG"
    exit 1
  fi

  write_summary "$prepare_evidence" "$validation_evidence" "$matrix_evidence"

  trap - EXIT
  printf 'linux_native_package_prepared_rollback_matrix passed\n'
  printf 'evidence: %s\n' "$EVIDENCE_DIR"
}

main "$@"
