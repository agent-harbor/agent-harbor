#!/usr/bin/env bash
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

set -euo pipefail

# Select this checkout's test snapshots daemon (and the worktree-isolated state
# paths): a test selects it itself, the dev shell does not
# (specs/FS-Snapshots/FS-Snapshots-Overview.md § "Development Mode").
export AH_DEV_MODE=1

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd "$SCRIPT_DIR/.." && pwd)"
HARNESS="$SCRIPT_DIR/test-fuse-stress.sh"
LOG_DIR="$REPO_ROOT/target/test-logs/fuse-stress-contract"
LOG_FILE="$LOG_DIR/contract-$$-$(date +%s%N).log"
mkdir -p "$LOG_DIR"
: >"$LOG_FILE"

fail() {
  local message="$1"
  echo "FAIL: $message" >>"$LOG_FILE"
  local size
  size="$(wc -c <"$LOG_FILE" | tr -d ' ')"
  echo "FUSE stress harness contract failed; log: $LOG_FILE ($size bytes)" >&2
  exit 1
}

require_literal() {
  local literal="$1"
  rg -F --quiet -- "$literal" "$HARNESS" || fail "missing required contract: $literal"
  echo "required: $literal" >>"$LOG_FILE"
}

reject_pattern() {
  local pattern="$1"
  if rg --quiet -- "$pattern" "$HARNESS"; then
    fail "unsafe pattern present: $pattern"
  fi
  echo "absent: $pattern" >>"$LOG_FILE"
}

bash -n "$HARNESS" >>"$LOG_FILE" 2>&1 || fail "harness has invalid shell syntax"

reject_pattern '(^|[^[:alnum:]_])sudo([^[:alnum:]_]|$)'
reject_pattern '(^|[^[:alnum:]_])pkill([^[:alnum:]_]|$)'
reject_pattern 'just[[:space:]]+mount-fuse'
reject_pattern 'just[[:space:]]+umount-fuse'
reject_pattern '/tmp/agentharborfs-stress'
reject_pattern '--allow-other'

require_literal 'mktemp -d'
require_literal 'MOUNTPOINT_OWNED'
require_literal 'FUSE_HOST_PID=$!'
require_literal 'owned_host_matches'
require_literal '--auto-unmount'
require_literal 'fusermount3 -u "$MOUNTPOINT"'
require_literal 'FUSE_STRESS_PROCESSES'
require_literal 'WORKLOAD_PIDS'
require_literal '--host-pid "$killed_pid"'
require_literal '--host-start-time "$killed_start"'
require_literal '--host-exe "$killed_exe"'
require_literal 'storage_faults_propagate_from_all_write_preparation_paths'
require_literal 'storage_and_handle_errors_use_posix_errnos'
require_literal 'process_fd_exhaust'
require_literal 'fs_handle_limit'
require_literal 'memory_capacity'
require_literal 'clean_state_reset'
require_literal 't7.1.concurrent_processes'
require_literal 't7.4.kill_owned_host'
require_literal '"direct_io": True'
require_literal '"enable_passthrough": False'

echo "FUSE stress harness contract passed"
