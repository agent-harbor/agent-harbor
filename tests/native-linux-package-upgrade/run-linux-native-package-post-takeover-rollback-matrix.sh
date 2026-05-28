#!/usr/bin/env bash
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

set -euo pipefail

SCRIPT_DIR=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)
REPO_ROOT=$(cd "$SCRIPT_DIR/../.." && pwd)

run_id="$(date -u +%Y%m%dT%H%M%SZ)-$$"
EVIDENCE_DIR="$REPO_ROOT/target/test-logs/native-linux-package-post-takeover-rollback-matrix/$run_id"
SUBTEST_DIR="$EVIDENCE_DIR/subtests"
LOCK_DIR="$REPO_ROOT/target/test-locks"
LOCK_FILE="$LOCK_DIR/native-linux-package-post-takeover-rollback-matrix.lock"
MATRIX_LOG="$EVIDENCE_DIR/post-takeover-rollback-matrix.log"
RECORDS_JSONL="$EVIDENCE_DIR/records.jsonl"
SUMMARY_JSON="$EVIDENCE_DIR/post-takeover-rollback-matrix-summary.json"
ENVIRONMENT_JSON="$EVIDENCE_DIR/environment.json"

DEFAULT_TARGET_CMD="just"
SELF_TEST_MODE=${AH_NATIVE_PACKAGE_POST_TAKEOVER_ROLLBACK_MATRIX_SELF_TEST:-}
if [ "$SELF_TEST_MODE" = "1" ]; then
  TARGET_CMD=${AH_NATIVE_PACKAGE_POST_TAKEOVER_ROLLBACK_MATRIX_TARGET_CMD:-}
else
  TARGET_CMD="$DEFAULT_TARGET_CMD"
fi

FAILED_TARGET=""
FAILED_LOG=""
FAILED_EVIDENCE=""

TARGETS=(
  test-native-linux-deb-post-takeover-rollback-upgrade
  test-native-linux-rpm-post-takeover-rollback-upgrade
  test-native-linux-apk-post-takeover-rollback-upgrade
  test-native-linux-pacman-post-takeover-rollback-upgrade
  test-native-linux-deb-ai-tools-post-takeover-rollback-upgrade
  test-native-linux-rpm-ai-tools-post-takeover-rollback-upgrade
  test-native-linux-apk-ai-tools-post-takeover-rollback-upgrade
  test-native-linux-pacman-ai-tools-post-takeover-rollback-upgrade
)

