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
STEP_RECORDS_JSONL="$EVIDENCE_DIR/prepared-rollback-matrix-step-records.jsonl"
STEP_RECORDS_DIR="$EVIDENCE_DIR/steps"
PREPARED_ENV_COPY="$EVIDENCE_DIR/prepared-image-env.sh"
ROLLBACK_ENV_FILE="$EVIDENCE_DIR/prepared-rollback-image-env.sh"
SUMMARY_VALIDATION_LOG="$EVIDENCE_DIR/summary-validation.log"

DEFAULT_PREPARE_CMD="$SCRIPT_DIR/prepare-linux-native-package-base-images.sh"
DEFAULT_VALIDATE_CMD="$SCRIPT_DIR/validate-linux-native-package-base-images.sh"
DEFAULT_MATRIX_CMD="$SCRIPT_DIR/run-linux-native-package-rollback-matrix.sh"
SELF_TEST_MODE=${AH_NATIVE_PACKAGE_PREPARED_ROLLBACK_MATRIX_SELF_TEST:-}
if [ "$SELF_TEST_MODE" = "1" ]; then
  PREPARE_CMD=${AH_NATIVE_PACKAGE_PREPARED_ROLLBACK_MATRIX_PREPARE_CMD:-}
  VALIDATE_CMD=${AH_NATIVE_PACKAGE_PREPARED_ROLLBACK_MATRIX_VALIDATE_CMD:-}
  MATRIX_CMD=${AH_NATIVE_PACKAGE_PREPARED_ROLLBACK_MATRIX_RUN_CMD:-}
else
  PREPARE_CMD="$DEFAULT_PREPARE_CMD"
  VALIDATE_CMD="$DEFAULT_VALIDATE_CMD"
  MATRIX_CMD="$DEFAULT_MATRIX_CMD"
fi
FAILED_STEP=host
FAILED_LOG="$HOST_LOG"
FAILED_ENV_FILE="$PREPARED_ENV_COPY"

print_command_plan() {
  python3 - "$SELF_TEST_MODE" "$PREPARE_CMD" "$VALIDATE_CMD" "$MATRIX_CMD" \
    "$DEFAULT_PREPARE_CMD" "$DEFAULT_VALIDATE_CMD" "$DEFAULT_MATRIX_CMD" <<'PY'
import json
import sys

self_test_mode, prepare_cmd, validate_cmd, matrix_cmd, default_prepare, default_validate, default_matrix = sys.argv[1:]
payload = {
    "self_test_mode": self_test_mode == "1",
    "commands": {
        "prepare": prepare_cmd,
        "validate": validate_cmd,
        "nested_matrix": matrix_cmd,
    },
    "default_commands": {
        "prepare": default_prepare,
        "validate": default_validate,
        "nested_matrix": default_matrix,
    },
}
print(json.dumps(payload, indent=2, sort_keys=True))
PY
}

if [ "${1:-}" = "--print-command-plan" ]; then
  print_command_plan
  exit 0
fi
if [ "$#" -ne 0 ]; then
  printf 'usage: %s [--print-command-plan]\n' "$0" >&2
  exit 2
fi

mkdir -p "$EVIDENCE_DIR" "$STEP_RECORDS_DIR"
: >"$HOST_LOG"

file_size() {
  if [ -f "$1" ]; then
    wc -c <"$1"
  else
    printf '0\n'
  fi
}

print_bounded_log_summary() {
  local total
  find "$EVIDENCE_DIR" -maxdepth 2 -type f -printf 'log: %p (%s bytes)\n' 2>/dev/null | sort | sed -n '1,20p' >&2 || true
  total=$(find "$EVIDENCE_DIR" -maxdepth 2 -type f 2>/dev/null | wc -l | tr -d ' ')
  if [ "${total:-0}" -gt 20 ]; then
    printf 'log: ... %s more files\n' "$((total - 20))" >&2
  fi
}

