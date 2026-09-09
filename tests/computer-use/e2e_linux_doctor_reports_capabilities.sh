#!/usr/bin/env bash
# Copyright 2025 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# e2e_linux_doctor_reports_capabilities
# -------------------------------------
# Integration test for M0.b: Run `ah desktop doctor --json` and validate
# the output against the provisional capability schema.

set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd "$SCRIPT_DIR/../.." && pwd)"

# Only run on Linux
if [[ "$(uname -s)" != "Linux" ]]; then
  echo "SKIP: This test only runs on Linux"
  exit 0
fi

LOG_ROOT="$REPO_ROOT/target/test-logs/computer-use-doctor"
mkdir -p "$LOG_ROOT"
RUN_DIR=$(mktemp -d "$LOG_ROOT/run-XXXXXXXXXX")
RUN_ID=${RUN_DIR##*/}
LOG_FILE="$RUN_DIR/full.log"
REPORT_FILE="$RUN_DIR/doctor.json"
chmod 700 "$RUN_DIR"
: >"$LOG_FILE"

exec 3>&1 4>&2
exec >>"$LOG_FILE" 2>&1

TEST_SUCCEEDED=0
FAILURE_MESSAGE="test exited before reporting success"

fail() {
  FAILURE_MESSAGE="$1"
  printf 'FAIL: %s\n' "$FAILURE_MESSAGE"
  exit 1
}

report_result() {
  local status=$?
  local log_size
  trap - EXIT INT TERM
  if ((TEST_SUCCEEDED == 0 && status == 0)); then
    status=1
  fi
  log_size=$(wc -c <"$LOG_FILE" | tr -d ' ')
  if ((status == 0)); then
    printf 'PASS: Linux desktop doctor capability schema is valid\n' >&3
  else
    printf 'e2e_linux_doctor_reports_capabilities failed\n' >&4
    printf 'error: %s\n' "$FAILURE_MESSAGE" >&4
    printf 'log: %s (%s bytes)\n' "$LOG_FILE" "$log_size" >&4
  fi
  exit "$status"
}

on_signal() {
  FAILURE_MESSAGE="test interrupted by $1"
  exit "$2"
}

trap report_result EXIT
trap 'on_signal INT 130' INT
trap 'on_signal TERM 143' TERM

command -v cargo >/dev/null 2>&1 || fail "missing required Nix-managed command: cargo"
command -v jq >/dev/null 2>&1 || fail "missing required Nix-managed command: jq"

printf 'run_id=%s\nrepo_root=%s\n' "$RUN_ID" "$REPO_ROOT"
printf '\n==> Building ah CLI\n'
cargo build -p ah-cli --quiet || fail "failed to build ah-cli"

if [[ -n "${CARGO_TARGET_DIR:-}" ]]; then
  if [[ "$CARGO_TARGET_DIR" = /* ]]; then
    TARGET_DIR="$CARGO_TARGET_DIR"
  else
    TARGET_DIR="$REPO_ROOT/$CARGO_TARGET_DIR"
  fi
else
  TARGET_DIR="$REPO_ROOT/target"
fi
AH="$TARGET_DIR/debug/ah"
[[ -x "$AH" ]] || fail "built ah CLI is not executable at $AH"

printf '\n==> Running ah desktop doctor --json\n'
if ! "$AH" desktop doctor --json >"$REPORT_FILE"; then
  fail "ah desktop doctor failed"
fi
cat "$REPORT_FILE"

printf '\n==> Validating JSON structure\n'

# Validate top-level fields
HOST=$(jq -r '.host' "$REPORT_FILE")
EXEC_MODE=$(jq -r '.executionMode' "$REPORT_FILE")
CAP_COUNT=$(jq '.capabilities | length' "$REPORT_FILE")

if [[ -z "$HOST" || "$HOST" == "null" ]]; then
  fail "missing host field"
fi

if [[ -z "$EXEC_MODE" || "$EXEC_MODE" == "null" ]]; then
  fail "missing executionMode field"
fi

printf 'host=%s executionMode=%s capabilities=%s\n' "$HOST" "$EXEC_MODE" "$CAP_COUNT"

if [[ "$CAP_COUNT" -lt 1 ]]; then
  fail "no capabilities reported"
fi

# Required feature keys
REQUIRED_FEATURES=("tree.read" "tree.write" "screenshot" "recording" "ocr" "screen_reader" "remote_view")

for feat in "${REQUIRED_FEATURES[@]}"; do
  ENTRY_COUNT=$(jq --arg f "$feat" '[.capabilities[] | select(.feature == $f)] | length' "$REPORT_FILE")
  [[ "$ENTRY_COUNT" -eq 1 ]] ||
    fail "feature $feat must have exactly one capability entry (got $ENTRY_COUNT)"
  ENTRY=$(jq -c --arg f "$feat" '.capabilities[] | select(.feature == $f)' "$REPORT_FILE")

  STATE=$(jq -r '.state' <<<"$ENTRY")
  case "$STATE" in
  supported | available | degraded | unavailable) ;;
  *)
    fail "feature $feat has invalid state $STATE"
    ;;
  esac

  # Verify 'requires' is an array
  REQ_TYPE=$(jq -r '.requires | type' <<<"$ENTRY")
  if [[ "$REQ_TYPE" != "array" ]]; then
    fail "feature $feat has non-array requires field (got $REQ_TYPE)"
  fi
  if [[ "$STATE" == "available" ]]; then
    jq -e 'has("reasonCode") | not' <<<"$ENTRY" >/dev/null ||
      fail "available feature $feat must omit reasonCode"
  else
    jq -e '.reasonCode | type == "string" and length > 0' <<<"$ENTRY" >/dev/null ||
      fail "non-available feature $feat must include a non-empty reasonCode"
  fi

  printf '%s: state=%s\n' "$feat" "$STATE"
done

TEST_SUCCEEDED=1
FAILURE_MESSAGE=""
