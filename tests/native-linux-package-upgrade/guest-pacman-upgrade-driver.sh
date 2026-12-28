#!/usr/bin/env bash
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

set -euo pipefail

VERSION_N=${AH_PACMAN_UPGRADE_VERSION_N:-0.0.100}
VERSION_N_PLUS_ONE=${AH_PACMAN_UPGRADE_VERSION_N_PLUS_ONE:-0.0.101}

EVIDENCE_DIR=/evidence
PACKAGES_DIR=/packages
ROOT=/tmp/ah-native-linux-pacman-upgrade
HOME_DIR="$ROOT/home"
STATE_DIR="$ROOT/state"
RUNTIME_DIR="$ROOT/runtime"
WORK_DIR="$ROOT/work"
AH_HOME="$STATE_DIR/agent-harbor"
ACTIVATION_STORE=/var/lib/agent-harbor
PID_FILE="$AH_HOME/server.pid"
CONTROL_SOCK="$RUNTIME_DIR/agentharbor/daemon.sock"
TASK_MANAGER_SOCK="$RUNTIME_DIR/agentharbor/task-manager.sock"
OLD_SESSION_SOCK="$RUNTIME_DIR/old-runner.session.sock"
NEW_SESSION_SOCK="$RUNTIME_DIR/new-runner.session.sock"
OLD_MANIFEST="$EVIDENCE_DIR/old-runner.manifest.json"
NEW_MANIFEST="$EVIDENCE_DIR/new-runner.manifest.json"
OLD_STOP="$WORK_DIR/old.stop"
NEW_STOP="$WORK_DIR/new.stop"

mkdir -p \
  "$EVIDENCE_DIR" \
  "$HOME_DIR" \
  "$STATE_DIR" \
  "$RUNTIME_DIR/agentharbor" \
  "$WORK_DIR" \
  "$AH_HOME"
chmod 700 "$HOME_DIR" "$RUNTIME_DIR" "$AH_HOME" 2>/dev/null || true

export HOME="$HOME_DIR"
export XDG_STATE_HOME="$STATE_DIR"
export XDG_RUNTIME_DIR="$RUNTIME_DIR"
export AH_HOME
export AH_ACTIVATION_STORE="$ACTIVATION_STORE"
# The recorder (`ah agent record`) finds the daemon by these, not by the socket
# it is given. Without them it looks at the default place, finds none and starts
# a daemon of its own beside the one under test.
export AH_DAEMON_PID_FILE="$PID_FILE"
export AH_DAEMON_CONTROL_SOCK="$CONTROL_SOCK"
export USER=root
export LOGNAME=root

old_runner_launcher_pid=
new_runner_launcher_pid=
daemon_pid_before=
daemon_pid_after=

fail() {
  printf 'FAIL: %s\n' "$*" >&2
  exit 1
}

run_logged() {
  local label=$1
  shift
  "$@" >"$EVIDENCE_DIR/${label}.stdout.log" 2>"$EVIDENCE_DIR/${label}.stderr.log"
}

# The version directory of the runtime root the daemon publishes. Its `version`
# field is a payload identity, which names the version only when the launcher
# started the daemon, not when a hand-over did.
daemon_runtime_version() {
  jq -r --arg versions "$ACTIVATION_STORE/versions/" \
    '.runtime_root // empty | ltrimstr($versions)' "$PID_FILE" 2>/dev/null || true
}