print_command_plan() {
  python3 - "$SELF_TEST_MODE" "$TARGET_CMD" "$DEFAULT_TARGET_CMD" "${TARGETS[@]}" <<'PY'
import json
import sys

self_test_mode, target_command, default_target_command, *targets = sys.argv[1:]
payload = {
    "self_test_mode": self_test_mode == "1",
    "target_command": target_command,
    "default_target_command": default_target_command,
    "targets": targets,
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

failure_report() {
  local status=$?
  if [ "$status" -eq 0 ]; then
    return
  fi

  printf 'linux_native_package_post_takeover_rollback_matrix failed\n' >&2
  printf 'evidence: %s\n' "$EVIDENCE_DIR" >&2
  if [ -n "$FAILED_TARGET" ]; then
    printf 'failed_target: %s\n' "$FAILED_TARGET" >&2
  fi
  if [ -n "$FAILED_EVIDENCE" ]; then
    printf 'failed_evidence: %s\n' "$FAILED_EVIDENCE" >&2
  fi
  if [ -n "$FAILED_LOG" ] && [ -f "$FAILED_LOG" ]; then
    printf 'failed_log: %s (%s bytes)\n' "$FAILED_LOG" "$(wc -c <"$FAILED_LOG")" >&2
  fi
  find "$EVIDENCE_DIR" -maxdepth 2 -type f -printf 'log: %p (%s bytes)\n' 2>/dev/null | sort >&2 || true
}
trap failure_report EXIT

log() {
  printf '%s %s\n' "$(date -u +%Y-%m-%dT%H:%M:%SZ)" "$*" >>"$MATRIX_LOG"
}

need() {
  if ! command -v "$1" >/dev/null 2>&1; then
    log "missing required command: $1"
    exit 1
  fi
}

write_environment_metadata() {
  {
    printf 'run_id=%s\n' "$run_id"
    printf 'repo_root=%s\n' "$REPO_ROOT"
    printf 'evidence_dir=%s\n' "$EVIDENCE_DIR"
    printf 'uname=%s\n' "$(uname -a)"
    printf 'just=%s\n' "$(command -v just || true)"
    printf 'docker=%s\n' "$(command -v docker || true)"
    printf 'python3=%s\n' "$(command -v python3 || true)"
    printf 'flock=%s\n' "$(command -v flock || true)"
  } >"$EVIDENCE_DIR/host-environment.txt"

  if [ "$SELF_TEST_MODE" = "1" ]; then
    printf 'self-test mode skipped docker version collection\n' >"$EVIDENCE_DIR/docker-version.txt"
    printf 'self-test mode skipped docker info collection\n' >"$EVIDENCE_DIR/docker-info.txt"
  else
    docker version >"$EVIDENCE_DIR/docker-version.txt" 2>&1
    docker info >"$EVIDENCE_DIR/docker-info.txt" 2>&1
  fi

  python3 - "$ENVIRONMENT_JSON" "$run_id" "$REPO_ROOT" "$EVIDENCE_DIR" <<'PY'
import json
import os
import platform
import sys

out_path, run_id, repo_root, evidence_dir = sys.argv[1:]
image_vars = [
    ("test-native-linux-deb-post-takeover-rollback-upgrade", "AH_DEB_ROLLBACK_UPGRADE_DISTRO", "ubuntu:24.04"),
    ("test-native-linux-rpm-post-takeover-rollback-upgrade", "AH_RPM_ROLLBACK_UPGRADE_DISTRO", "fedora:40"),
    ("test-native-linux-apk-post-takeover-rollback-upgrade", "AH_APK_ROLLBACK_UPGRADE_DISTRO", "alpine:3.20"),
    ("test-native-linux-pacman-post-takeover-rollback-upgrade", "AH_PACMAN_ROLLBACK_UPGRADE_DISTRO", "archlinux:latest"),
    ("test-native-linux-deb-ai-tools-post-takeover-rollback-upgrade", "AH_DEB_AI_TOOLS_ROLLBACK_UPGRADE_DISTRO", "ubuntu:24.04"),
    ("test-native-linux-rpm-ai-tools-post-takeover-rollback-upgrade", "AH_RPM_AI_TOOLS_ROLLBACK_UPGRADE_DISTRO", "fedora:40"),
    ("test-native-linux-apk-ai-tools-post-takeover-rollback-upgrade", "AH_APK_AI_TOOLS_ROLLBACK_UPGRADE_DISTRO", "alpine:3.20"),
    ("test-native-linux-pacman-ai-tools-post-takeover-rollback-upgrade", "AH_PACMAN_AI_TOOLS_ROLLBACK_UPGRADE_DISTRO", "archlinux:latest"),
]
payload = {
    "run_id": run_id,
    "repo_root": repo_root,
    "evidence_dir": evidence_dir,
    "platform": platform.platform(),
    "machine": platform.machine(),
    "image_variables": [
        {
            "target": target,
            "env_var": env_var,
            "default": default,
            "effective": os.environ.get(env_var, default),
        }
        for target, env_var, default in image_vars
    ],
}
with open(out_path, "w", encoding="utf-8") as f:
    json.dump(payload, f, indent=2, sort_keys=True)
    f.write("\n")
PY
}

parse_evidence_dir() {
  local log_path=$1
  awk -F'evidence: ' '/^evidence: / { value=$2 } END { if (value != "") print value }' "$log_path"
}

append_record() {
  local target=$1
  local status=$2
  local log_path=$3
  local evidence_dir=$4
  local exit_status=$5

  python3 - "$RECORDS_JSONL" "$target" "$status" "$log_path" "$evidence_dir" "$exit_status" <<'PY'
import json
import sys

records_path, target, status, log_path, evidence_dir, exit_status = sys.argv[1:]
record = {
    "target": target,
    "status": status,
    "log_path": log_path,
    "evidence_dir": evidence_dir or None,
    "exit_status": int(exit_status),
}
with open(records_path, "a", encoding="utf-8") as f:
    f.write(json.dumps(record, sort_keys=True) + "\n")
PY
}

write_summary() {
  python3 - "$RECORDS_JSONL" "$SUMMARY_JSON" "$run_id" "$EVIDENCE_DIR" <<'PY'
import json
import sys

records_path, summary_path, run_id, evidence_dir = sys.argv[1:]
records = []
with open(records_path, "r", encoding="utf-8") as f:
    for line in f:
        line = line.strip()
        if line:
            records.append(json.loads(line))
payload = {
    "run_id": run_id,
    "evidence_dir": evidence_dir,
    "results": records,
}
with open(summary_path, "w", encoding="utf-8") as f:
    json.dump(payload, f, indent=2, sort_keys=True)
    f.write("\n")
PY
}

run_target() {
  local target=$1
  local log_path="$SUBTEST_DIR/$target.log"
  local status=0
  local evidence_dir=""

  log "starting $target"
  {
    printf 'target=%s\n' "$target"
    printf 'started_at=%s\n' "$(date -u +%Y-%m-%dT%H:%M:%SZ)"
    printf 'command=%s %s\n\n' "$TARGET_CMD" "$target"
  } >"$log_path"

  if (cd "$REPO_ROOT" && "$TARGET_CMD" "$target") >>"$log_path" 2>&1; then
    status=0
  else
    status=$?
  fi

  {
    printf '\nfinished_at=%s\n' "$(date -u +%Y-%m-%dT%H:%M:%SZ)"
    printf 'exit_status=%s\n' "$status"
  } >>"$log_path"

  evidence_dir=$(parse_evidence_dir "$log_path")
  if [ "$status" -ne 0 ]; then
    FAILED_TARGET="$target"
    FAILED_LOG="$log_path"
    FAILED_EVIDENCE="$evidence_dir"
    append_record "$target" "failed" "$log_path" "$evidence_dir" "$status"
    write_summary
    log "failed $target status=$status"
    return "$status"
  fi

  if [ -z "$evidence_dir" ]; then
    FAILED_TARGET="$target"
    FAILED_LOG="$log_path"
    FAILED_EVIDENCE=""
    printf 'missing required evidence line in successful subtest log\n' >>"$log_path"
    append_record "$target" "failed" "$log_path" "" 1
    write_summary
    log "failed $target missing evidence line"
    return 1
  fi

  append_record "$target" "passed" "$log_path" "$evidence_dir" "$status"
  write_summary
  log "passed $target evidence=$evidence_dir"
}

require_self_test_overrides() {
  if [ -z "${AH_NATIVE_PACKAGE_POST_TAKEOVER_ROLLBACK_MATRIX_TARGET_CMD:-}" ]; then
    log "self-test mode requires AH_NATIVE_PACKAGE_POST_TAKEOVER_ROLLBACK_MATRIX_TARGET_CMD"
    exit 2
  fi
}

main() {
  mkdir -p "$SUBTEST_DIR" "$LOCK_DIR"
  : >"$MATRIX_LOG"
  : >"$RECORDS_JSONL"

  trap failure_report EXIT
  log "post-takeover rollback matrix evidence dir: $EVIDENCE_DIR"

  need flock
  need python3

  if [ "$SELF_TEST_MODE" = "1" ]; then
    require_self_test_overrides
    log "using explicit post-takeover rollback matrix self-test target command override"
  else
    need just
    need docker
  fi

  exec 9>"$LOCK_FILE"
  log "waiting for lock $LOCK_FILE"
  flock -x 9
  log "acquired lock $LOCK_FILE"

  write_environment_metadata
  write_summary

  local target
  for target in "${TARGETS[@]}"; do
    run_target "$target"
  done

  log "post-takeover rollback matrix passed"
  trap - EXIT
  printf 'linux_native_package_post_takeover_rollback_matrix passed\n'
  printf 'evidence: %s\n' "$EVIDENCE_DIR"
}

main "$@"
