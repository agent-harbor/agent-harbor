#!/usr/bin/env bash
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

set -euo pipefail

VERSION_N=${AH_APPIMAGE_POST_TAKEOVER_ROLLBACK_VERSION_N:-0.0.320}
VERSION_N_PLUS_ONE=${AH_APPIMAGE_POST_TAKEOVER_ROLLBACK_VERSION_N_PLUS_ONE:-0.0.321}

EVIDENCE_DIR=/evidence
ROOTS_DIR=/appimage-roots
LAUNCHER=/launcher/ah-launcher
ROOT=/tmp/ah-appimage-linux-post-takeover-rollback-upgrade
HOME_DIR="$ROOT/home"
STATE_DIR="$ROOT/state"
RUNTIME_DIR="$ROOT/runtime"
WORK_DIR="$ROOT/work"
STABLE_BIN="$ROOT/bin"
AH_HOME="$STATE_DIR/agent-harbor"
ACTIVATION_STORE="$STATE_DIR/agent-harbor/activation-store"
PID_FILE="$AH_HOME/daemon.pid"
CONTROL_SOCK="$RUNTIME_DIR/agentharbor/daemon.sock"
TASK_MANAGER_SOCK="$RUNTIME_DIR/agentharbor/task-manager.sock"
OLD_SESSION_SOCK="$RUNTIME_DIR/old-runner.session.sock"
POST_FAILURE_SESSION_SOCK="$RUNTIME_DIR/post-failure-runner.session.sock"
NEW_SESSION_SOCK="$RUNTIME_DIR/new-runner.session.sock"
OLD_MANIFEST="$EVIDENCE_DIR/old-runner.manifest.json"
POST_FAILURE_MANIFEST="$EVIDENCE_DIR/post-failure-runner.manifest.json"
NEW_MANIFEST="$EVIDENCE_DIR/new-runner.manifest.json"
OLD_STOP="$WORK_DIR/old.stop"
POST_FAILURE_STOP="$WORK_DIR/post-failure.stop"
NEW_STOP="$WORK_DIR/new.stop"

mkdir -p \
  "$EVIDENCE_DIR" \
  "$HOME_DIR" \
  "$STATE_DIR" \
  "$RUNTIME_DIR/agentharbor" \
  "$WORK_DIR" \
  "$STABLE_BIN" \
  "$AH_HOME" \
  "$ACTIVATION_STORE"
chmod 700 "$HOME_DIR" "$RUNTIME_DIR" "$AH_HOME" 2>/dev/null || true

export HOME="$HOME_DIR"
export XDG_STATE_HOME="$STATE_DIR"
export XDG_RUNTIME_DIR="$RUNTIME_DIR"
export AH_HOME
export USER=root
export LOGNAME=root
export PATH="$STABLE_BIN:/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin"

old_runner_launcher_pid=
post_failure_runner_launcher_pid=
new_runner_launcher_pid=
daemon_pid_before=
daemon_pid_after_fault=
daemon_pid_after=
VERSION_N_ROOT=
VERSION_N_PLUS_ONE_ROOT=

fail() {
  printf 'FAIL: %s\n' "$*" >&2
  exit 1
}

run_logged() {
  local label=$1
  shift
  "$@" >"$EVIDENCE_DIR/${label}.stdout.log" 2>"$EVIDENCE_DIR/${label}.stderr.log"
}