# A hand-over's successor explains itself only in the daemon log. The apk
# scriptlets run without AH_HOME, so theirs is beside the PID file.
copy_daemon_logs() {
  local log
  mkdir -p "$EVIDENCE_DIR/daemon-logs/home" "$EVIDENCE_DIR/daemon-logs/pid-file-dir"
  for log in "$AH_HOME"/*.log* "$AH_HOME"/*.handover; do
    cp "$log" "$EVIDENCE_DIR/daemon-logs/home/$(basename "$log").txt" 2>/dev/null || true
  done
  for log in "$(dirname "$PID_FILE")"/*.log* "$PID_FILE".handover; do
    cp "$log" "$EVIDENCE_DIR/daemon-logs/pid-file-dir/$(basename "$log").txt" 2>/dev/null || true
  done
}

copy_evidence_snapshot() {
  copy_daemon_logs
  cp "$ACTIVATION_STORE/current.json" "$EVIDENCE_DIR/current.json" 2>/dev/null || true
  cp "$PID_FILE" "$EVIDENCE_DIR/daemon.pid.json" 2>/dev/null || true
  run_logged pacman-query pacman -Q agent-harbor-fs agent-harbor-ai-tools agent-harbor || true
  run_logged pacman-files pacman -Ql agent-harbor-fs agent-harbor-ai-tools agent-harbor || true
  cp /var/log/pacman.log "$EVIDENCE_DIR/pacman.log" 2>/dev/null || true
  if [ -d "$ACTIVATION_STORE/live-references" ]; then
    mkdir -p "$EVIDENCE_DIR/live-references"
    cp "$ACTIVATION_STORE"/live-references/*.json "$EVIDENCE_DIR/live-references/" 2>/dev/null || true
  fi
  find "$ACTIVATION_STORE" -maxdepth 3 -mindepth 1 -print >"$EVIDENCE_DIR/activation-store.tree" 2>/dev/null || true
}

cleanup() {
  set +e
  touch "$OLD_STOP" "$NEW_STOP"
  [ -n "${old_runner_launcher_pid:-}" ] && wait "$old_runner_launcher_pid" 2>/dev/null
  [ -n "${new_runner_launcher_pid:-}" ] && wait "$new_runner_launcher_pid" 2>/dev/null
  if [ -f "$PID_FILE" ]; then
    daemon_pid=$(jq -r '.pid // empty' "$PID_FILE" 2>/dev/null || true)
    [ -n "$daemon_pid" ] && kill "$daemon_pid" 2>/dev/null
  fi
  [ -n "${daemon_pid_before:-}" ] && kill "$daemon_pid_before" 2>/dev/null
  [ -n "${daemon_pid_after:-}" ] && kill "$daemon_pid_after" 2>/dev/null
  copy_evidence_snapshot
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

assert_no_dir() {
  local path=$1
  [ ! -d "$path" ] || fail "expected directory to be removed: $path"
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

wait_for_json_root() {
  local file=$1
  local version=$2
  local timeout=${3:-30}
  local expected_root="$ACTIVATION_STORE/versions/$version"
  local waited=0
  while [ "$waited" -lt "$timeout" ]; do
    if [ -f "$file" ] &&
      jq -e --arg version "$version" --arg root "$expected_root" \
        '.root == $root and .source.activation_store_version.version == $version' \
        "$file" >/dev/null 2>&1; then
      return 0
    fi
    sleep 1
    waited=$((waited + 1))
  done
  cp "$file" "$EVIDENCE_DIR/failed-$(basename "$file")" 2>/dev/null || true
  fail "$file did not point at managed version $version"
}

wait_for_manifest_root() {
  local manifest=$1
  local version=$2
  local timeout=${3:-30}
  local expected_root="$ACTIVATION_STORE/versions/$version"
  local waited=0
  while [ "$waited" -lt "$timeout" ]; do
    if [ -f "$manifest" ] &&
      jq -e --arg root "$expected_root" '.payload_root == $root' "$manifest" >/dev/null 2>&1; then
      return 0
    fi
    sleep 1
    waited=$((waited + 1))
  done
  cp "$manifest" "$EVIDENCE_DIR/failed-$(basename "$manifest")" 2>/dev/null || true
  fail "$manifest did not record payload root $expected_root"
}

wait_for_daemon_version() {
  local version=$1
  local previous_pid=${2:-}
  local timeout=${3:-45}
  local waited=0
  while [ "$waited" -lt "$timeout" ]; do
    if [ -f "$PID_FILE" ]; then
      local pid pid_version
      pid=$(jq -r '.pid // empty' "$PID_FILE" 2>/dev/null || true)
      pid_version=$(daemon_runtime_version)
      if [ -n "$pid" ] &&
        [ "$pid_version" = "$version" ] &&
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
  fail "timed out waiting for daemon version $version"
}

assert_proc_exe_under_version() {
  local pid=$1
  local version=$2
  local label=$3
  local exe
  exe=$(readlink -f "/proc/$pid/exe") || fail "$label pid $pid has no /proc exe"
  printf '%s\n' "$exe" >"$EVIDENCE_DIR/${label}.proc-exe.txt"
  case "$exe" in
  "$ACTIVATION_STORE/versions/$version/"*) ;;
  *)
    fail "$label pid $pid executes $exe, expected under $ACTIVATION_STORE/versions/$version"
    ;;
  esac
}

assert_live_reference_for_runner() {
  local version=$1
  local session_id=$2
  jq -e --arg version "$version" --arg session_id "$session_id" \
    'select(.kind == "runner" and .runtime_root.root == ("/var/lib/agent-harbor/versions/" + $version) and .metadata.session_id == $session_id)' \
    "$ACTIVATION_STORE"/live-references/*.json >/dev/null ||
    fail "missing runner live reference for $session_id on version $version"
}

inspect_arch_package_hooks() {
  local package_file=$1
  local label=$2
  local listing="$EVIDENCE_DIR/${label}.pkg-files.txt"
  local install_script="$EVIDENCE_DIR/${label}.INSTALL"

  bsdtar -tf "$package_file" >"$listing"
  grep -qx '.INSTALL' "$listing" || fail "$package_file does not contain .INSTALL"
  bsdtar -xOf "$package_file" .INSTALL >"$install_script"
  grep -q 'post_install()' "$install_script" || fail "$package_file .INSTALL lacks post_install hook"
  grep -q 'post_upgrade()' "$install_script" || fail "$package_file .INSTALL lacks post_upgrade hook"
  grep -q 'daemon activate-installed-version' "$install_script" ||
    fail "$package_file .INSTALL does not run installed-version activation"
}

pacman_install_version() {
  local version=$1
  run_logged "pacman-install-$version" \
    env \
    AH_NFPM_DAEMON_PID_FILE="$PID_FILE" \
    AH_NFPM_DAEMON_CONTROL_SOCK="$CONTROL_SOCK" \
    pacman -U --noconfirm \
    "$PACKAGES_DIR/$version"/agent-harbor-fs-*.pkg.tar.zst \
    "$PACKAGES_DIR/$version"/agent-harbor-ai-tools-*.pkg.tar.zst \
    "$PACKAGES_DIR/$version"/agent-harbor-[0-9]*.pkg.tar.zst
}

start_daemon() {
  local version=$1
  /usr/bin/ah daemon serve \
    --pid-file "$PID_FILE" \
    --control-sock "$CONTROL_SOCK" \
    --task-manager-sock "$TASK_MANAGER_SOCK" \
    --no-rest \
    --no-acp \
    >"$EVIDENCE_DIR/daemon-$version.stdout.log" \
    2>"$EVIDENCE_DIR/daemon-$version.stderr.log" &
}

start_runner() {
  local version=$1
  local label=$2
  local session_id=$3
  local session_sock=$4
  local manifest=$5
  local stop_file=$6
  local script
  script="printf '$label:pre\n'; while [ ! -f '$stop_file' ]; do printf '$label:tick\n'; sleep 1; done; printf '$label:post\n'"

  /usr/bin/ah agent record \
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

cleanup_old_version_expect_refusal() {
  set +e
  /usr/bin/ah daemon cleanup-installed-version \
    --storage-mode managed \
    --version-id "$VERSION_N" \
    --activation-store "$ACTIVATION_STORE" \
    >"$EVIDENCE_DIR/cleanup-refusal.stdout.log" \
    2>"$EVIDENCE_DIR/cleanup-refusal.stderr.log"
  local status=$?
  set -e
  printf '%s\n' "$status" >"$EVIDENCE_DIR/cleanup-refusal.status"
  [ "$status" -ne 0 ] || fail "cleanup unexpectedly succeeded while old runner was live"
  grep -q 'refusing to clean installed version root' "$EVIDENCE_DIR/cleanup-refusal.stderr.log" ||
    fail "cleanup refusal did not report installed-version root"
  grep -q 'kind: runner' "$EVIDENCE_DIR/cleanup-refusal.stderr.log" ||
    fail "cleanup refusal did not report runner blocker"
  grep -q "$ACTIVATION_STORE/versions/$VERSION_N" "$EVIDENCE_DIR/cleanup-refusal.stderr.log" ||
    fail "cleanup refusal did not report old version root"
}

cleanup_old_version_expect_success() {
  run_logged cleanup-success \
    /usr/bin/ah daemon cleanup-installed-version \
    --storage-mode managed \
    --version-id "$VERSION_N" \
    --activation-store "$ACTIVATION_STORE"
  grep -q "removed managed installed version $VERSION_N" "$EVIDENCE_DIR/cleanup-success.stdout.log" ||
    fail "cleanup success output did not report removed version $VERSION_N"
}

printf 'version_n=%s\nversion_n_plus_one=%s\n' "$VERSION_N" "$VERSION_N_PLUS_ONE" >"$EVIDENCE_DIR/versions.txt"

run_logged pacman-prereqs pacman -Sy --noconfirm --needed jq procps-ng ca-certificates bash fuse3 tmux

inspect_arch_package_hooks "$PACKAGES_DIR/$VERSION_N_PLUS_ONE"/agent-harbor-[0-9]*.pkg.tar.zst agent-harbor

pacman_install_version "$VERSION_N"
wait_for_json_root "$ACTIVATION_STORE/current.json" "$VERSION_N"
assert_file /usr/bin/ah
assert_dir "$ACTIVATION_STORE/versions/$VERSION_N"
assert_file "$ACTIVATION_STORE/versions/$VERSION_N/bin/ah"
run_logged ah-version-n /usr/bin/ah --version

start_daemon "$VERSION_N"
daemon_pid_before=$(wait_for_daemon_version "$VERSION_N")
wait_for_path "$TASK_MANAGER_SOCK" 30
assert_proc_exe_under_version "$daemon_pid_before" "$VERSION_N" daemon-before-upgrade

start_runner "$VERSION_N" old old-pacman-upgrade-session "$OLD_SESSION_SOCK" "$OLD_MANIFEST" "$OLD_STOP"
old_runner_launcher_pid=$!
wait_for_manifest_root "$OLD_MANIFEST" "$VERSION_N"
old_runner_pid=$(jq -r '.pid' "$OLD_MANIFEST")
kill -0 "$old_runner_pid" 2>/dev/null || fail "old runner pid $old_runner_pid is not live before upgrade"
assert_proc_exe_under_version "$old_runner_pid" "$VERSION_N" old-runner-before-upgrade
assert_live_reference_for_runner "$VERSION_N" old-pacman-upgrade-session

pacman_install_version "$VERSION_N_PLUS_ONE"
wait_for_json_root "$ACTIVATION_STORE/current.json" "$VERSION_N_PLUS_ONE"
daemon_pid_after=$(wait_for_daemon_version "$VERSION_N_PLUS_ONE" "$daemon_pid_before")
[ "$daemon_pid_after" != "$daemon_pid_before" ] || fail "daemon PID did not advance after Pacman upgrade"
assert_proc_exe_under_version "$daemon_pid_after" "$VERSION_N_PLUS_ONE" daemon-after-upgrade

kill -0 "$old_runner_pid" 2>/dev/null || fail "old runner pid $old_runner_pid died during pacman upgrade"
assert_proc_exe_under_version "$old_runner_pid" "$VERSION_N" old-runner-after-upgrade
assert_live_reference_for_runner "$VERSION_N" old-pacman-upgrade-session

start_runner "$VERSION_N_PLUS_ONE" new new-pacman-upgrade-session "$NEW_SESSION_SOCK" "$NEW_MANIFEST" "$NEW_STOP"
new_runner_launcher_pid=$!
wait_for_manifest_root "$NEW_MANIFEST" "$VERSION_N_PLUS_ONE"
new_runner_pid=$(jq -r '.pid' "$NEW_MANIFEST")
kill -0 "$new_runner_pid" 2>/dev/null || fail "new runner pid $new_runner_pid is not live"
assert_proc_exe_under_version "$new_runner_pid" "$VERSION_N_PLUS_ONE" new-runner-after-upgrade
assert_live_reference_for_runner "$VERSION_N_PLUS_ONE" new-pacman-upgrade-session

cleanup_old_version_expect_refusal

touch "$OLD_STOP"
wait "$old_runner_launcher_pid"
old_runner_launcher_pid=

cleanup_old_version_expect_success
assert_no_dir "$ACTIVATION_STORE/versions/$VERSION_N"
assert_dir "$ACTIVATION_STORE/versions/$VERSION_N_PLUS_ONE"
wait_for_json_root "$ACTIVATION_STORE/current.json" "$VERSION_N_PLUS_ONE"
kill -0 "$new_runner_pid" 2>/dev/null || fail "new runner died before final assertions"

grep -q 'upgraded agent-harbor (' /var/log/pacman.log ||
  fail "pacman log did not record agent-harbor upgrade"
grep -q 'upgraded agent-harbor-fs' /var/log/pacman.log ||
  fail "pacman log did not record agent-harbor-fs upgrade"
grep -q 'transaction completed' /var/log/pacman.log ||
  fail "pacman log did not record completed transaction"

cat >"$EVIDENCE_DIR/assertions.json" <<EOF
{
  "pacman_install_and_upgrade_used_pacman_u": true,
  "version_n": "$VERSION_N",
  "version_n_plus_one": "$VERSION_N_PLUS_ONE",
  "old_runner_survived_pacman_upgrade": true,
  "old_runner_payload_root": "$ACTIVATION_STORE/versions/$VERSION_N",
  "new_runner_payload_root": "$ACTIVATION_STORE/versions/$VERSION_N_PLUS_ONE",
  "daemon_pid_before": $daemon_pid_before,
  "daemon_pid_after": $daemon_pid_after,
  "daemon_handoff_observed": true,
  "cleanup_refused_live_old_runner": true,
  "cleanup_removed_old_after_runner_exit": true,
  "arch_package_contains_post_upgrade_activation_hook": true
}
EOF

copy_evidence_snapshot
printf 'Pacman package-manager upgrade assertions passed\n'