write_step_record() {
  local step_name=$1
  local status=$2
  local exit_status=$3
  local log_path=$4
  local nested_evidence_dir=$5
  local env_file_path=$6
  local message=$7

  if ! command -v python3 >/dev/null 2>&1; then
    return 0
  fi

  python3 - "$SUMMARY_JSON" "$STEP_RECORDS_JSONL" "$STEP_RECORDS_DIR" \
    "$run_id" "$EVIDENCE_DIR" "$PREPARE_LOG" "$VALIDATE_LOG" "$MATRIX_LOG" \
    "$PREPARED_ENV_COPY" "$ROLLBACK_ENV_FILE" "$step_name" "$status" "$exit_status" \
    "$log_path" "$nested_evidence_dir" "$env_file_path" "$message" <<'PY'
import json
import sys
from datetime import datetime, timezone
from pathlib import Path

(
    summary_path,
    step_records_jsonl,
    step_records_dir,
    run_id,
    evidence_dir,
    prepare_log,
    validate_log,
    matrix_log,
    prepared_env_copy,
    rollback_env_file,
    step_name,
    status,
    exit_status,
    log_path,
    nested_evidence_dir,
    env_file_path,
    message,
) = sys.argv[1:]

summary_file = Path(summary_path)
step_records_dir_path = Path(step_records_dir)
step_records_dir_path.mkdir(parents=True, exist_ok=True)

defaults = [
    {
        "name": "prepare",
        "status": "pending",
        "exit_status": None,
        "log_path": prepare_log,
        "nested_evidence_dir": None,
        "env_file_path": prepared_env_copy,
    },
    {
        "name": "validate",
        "status": "pending",
        "exit_status": None,
        "log_path": validate_log,
        "nested_evidence_dir": None,
        "env_file_path": prepared_env_copy,
    },
    {
        "name": "nested_matrix",
        "status": "pending",
        "exit_status": None,
        "log_path": matrix_log,
        "nested_evidence_dir": None,
        "env_file_path": rollback_env_file,
    },
]

if summary_file.is_file():
    payload = json.loads(summary_file.read_text(encoding="utf-8"))
else:
    payload = {
        "run_id": run_id,
        "evidence_dir": evidence_dir,
        "env_file": rollback_env_file,
        "prepared_env_file": prepared_env_copy,
        "status": "running",
        "failed_step": None,
        "steps": defaults,
        "prepare_evidence_dir": None,
        "validation_evidence_dir": None,
        "matrix_evidence_dir": None,
        "matrix_summary": None,
        "matrix_environment": None,
        "matrix_passed_entries": 0,
        "image_variables": {},
    }

by_name = {record["name"]: record for record in payload.get("steps", [])}
for default in defaults:
    by_name.setdefault(default["name"], dict(default))

record = by_name.setdefault(step_name, {"name": step_name})
existing_nested_evidence_dir = record.get("nested_evidence_dir")
existing_env_file_path = record.get("env_file_path")
record.update(
    {
        "name": step_name,
        "status": status,
        "exit_status": None if exit_status == "" else int(exit_status),
        "log_path": log_path,
        "nested_evidence_dir": nested_evidence_dir or existing_nested_evidence_dir,
        "env_file_path": env_file_path or existing_env_file_path,
        "updated_at": datetime.now(timezone.utc).replace(microsecond=0).isoformat().replace("+00:00", "Z"),
    }
)
if message:
    record["message"] = message

payload["steps"] = [by_name[name] for name in ["prepare", "validate", "nested_matrix"] if name in by_name]
payload["prepare_evidence_dir"] = by_name["prepare"].get("nested_evidence_dir")
payload["validation_evidence_dir"] = by_name["validate"].get("nested_evidence_dir")
payload["matrix_evidence_dir"] = by_name["nested_matrix"].get("nested_evidence_dir")
if payload["matrix_evidence_dir"]:
    payload["matrix_summary"] = str(Path(payload["matrix_evidence_dir"]) / "rollback-matrix-summary.json")
    payload["matrix_environment"] = str(Path(payload["matrix_evidence_dir"]) / "environment.json")

if status == "failed":
    payload["status"] = "failed"
    payload["failed_step"] = step_name
elif all(item.get("status") == "passed" for item in payload["steps"]):
    payload["status"] = "passed"
    payload["failed_step"] = None
else:
    payload["status"] = "running"

summary_file.write_text(json.dumps(payload, indent=2, sort_keys=True) + "\n", encoding="utf-8")
with open(step_records_jsonl, "a", encoding="utf-8") as f:
    f.write(json.dumps(record, sort_keys=True) + "\n")
(step_records_dir_path / f"{step_name}.json").write_text(
    json.dumps(record, indent=2, sort_keys=True) + "\n",
    encoding="utf-8",
)
PY
}