copy_evidence_snapshot() {
  local label=${1:-final}
  cp "$ACTIVATION_STORE/current.json" "$EVIDENCE_DIR/current-${label}.json" 2>/dev/null || true
  cp "$PID_FILE" "$EVIDENCE_DIR/daemon-${label}.pid.json" 2>/dev/null || true
  if [ -e "$ACTIVATION_STORE/current" ]; then
    readlink "$ACTIVATION_STORE/current" >"$EVIDENCE_DIR/current-${label}-symlink.txt" 2>/dev/null || true
  fi
  if [ -d "$ACTIVATION_STORE/live-references" ]; then
    mkdir -p "$EVIDENCE_DIR/live-references-${label}"
    cp "$ACTIVATION_STORE"/live-references/*.json "$EVIDENCE_DIR/live-references-${label}/" 2>/dev/null || true
  fi
  find "$ACTIVATION_STORE" -maxdepth 3 -mindepth 1 -print >"$EVIDENCE_DIR/activation-store-${label}.tree" 2>/dev/null || true
  find "$ROOTS_DIR" -maxdepth 3 -mindepth 1 -print >"$EVIDENCE_DIR/appimage-roots-${label}.guest.tree" 2>/dev/null || true
}

cleanup() {
  set +e
  touch "$OLD_STOP" "$POST_FAILURE_STOP" "$NEW_STOP"
  [ -n "${old_runner_launcher_pid:-}" ] && wait "$old_runner_launcher_pid" 2>/dev/null
  [ -n "${post_failure_runner_launcher_pid:-}" ] && wait "$post_failure_runner_launcher_pid" 2>/dev/null
  [ -n "${new_runner_launcher_pid:-}" ] && wait "$new_runner_launcher_pid" 2>/dev/null
  if [ -f "$PID_FILE" ]; then
    daemon_pid=$(jq -r '.pid // empty' "$PID_FILE" 2>/dev/null || true)
    [ -n "$daemon_pid" ] && kill "$daemon_pid" 2>/dev/null
  fi
  [ -n "${daemon_pid_before:-}" ] && kill "$daemon_pid_before" 2>/dev/null
  [ -n "${daemon_pid_after_fault:-}" ] && kill "$daemon_pid_after_fault" 2>/dev/null
  [ -n "${daemon_pid_after:-}" ] && kill "$daemon_pid_after" 2>/dev/null
  copy_evidence_snapshot final
}
trap cleanup EXIT

assert_file() {
  local path=$1
  [ -f "$path" ] || fail "expected file $path"
}

assert_dir() {
  local path=$1
  [ -d "$path" ] || fail "expected directory $path"
}

assert_json() {
  local file=$1
  local message=$2
  shift 2
  jq -e "$@" "$file" >/dev/null || fail "$message"
}

wait_for_path() {
  local path=$1
  local timeout=${2:-30}
  local waited=0
  while [ "$waited" -lt "$timeout" ]; do
    [ -e "$path" ] && return 0
    sleep 1
    waited=$((waited + 1))
  done
  fail "timed out waiting for $path"
}

wait_for_current_root() {
  local root=$1
  local timeout=${2:-30}
  local waited=0
  while [ "$waited" -lt "$timeout" ]; do
    if [ -f "$ACTIVATION_STORE/current.json" ] &&
      jq -e --arg root "$root" \
        '.root == $root and .source.immutable_package_root.channel == "appimage"' \
        "$ACTIVATION_STORE/current.json" >/dev/null 2>&1; then
      return 0
    fi
    sleep 1
    waited=$((waited + 1))
  done
  cp "$ACTIVATION_STORE/current.json" "$EVIDENCE_DIR/failed-current.json" 2>/dev/null || true
  fail "current.json did not point at AppImage root $root"
}

wait_for_manifest_root() {
  local manifest=$1
  local root=$2
  local timeout=${3:-30}
  local waited=0
  while [ "$waited" -lt "$timeout" ]; do
    if [ -f "$manifest" ] &&
      jq -e --arg root "$root" '.payload_root == $root and .runtime_root_pin.status == "pinned"' "$manifest" >/dev/null 2>&1; then
      return 0
    fi
    sleep 1
    waited=$((waited + 1))
  done
  cp "$manifest" "$EVIDENCE_DIR/failed-$(basename "$manifest")" 2>/dev/null || true
  fail "$manifest did not record pinned payload root $root"
}

wait_for_daemon_version() {
  local expected_version=$1
  local previous_pid=${2:-}
  local timeout=${3:-45}
  local waited=0
  while [ "$waited" -lt "$timeout" ]; do
    if [ -f "$PID_FILE" ]; then
      local pid pid_version
      pid=$(jq -r '.pid // empty' "$PID_FILE" 2>/dev/null || true)
      pid_version=$(jq -r '.version // empty' "$PID_FILE" 2>/dev/null || true)
      if [ -n "$pid" ] &&
        [ "$pid_version" = "$expected_version" ] &&
        { [ -z "$previous_pid" ] || [ "$pid" != "$previous_pid" ]; } &&
        kill -0 "$pid" 2>/dev/null; then
        printf '%s\n' "$pid"
        return 0
      fi
    fi
    sleep 1
    waited=$((waited + 1))
  done
  cp "$PID_FILE" "$EVIDENCE_DIR/failed-daemon.pid.json" 2>/dev/null || true
  fail "timed out waiting for daemon version $expected_version"
}

record_proc_exe() {
  local pid=$1
  local label=$2
  if ! readlink -f "/proc/$pid/exe" >"$EVIDENCE_DIR/${label}.proc-exe.txt" 2>"$EVIDENCE_DIR/${label}.proc-exe.stderr.log"; then
    printf 'unreadable /proc/%s/exe; AppImage execution may be rooted in mount or extraction internals\n' "$pid" >"$EVIDENCE_DIR/${label}.proc-exe.txt"
  fi
}

assert_proc_env_root() {
  local pid=$1
  local root=$2
  local label=$3
  tr '\0' '\n' <"/proc/$pid/environ" >"$EVIDENCE_DIR/${label}.env.txt" ||
    fail "$label pid $pid has no readable environment"
  grep -Fx "AH_RUNTIME_ROOT=$root" "$EVIDENCE_DIR/${label}.env.txt" >/dev/null ||
    fail "$label pid $pid does not carry AH_RUNTIME_ROOT=$root"
  grep -Fx "AH_RUNTIME_ROOT_CHANNEL=appimage" "$EVIDENCE_DIR/${label}.env.txt" >/dev/null ||
    fail "$label pid $pid does not carry AH_RUNTIME_ROOT_CHANNEL=appimage"
}

assert_live_reference_for_runner() {
  local root=$1
  local session_id=$2
  jq -e --arg root "$root" --arg session_id "$session_id" \
    'select(.kind == "runner" and .runtime_root.root == $root and .runtime_root.source.immutable_package_root.channel == "appimage" and .metadata.session_id == $session_id)' \
    "$ACTIVATION_STORE"/live-references/*.json >/dev/null ||
    fail "missing AppImage runner live reference for $session_id on root $root"
}

assert_daemon_rolled_back_after_post_takeover_fault() {
  local pid pid_version expected_version original_pid_state
  expected_version=$(basename "$VERSION_N_ROOT")
  pid=$(jq -r '.pid // empty' "$PID_FILE" 2>/dev/null || true)
  pid_version=$(jq -r '.version // empty' "$PID_FILE" 2>/dev/null || true)
  if kill -0 "$daemon_pid_before" 2>/dev/null; then
    original_pid_state=live-or-unreaped
  else
    original_pid_state=not-live
  fi
  printf 'original_n_pid=%s\nrestored_pid=%s\nrestored_version=%s\noriginal_n_pid_state=%s\n' \
    "$daemon_pid_before" "$pid" "$pid_version" "$original_pid_state" \
    >"$EVIDENCE_DIR/daemon-after-post-takeover-fault.txt"
  [ -n "$pid" ] || fail "post-takeover fault left daemon pid file without a pid"
  [ "$pid" != "$daemon_pid_before" ] ||
    fail "post-takeover fault did not restore daemon N from a new process"
  [ "$pid_version" = "$expected_version" ] ||
    fail "post-takeover fault restored daemon version $pid_version, expected $expected_version"
  kill -0 "$pid" 2>/dev/null || fail "restored daemon pid $pid is not live after post-takeover fault"
  record_proc_exe "$pid" daemon-after-post-takeover-fault
  assert_proc_env_root "$pid" "$VERSION_N_ROOT" daemon-after-post-takeover-fault
}

activate_appimage_root() {
  local root=$1
  local label=$2
  run_logged "activate-$label" \
    ah daemon activate-installed-version \
    --installed-version-dir "$root" \
    --storage-mode external-immutable \
    --activation-store "$ACTIVATION_STORE" \
    --runtime-channel appimage \
    --pid-file "$PID_FILE" \
    --control-sock "$CONTROL_SOCK"
}

activate_appimage_root_with_fault_expect_failure() {
  set +e
  AH_DAEMON_ACTIVATION_FAULT=after-successor-before-publication \
    ah daemon activate-installed-version \
    --installed-version-dir "$VERSION_N_PLUS_ONE_ROOT" \
    --storage-mode external-immutable \
    --activation-store "$ACTIVATION_STORE" \
    --runtime-channel appimage \
    --pid-file "$PID_FILE" \
    --control-sock "$CONTROL_SOCK" \
    >"$EVIDENCE_DIR/activate-n-plus-one-fault.stdout.log" \
    2>"$EVIDENCE_DIR/activate-n-plus-one-fault.stderr.log"
  local status=$?
  set -e
  printf '%s\n' "$status" >"$EVIDENCE_DIR/activate-n-plus-one-fault.status"
  [ "$status" -ne 0 ] || fail "faulted AppImage activation unexpectedly succeeded"
  grep -E 'after successor daemon takeover|after-successor-before-publication|activation fault injection|daemon rollback succeeded' \
    "$EVIDENCE_DIR/activate-n-plus-one-fault.stdout.log" \
    "$EVIDENCE_DIR/activate-n-plus-one-fault.stderr.log" \
    >"$EVIDENCE_DIR/activate-n-plus-one-fault.expected-error-lines.log" ||
    fail "faulted AppImage activation did not report post-takeover rollback failure"
  grep -q 'after successor daemon takeover' "$EVIDENCE_DIR/activate-n-plus-one-fault.expected-error-lines.log" ||
    fail "post-takeover AppImage fault evidence did not mention successor takeover"
  grep -q 'daemon rollback succeeded' "$EVIDENCE_DIR/activate-n-plus-one-fault.expected-error-lines.log" ||
    fail "post-takeover AppImage fault evidence did not mention daemon rollback success"
}

start_daemon() {
  local label=$1
  ah daemon serve \
    --pid-file "$PID_FILE" \
    --control-sock "$CONTROL_SOCK" \
    --task-manager-sock "$TASK_MANAGER_SOCK" \
    --no-rest \
    --no-acp \
    >"$EVIDENCE_DIR/daemon-$label.stdout.log" \
    2>"$EVIDENCE_DIR/daemon-$label.stderr.log" &
}

start_runner() {
  local label=$1
  local session_id=$2
  local session_sock=$3
  local manifest=$4
  local stop_file=$5
  local script
  script="printf '$label:pre\n'; while [ ! -f '$stop_file' ]; do printf '$label:tick\n'; sleep 1; done; printf '$label:post\n'"

  ah agent record \
    --headless \
    --passthrough \
    --session-id "$session_id" \
    --task-manager-socket "$TASK_MANAGER_SOCK" \
    --session-socket "$session_sock" \
    --runner-manifest "$manifest" \
    --out-file "$EVIDENCE_DIR/$label.ahr" \
    -- \
    /bin/bash -lc "$script" \
    >"$EVIDENCE_DIR/$label-runner.stdout.log" \
    2>"$EVIDENCE_DIR/$label-runner.stderr.log" &
}

cleanup_old_root_expect_refusal() {
  set +e
  ah daemon cleanup-installed-version \
    --storage-mode external-immutable \
    --installed-version-dir "$VERSION_N_ROOT" \
    --activation-store "$ACTIVATION_STORE" \
    >"$EVIDENCE_DIR/cleanup-refusal.stdout.log" \
    2>"$EVIDENCE_DIR/cleanup-refusal.stderr.log"
  local status=$?
  set -e
  printf '%s\n' "$status" >"$EVIDENCE_DIR/cleanup-refusal.status"
  [ "$status" -ne 0 ] || fail "external immutable cleanup unexpectedly succeeded while old runners were live"
  grep -q 'refusing to clean installed version root' "$EVIDENCE_DIR/cleanup-refusal.stderr.log" ||
    fail "cleanup refusal did not report installed-version root"
  grep -q 'kind: runner' "$EVIDENCE_DIR/cleanup-refusal.stderr.log" ||
    fail "cleanup refusal did not report runner blocker"
  grep -q "$VERSION_N_ROOT" "$EVIDENCE_DIR/cleanup-refusal.stderr.log" ||
    fail "cleanup refusal did not report old AppImage root"
}

cleanup_old_root_expect_not_managed() {
  run_logged cleanup-not-managed \
    ah daemon cleanup-installed-version \
    --storage-mode external-immutable \
    --installed-version-dir "$VERSION_N_ROOT" \
    --activation-store "$ACTIVATION_STORE"
  grep -q "external immutable installed version $VERSION_N_ROOT is not managed by the activation store; no files were removed" "$EVIDENCE_DIR/cleanup-not-managed.stdout.log" ||
    fail "external immutable cleanup did not report not-managed"
}

printf 'version_n=%s\nversion_n_plus_one=%s\n' "$VERSION_N" "$VERSION_N_PLUS_ONE" >"$EVIDENCE_DIR/versions.txt"

run_logged apt-update apt-get update -qq
run_logged apt-prereqs bash -lc \
  'apt-get install -y --no-install-recommends jq procps ca-certificates fuse libfuse2t64 || apt-get install -y --no-install-recommends jq procps ca-certificates fuse libfuse2'

cp "$LAUNCHER" "$STABLE_BIN/ah"
chmod 0755 "$STABLE_BIN/ah"

VERSION_N_ROOT="$ROOTS_DIR/agent-harbor-appimage-$VERSION_N-x86_64-linux"
VERSION_N_PLUS_ONE_ROOT="$ROOTS_DIR/agent-harbor-appimage-$VERSION_N_PLUS_ONE-x86_64-linux"

assert_file /appimage/agent-harbor.AppImage
assert_file "$VERSION_N_ROOT/AppImage"
assert_file "$VERSION_N_ROOT/bin/ah"
assert_file "$VERSION_N_PLUS_ONE_ROOT/AppImage"
assert_file "$VERSION_N_PLUS_ONE_ROOT/bin/ah"

readlink "$VERSION_N_ROOT/AppImage" >"$EVIDENCE_DIR/version-n-appimage-symlink.txt"
readlink "$VERSION_N_PLUS_ONE_ROOT/AppImage" >"$EVIDENCE_DIR/version-n-plus-one-appimage-symlink.txt"

run_logged ah-version-direct-n "$VERSION_N_ROOT/bin/ah" --version
run_logged launcher-no-current ah --version && fail "AppImage launcher unexpectedly succeeded without current payload"
grep -q 'no current AppImage root' "$EVIDENCE_DIR/launcher-no-current.stderr.log" ||
  fail "launcher without current did not fail clearly"

run_logged activate-n-direct \
  "$VERSION_N_ROOT/bin/ah" daemon activate-installed-version \
  --installed-version-dir "$VERSION_N_ROOT" \
  --storage-mode external-immutable \
  --activation-store "$ACTIVATION_STORE" \
  --runtime-channel appimage \
  --pid-file "$PID_FILE" \
  --control-sock "$CONTROL_SOCK"
wait_for_current_root "$VERSION_N_ROOT"
assert_json "$ACTIVATION_STORE/current.json" \
  "AppImage current metadata did not record installed-version dir" \
  --arg root "$VERSION_N_ROOT" \
  '.metadata.installed_version_dir == $root and .metadata.storage_mode == "external-immutable"'
copy_evidence_snapshot after-bootstrap-n

run_logged ah-version-launcher-n ah --version
start_daemon "$VERSION_N"
daemon_pid_before=$(wait_for_daemon_version "$(basename "$VERSION_N_ROOT")")
wait_for_path "$TASK_MANAGER_SOCK" 30
record_proc_exe "$daemon_pid_before" daemon-before-failed-activation
assert_proc_env_root "$daemon_pid_before" "$VERSION_N_ROOT" daemon-before-failed-activation

start_runner old old-appimage-post-takeover-rollback-session "$OLD_SESSION_SOCK" "$OLD_MANIFEST" "$OLD_STOP"
old_runner_launcher_pid=$!
wait_for_manifest_root "$OLD_MANIFEST" "$VERSION_N_ROOT"
old_runner_pid=$(jq -r '.pid' "$OLD_MANIFEST")
kill -0 "$old_runner_pid" 2>/dev/null || fail "old runner pid $old_runner_pid is not live before failed activation"
record_proc_exe "$old_runner_pid" old-runner-before-failed-activation
assert_proc_env_root "$old_runner_pid" "$VERSION_N_ROOT" old-runner-before-failed-activation
assert_live_reference_for_runner "$VERSION_N_ROOT" old-appimage-post-takeover-rollback-session

activate_appimage_root_with_fault_expect_failure
copy_evidence_snapshot after-failed-activation
wait_for_current_root "$VERSION_N_ROOT"
assert_daemon_rolled_back_after_post_takeover_fault
daemon_pid_after_fault=$(jq -r '.pid // empty' "$PID_FILE")
kill -0 "$old_runner_pid" 2>/dev/null || fail "old runner pid $old_runner_pid died during faulted AppImage activation"
record_proc_exe "$old_runner_pid" old-runner-after-failed-activation
assert_proc_env_root "$old_runner_pid" "$VERSION_N_ROOT" old-runner-after-failed-activation
assert_live_reference_for_runner "$VERSION_N_ROOT" old-appimage-post-takeover-rollback-session

start_runner post-failure post-failure-appimage-post-takeover-rollback-session "$POST_FAILURE_SESSION_SOCK" "$POST_FAILURE_MANIFEST" "$POST_FAILURE_STOP"
post_failure_runner_launcher_pid=$!
wait_for_manifest_root "$POST_FAILURE_MANIFEST" "$VERSION_N_ROOT"
post_failure_runner_pid=$(jq -r '.pid' "$POST_FAILURE_MANIFEST")
kill -0 "$post_failure_runner_pid" 2>/dev/null || fail "post-failure runner pid $post_failure_runner_pid is not live"
record_proc_exe "$post_failure_runner_pid" post-failure-runner-before-repair
assert_proc_env_root "$post_failure_runner_pid" "$VERSION_N_ROOT" post-failure-runner-before-repair
assert_live_reference_for_runner "$VERSION_N_ROOT" post-failure-appimage-post-takeover-rollback-session

activate_appimage_root "$VERSION_N_PLUS_ONE_ROOT" n-plus-one-repair
wait_for_current_root "$VERSION_N_PLUS_ONE_ROOT"
daemon_pid_after=$(wait_for_daemon_version "$(basename "$VERSION_N_PLUS_ONE_ROOT")" "$daemon_pid_after_fault")
[ "$daemon_pid_after" != "$daemon_pid_after_fault" ] || fail "daemon PID did not advance after AppImage repair activation"
record_proc_exe "$daemon_pid_after" daemon-after-repair
assert_proc_env_root "$daemon_pid_after" "$VERSION_N_PLUS_ONE_ROOT" daemon-after-repair
copy_evidence_snapshot after-repair

kill -0 "$old_runner_pid" 2>/dev/null || fail "old runner pid $old_runner_pid died during AppImage repair activation"
kill -0 "$post_failure_runner_pid" 2>/dev/null || fail "post-failure runner pid $post_failure_runner_pid died during AppImage repair activation"
record_proc_exe "$old_runner_pid" old-runner-after-repair
record_proc_exe "$post_failure_runner_pid" post-failure-runner-after-repair
assert_proc_env_root "$old_runner_pid" "$VERSION_N_ROOT" old-runner-after-repair
assert_proc_env_root "$post_failure_runner_pid" "$VERSION_N_ROOT" post-failure-runner-after-repair
assert_live_reference_for_runner "$VERSION_N_ROOT" old-appimage-post-takeover-rollback-session
assert_live_reference_for_runner "$VERSION_N_ROOT" post-failure-appimage-post-takeover-rollback-session

start_runner new new-appimage-post-takeover-rollback-session "$NEW_SESSION_SOCK" "$NEW_MANIFEST" "$NEW_STOP"
new_runner_launcher_pid=$!
wait_for_manifest_root "$NEW_MANIFEST" "$VERSION_N_PLUS_ONE_ROOT"
new_runner_pid=$(jq -r '.pid' "$NEW_MANIFEST")
kill -0 "$new_runner_pid" 2>/dev/null || fail "new runner pid $new_runner_pid is not live"
record_proc_exe "$new_runner_pid" new-runner-after-repair
assert_proc_env_root "$new_runner_pid" "$VERSION_N_PLUS_ONE_ROOT" new-runner-after-repair
assert_live_reference_for_runner "$VERSION_N_PLUS_ONE_ROOT" new-appimage-post-takeover-rollback-session

cleanup_old_root_expect_refusal

touch "$OLD_STOP" "$POST_FAILURE_STOP"
wait "$old_runner_launcher_pid"
old_runner_launcher_pid=
wait "$post_failure_runner_launcher_pid"
post_failure_runner_launcher_pid=

cleanup_old_root_expect_not_managed
assert_dir "$VERSION_N_ROOT"
assert_dir "$VERSION_N_PLUS_ONE_ROOT"
wait_for_current_root "$VERSION_N_PLUS_ONE_ROOT"
kill -0 "$new_runner_pid" 2>/dev/null || fail "new runner died before final assertions"

cat >"$EVIDENCE_DIR/assertions.json" <<EOF
{
  "appimage_roots_assembled_side_by_side": true,
  "shared_immutable_appimage_artifact": true,
  "stable_launcher_used_for_daemon_and_runners": true,
  "version_n": "$VERSION_N",
  "version_n_plus_one": "$VERSION_N_PLUS_ONE",
  "fault": "after-successor-before-publication",
  "fault_mode": "after-successor-before-publication",
  "faulted_activation_status": $(cat "$EVIDENCE_DIR/activate-n-plus-one-fault.status"),
  "faulted_activation_failed_after_successor_takeover": true,
  "daemon_rollback_success_log": true,
  "post_takeover_fault_logs_reported_takeover_and_rollback_success": true,
  "current_metadata_stayed_on_n_after_fault": true,
  "daemon_pid_after_fault": $daemon_pid_after_fault,
  "daemon_version_n_after_fault": true,
  "post_takeover_fault_restored_daemon_from_new_n_process": true,
  "daemon_pid_changed_after_fault": true,
  "old_runner_survived_faulted_activation": true,
  "old_runner_survived_fault": true,
  "post_failure_runner_payload_root": "$VERSION_N_ROOT",
  "post_failure_runner_on_n": true,
  "repair_activation_succeeded": true,
  "repair_to_n_plus_one": true,
  "current_metadata_advanced_to_n_plus_one_after_repair": true,
  "daemon_pid_before": $daemon_pid_before,
  "daemon_pid_after": $daemon_pid_after,
  "daemon_handoff_observed_after_repair": true,
  "old_n_runners_survived_repair": true,
  "new_runner_payload_root": "$VERSION_N_PLUS_ONE_ROOT",
  "cleanup_refused_live_old_runners": true,
  "cleanup_reported_external_root_not_managed": true,
  "old_user_owned_root_still_exists": true
}
EOF

copy_evidence_snapshot final-pass
printf 'AppImage Linux post-takeover rollback upgrade assertions passed\n'