failure_report() {
  local status=$?
  if [ "$status" -eq 0 ]; then
    return
  fi

  write_step_record "$FAILED_STEP" failed "$status" "$FAILED_LOG" "" "$FAILED_ENV_FILE" "wrapper exited before the step completed" || true
  printf 'linux_native_package_prepared_rollback_matrix failed\n' >&2
  printf 'evidence: %s\n' "$EVIDENCE_DIR" >&2
  printf 'failed_step: %s\n' "$FAILED_STEP" >&2
  if [ -n "$FAILED_LOG" ]; then
    printf 'failed_log: %s (%s bytes)\n' "$FAILED_LOG" "$(file_size "$FAILED_LOG")" >&2
  fi
  print_bounded_log_summary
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

  FAILED_STEP=nested_matrix
  FAILED_LOG="$SUMMARY_VALIDATION_LOG"
  python3 - "$SUMMARY_JSON" "$run_id" "$EVIDENCE_DIR" "$ROLLBACK_ENV_FILE" \
    "$prepare_evidence" "$validation_evidence" "$matrix_evidence" >"$SUMMARY_VALIDATION_LOG" 2>&1 <<'PY'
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
    "status": "passed",
    "failed_step": None,
    "env_file": env_file,
    "prepare_evidence_dir": prepare_evidence,
    "validation_evidence_dir": validation_evidence,
    "matrix_evidence_dir": matrix_evidence,
    "matrix_summary": matrix_summary_path,
    "matrix_environment": matrix_environment_path,
    "matrix_passed_entries": len(results),
    "image_variables": expected_env,
}
if os.path.exists(summary_path):
    with open(summary_path, "r", encoding="utf-8") as f:
        previous = json.load(f)
    payload["steps"] = previous.get("steps", [])
    for step in payload["steps"]:
        if step.get("name") == "prepare":
            step["status"] = "passed"
            step["exit_status"] = 0
            step["nested_evidence_dir"] = prepare_evidence
        elif step.get("name") == "validate":
            step["status"] = "passed"
            step["exit_status"] = 0
            step["nested_evidence_dir"] = validation_evidence
        elif step.get("name") == "nested_matrix":
            step["status"] = "passed"
            step["exit_status"] = 0
            step["nested_evidence_dir"] = matrix_evidence
            step["env_file_path"] = env_file
with open(summary_path, "w", encoding="utf-8") as f:
    json.dump(payload, f, indent=2, sort_keys=True)
    f.write("\n")
PY
}

require_self_test_overrides() {
  local missing=0
  for name in \
    AH_NATIVE_PACKAGE_PREPARED_ROLLBACK_MATRIX_PREPARE_CMD \
    AH_NATIVE_PACKAGE_PREPARED_ROLLBACK_MATRIX_VALIDATE_CMD \
    AH_NATIVE_PACKAGE_PREPARED_ROLLBACK_MATRIX_RUN_CMD; do
    if [ -z "${!name:-}" ]; then
      log "self-test mode requires $name"
      missing=1
    fi
  done
  if [ "$missing" -ne 0 ]; then
    exit 2
  fi
}

main() {
  log "prepared rollback matrix evidence dir: $EVIDENCE_DIR"
  need python3

  write_step_record prepare pending "" "$PREPARE_LOG" "" "$PREPARED_ENV_COPY" "waiting for prepare step"
  write_step_record validate pending "" "$VALIDATE_LOG" "" "$PREPARED_ENV_COPY" "waiting for validate step"
  write_step_record nested_matrix pending "" "$MATRIX_LOG" "" "$ROLLBACK_ENV_FILE" "waiting for nested matrix step"

  if [ "$SELF_TEST_MODE" = "1" ]; then
    require_self_test_overrides
    log "using explicit wrapper self-test command overrides"
  else
    need docker
    if ! docker info >>"$HOST_LOG" 2>&1; then
      FAILED_STEP=prepare
      FAILED_LOG="$HOST_LOG"
      log "Docker is required for this target and is not available or not running."
      exit 1
    fi
  fi

  log "preparing Docker base images"
  FAILED_STEP=prepare
  FAILED_LOG="$PREPARE_LOG"
  FAILED_ENV_FILE="$PREPARED_ENV_COPY"
  if "$PREPARE_CMD" >"$PREPARE_LOG" 2>&1; then
    :
  else
    local prepare_status=$?
    local failed_prepare_evidence failed_env_file failed_env_path
    failed_prepare_evidence=$(parse_line_value "evidence: " "$PREPARE_LOG")
    failed_env_file=$(parse_line_value "env_file: " "$PREPARE_LOG")
    failed_env_path="$PREPARED_ENV_COPY"
    if [ -n "$failed_env_file" ] && [ -f "$failed_env_file" ]; then
      cp "$failed_env_file" "$PREPARED_ENV_COPY"
    elif [ -n "$failed_env_file" ]; then
      failed_env_path="$failed_env_file"
    fi
    write_step_record prepare failed "$prepare_status" "$PREPARE_LOG" "$failed_prepare_evidence" "$failed_env_path" "prepare command failed"
    exit "$prepare_status"
  fi
  local prepare_evidence env_file
  prepare_evidence=$(parse_line_value "evidence: " "$PREPARE_LOG")
  env_file=$(parse_line_value "env_file: " "$PREPARE_LOG")
  if [ -z "$prepare_evidence" ] || [ -z "$env_file" ] || [ ! -f "$env_file" ]; then
    printf 'prepare step did not produce a usable evidence/env-file contract\n' >>"$PREPARE_LOG"
    write_step_record prepare failed 1 "$PREPARE_LOG" "$prepare_evidence" "$PREPARED_ENV_COPY" "prepare contract missing evidence or env_file"
    exit 1
  fi
  cp "$env_file" "$PREPARED_ENV_COPY"
  write_rollback_env_file
  write_step_record prepare passed 0 "$PREPARE_LOG" "$prepare_evidence" "$PREPARED_ENV_COPY" "prepare completed"

  log "validating Docker base images"
  FAILED_STEP=validate
  FAILED_LOG="$VALIDATE_LOG"
  FAILED_ENV_FILE="$PREPARED_ENV_COPY"
  if "$VALIDATE_CMD" "$PREPARED_ENV_COPY" >"$VALIDATE_LOG" 2>&1; then
    :
  else
    local validate_status=$?
    local failed_validation_evidence
    failed_validation_evidence=$(parse_line_value "evidence: " "$VALIDATE_LOG")
    write_step_record validate failed "$validate_status" "$VALIDATE_LOG" "$failed_validation_evidence" "$PREPARED_ENV_COPY" "validate command failed"
    exit "$validate_status"
  fi
  local validation_evidence
  validation_evidence=$(parse_line_value "evidence: " "$VALIDATE_LOG")
  if [ -z "$validation_evidence" ]; then
    printf 'validation step did not produce an evidence line\n' >>"$VALIDATE_LOG"
    write_step_record validate failed 1 "$VALIDATE_LOG" "" "$PREPARED_ENV_COPY" "validate contract missing evidence"
    exit 1
  fi
  write_step_record validate passed 0 "$VALIDATE_LOG" "$validation_evidence" "$PREPARED_ENV_COPY" "validate completed"

  log "running native package rollback matrix with prepared images"
  FAILED_STEP=nested_matrix
  FAILED_LOG="$MATRIX_LOG"
  FAILED_ENV_FILE="$ROLLBACK_ENV_FILE"
  if (
    set -euo pipefail
    # shellcheck source=/dev/null
    source "$ROLLBACK_ENV_FILE"
    "$MATRIX_CMD"
  ) >"$MATRIX_LOG" 2>&1; then
    :
  else
    local matrix_status=$?
    local failed_matrix_evidence
    failed_matrix_evidence=$(parse_line_value "evidence: " "$MATRIX_LOG")
    write_step_record nested_matrix failed "$matrix_status" "$MATRIX_LOG" "$failed_matrix_evidence" "$ROLLBACK_ENV_FILE" "nested rollback matrix command failed"
    exit "$matrix_status"
  fi

  local matrix_evidence
  matrix_evidence=$(parse_line_value "evidence: " "$MATRIX_LOG")
  if [ -z "$matrix_evidence" ]; then
    printf 'rollback matrix step did not produce an evidence line\n' >>"$MATRIX_LOG"
    write_step_record nested_matrix failed 1 "$MATRIX_LOG" "" "$ROLLBACK_ENV_FILE" "nested rollback matrix contract missing evidence"
    exit 1
  fi
  write_step_record nested_matrix passed 0 "$MATRIX_LOG" "$matrix_evidence" "$ROLLBACK_ENV_FILE" "nested rollback matrix completed"

  write_summary "$prepare_evidence" "$validation_evidence" "$matrix_evidence"

  trap - EXIT
  printf 'linux_native_package_prepared_rollback_matrix passed\n'
  printf 'evidence: %s\n' "$EVIDENCE_DIR"
}

main "$@"
