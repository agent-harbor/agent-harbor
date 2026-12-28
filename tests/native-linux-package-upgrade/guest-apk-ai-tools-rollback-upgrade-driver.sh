#!/usr/bin/env bash
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

set -euo pipefail

VERSION_N=${AH_APK_AI_TOOLS_ROLLBACK_UPGRADE_VERSION_N:-0.0.240}
VERSION_N_PLUS_ONE=${AH_APK_AI_TOOLS_ROLLBACK_UPGRADE_VERSION_N_PLUS_ONE:-0.0.241}
FAULT_MODE=${AH_APK_AI_TOOLS_ROLLBACK_UPGRADE_FAULT_MODE:-unsupported-runner-protocol}

EVIDENCE_DIR=/evidence
PACKAGES_DIR=/packages
ROOT=/tmp/ah-native-linux-apk-ai-tools-rollback-upgrade
HOME_DIR="$ROOT/home"
STATE_DIR="$ROOT/state"
RUNTIME_DIR="$ROOT/runtime"
WORK_DIR="$ROOT/work"
AH_HOME="$STATE_DIR/agent-harbor"
ACTIVATION_STORE=/var/lib/agent-harbor
# Alpine apk maintainer scripts run with a sanitized environment. The package
# activation hook must discover the live daemon through the normal root daemon
# PID location instead of the test-only AH_NFPM_DAEMON_PID_FILE override.
PID_FILE=/root/.local/state/agent-harbor/server.pid
CONTROL_SOCK="$RUNTIME_DIR/agentharbor/daemon.sock"
TASK_MANAGER_SOCK="$RUNTIME_DIR/agentharbor/task-manager.sock"
OLD_SESSION_SOCK="$RUNTIME_DIR/old-ai-tool-runner.session.sock"
STALE_SESSION_SOCK="$RUNTIME_DIR/stale-runner.session.sock"
UNSUPPORTED_SESSION_SOCK="$RUNTIME_DIR/unsupported-runner.session.sock"
POST_FAILURE_SESSION_SOCK="$RUNTIME_DIR/post-failure-ai-tool-runner.session.sock"
NEW_SESSION_SOCK="$RUNTIME_DIR/new-ai-tool-runner.session.sock"
OLD_MANIFEST="$EVIDENCE_DIR/old-ai-tool-runner.manifest.json"
STALE_MANIFEST="$EVIDENCE_DIR/stale-runner.manifest.json"
UNSUPPORTED_MANIFEST="$EVIDENCE_DIR/unsupported-runner.manifest.json"
POST_FAILURE_MANIFEST="$EVIDENCE_DIR/post-failure-ai-tool-runner.manifest.json"
NEW_MANIFEST="$EVIDENCE_DIR/new-ai-tool-runner.manifest.json"
OLD_READY="$EVIDENCE_DIR/old-codex.ready"
POST_FAILURE_READY="$EVIDENCE_DIR/post-failure-codex.ready"
NEW_READY="$EVIDENCE_DIR/new-codex.ready"
OLD_STOP="$WORK_DIR/old-codex.stop"
STALE_STOP="$WORK_DIR/stale.stop"
UNSUPPORTED_STOP="$WORK_DIR/unsupported.stop"
POST_FAILURE_STOP="$WORK_DIR/post-failure-codex.stop"
NEW_STOP="$WORK_DIR/new-codex.stop"

mkdir -p \
  "$EVIDENCE_DIR" \
  "$HOME_DIR" \
  "$STATE_DIR" \
  "$RUNTIME_DIR/agentharbor" \
  "$WORK_DIR" \
  "$AH_HOME" \
  "$(dirname "$PID_FILE")"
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
stale_runner_launcher_pid=
unsupported_runner_launcher_pid=
post_failure_runner_launcher_pid=
new_runner_launcher_pid=
daemon_pid_before=
daemon_pid_after=
daemon_pid_after_fault=
faulted_apk_status=
apk_recorded_n_plus_one_after_fault=false
stale_runner_pid=
stale_reference_path=
unsupported_runner_pid=
unsupported_reference_path=
# One below the oldest runner protocol a daemon accepts
# (RUNNER_PROTOCOL_VERSION_MIN_SUPPORTED, crates/ah-core/src/task_manager_wire.rs).
UNSUPPORTED_RUNNER_PROTOCOL_VERSION=0

fail() {
  printf 'FAIL: %s\n' "$*" >&2
  exit 1
}

run_logged() {
  local label=$1
  shift
  "$@" >"$EVIDENCE_DIR/${label}.stdout.log" 2>"$EVIDENCE_DIR/${label}.stderr.log"
}

apk_query_all() {
  apk info -vv agent-harbor-fs agent-harbor-ai-tools agent-harbor
}

copy_package_state() {
  local label=${1:-final}
  cp /lib/apk/db/installed "$EVIDENCE_DIR/apk-db-installed-${label}.txt" 2>/dev/null || true
  cp /etc/apk/world "$EVIDENCE_DIR/apk-world-${label}.txt" 2>/dev/null || true
}

# The version directory of the runtime root the daemon publishes. Its `version`
# field is a payload identity, which names the version only when the launcher
# started the daemon, not when a hand-over did.
daemon_runtime_version() {
  jq -r --arg versions "$ACTIVATION_STORE/versions/" \
    '.runtime_root // empty | ltrimstr($versions)' "$PID_FILE" 2>/dev/null || true
}

# A hand-over's successor explains itself in the daemon log and the hand-over
# record. The apk scriptlets run without AH_HOME, so their daemon logs in its
# standard place; the hand-over record is beside the PID file.
SCRIPTLET_LOG_DIR=/root/.local/share/agent-harbor
copy_daemon_logs() {
  local log
  mkdir -p "$EVIDENCE_DIR/daemon-logs/home" "$EVIDENCE_DIR/daemon-logs/pid-file-dir" \
    "$EVIDENCE_DIR/daemon-logs/scriptlet"
  for log in "$AH_HOME"/*.log* "$AH_HOME"/*.handover; do
    cp "$log" "$EVIDENCE_DIR/daemon-logs/home/$(basename "$log").txt" 2>/dev/null || true
  done
  for log in "$(dirname "$PID_FILE")"/*.log* "$PID_FILE".handover; do
    cp "$log" "$EVIDENCE_DIR/daemon-logs/pid-file-dir/$(basename "$log").txt" 2>/dev/null || true
  done
  for log in "$SCRIPTLET_LOG_DIR"/*.log*; do
    cp "$log" "$EVIDENCE_DIR/daemon-logs/scriptlet/$(basename "$log").txt" 2>/dev/null || true
  done
}

copy_evidence_snapshot() {
  local label=${1:-final}
  copy_daemon_logs
  cp "$ACTIVATION_STORE/current.json" "$EVIDENCE_DIR/current-${label}.json" 2>/dev/null || true
  cp "$PID_FILE" "$EVIDENCE_DIR/daemon-${label}.pid.json" 2>/dev/null || true
  run_logged "apk-query-${label}" apk_query_all || true
  if [ -d "$ACTIVATION_STORE/live-references" ]; then
    mkdir -p "$EVIDENCE_DIR/live-references-${label}"
    cp "$ACTIVATION_STORE"/live-references/*.json "$EVIDENCE_DIR/live-references-${label}/" 2>/dev/null || true
  fi
  find "$ACTIVATION_STORE" -maxdepth 4 -mindepth 1 -print >"$EVIDENCE_DIR/activation-store-${label}.tree" 2>/dev/null || true
  copy_package_state "$label"
}

cleanup() {
  set +e
  touch "$OLD_STOP" "$STALE_STOP" "$UNSUPPORTED_STOP" "$POST_FAILURE_STOP" "$NEW_STOP"
  [ -n "${old_runner_launcher_pid:-}" ] && wait "$old_runner_launcher_pid" 2>/dev/null
  [ -n "${stale_runner_launcher_pid:-}" ] && wait "$stale_runner_launcher_pid" 2>/dev/null
  [ -n "${unsupported_runner_launcher_pid:-}" ] && wait "$unsupported_runner_launcher_pid" 2>/dev/null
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

wait_for_dead_pid() {
  local pid=$1
  local timeout=${2:-15}
  local waited=0
  while [ "$waited" -lt "$timeout" ]; do
    if ! kill -0 "$pid" 2>/dev/null; then
      return 0
    fi
    sleep 1
    waited=$((waited + 1))
  done
  fail "pid $pid was still visible after ${timeout}s"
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

assert_shell_tool_cmdline_under_version() {
  local pid=$1
  local version=$2
  local tool=$3
  local label=$4
  local expected="$ACTIVATION_STORE/versions/$version/bin/$tool"
  tr '\0' '\n' <"/proc/$pid/cmdline" >"$EVIDENCE_DIR/${label}.cmdline.txt"
  grep -Fx "$expected" "$EVIDENCE_DIR/${label}.cmdline.txt" >/dev/null ||
    fail "$label pid $pid cmdline does not include $expected"
  if grep -F "/usr/lib/agent-harbor/pkg/$version/bin/$tool" "$EVIDENCE_DIR/${label}.cmdline.txt" >/dev/null; then
    fail "$label pid $pid resolved to package-source payload instead of activation-store payload"
  fi
}

assert_daemon_still_old_after_failed_upgrade() {
  local pid pid_version
  pid=$(jq -r '.pid // empty' "$PID_FILE" 2>/dev/null || true)
  pid_version=$(daemon_runtime_version)
  printf 'expected_old_pid=%s\nactual_pid=%s\nactual_version=%s\n' \
    "$daemon_pid_before" "$pid" "$pid_version" >"$EVIDENCE_DIR/daemon-after-failed-upgrade.txt"
  [ "$pid" = "$daemon_pid_before" ] || fail "failed upgrade changed daemon pid from $daemon_pid_before to $pid"
  [ "$pid_version" = "$VERSION_N" ] || fail "failed upgrade changed daemon version to $pid_version"
  kill -0 "$pid" 2>/dev/null || fail "old daemon pid $pid is not live after failed upgrade"
  assert_proc_exe_under_version "$pid" "$VERSION_N" daemon-after-failed-upgrade
}

assert_daemon_rolled_back_after_post_takeover_fault() {
  local pid pid_version original_pid_state
  pid=$(jq -r '.pid // empty' "$PID_FILE" 2>/dev/null || true)
  pid_version=$(daemon_runtime_version)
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
  [ "$pid_version" = "$VERSION_N" ] ||
    fail "post-takeover fault restored daemon version $pid_version, expected $VERSION_N"
  kill -0 "$pid" 2>/dev/null ||
    fail "restored daemon pid $pid is not live after post-takeover fault"
  assert_proc_exe_under_version "$pid" "$VERSION_N" daemon-after-post-takeover-fault
}

assert_live_reference_for_runner() {
  local version=$1
  local session_id=$2
  jq -e --arg version "$version" --arg session_id "$session_id" \
    'select(.kind == "runner" and .runtime_root.root == ("/var/lib/agent-harbor/versions/" + $version) and .metadata.session_id == $session_id)' \
    "$ACTIVATION_STORE"/live-references/*.json >/dev/null ||
    fail "missing runner live reference for $session_id on version $version"
}

find_runner_reference_path() {
  local session_id=$1
  local ref
  for ref in "$ACTIVATION_STORE"/live-references/*.json; do
    [ -e "$ref" ] || continue
    if jq -e --arg session_id "$session_id" \
      'select(.kind == "runner" and .metadata.session_id == $session_id)' \
      "$ref" >/dev/null 2>&1; then
      printf '%s\n' "$ref"
      return 0
    fi
  done
  return 1
}

assert_stale_runner_reference() {
  local version=$1
  local session_id=$2
  local pid=$3
  stale_reference_path=$(find_runner_reference_path "$session_id") ||
    fail "missing stale runner reference for $session_id"
  cp "$stale_reference_path" "$EVIDENCE_DIR/stale-runner-live-reference-before-fault.json"
  jq -e --arg version "$version" --arg session_id "$session_id" --argjson pid "$pid" \
    '.kind == "runner" and .pid == $pid and .runtime_root.root == ("/var/lib/agent-harbor/versions/" + $version) and .metadata.session_id == $session_id' \
    "$stale_reference_path" >/dev/null ||
    fail "stale runner reference did not match pid/session/version"
  if kill -0 "$pid" 2>/dev/null; then
    fail "stale runner pid $pid is still live"
  fi
}

# The successful hand-over removes the reference of a runner whose process is
# gone (specs/Live-Upgrades.md, "Stale runner references").
assert_stale_runner_reference_removed() {
  [ -n "${stale_reference_path:-}" ] || fail "stale reference path was not recorded"
  [ ! -e "$stale_reference_path" ] ||
    fail "the repaired upgrade kept the reference of a dead runner: $stale_reference_path"
  printf '%s\n' "$stale_reference_path" >"$EVIDENCE_DIR/stale-runner-live-reference-removed.path"
}

# The upgrade must fail for the reason this test induces, not for another one.
# The successor's refusal is in the hand-over record, its log and the output of
# apk; run this after copy_evidence_snapshot has collected the first two.
assert_unsupported_runner_refusal() {
  local reference_id
  local output="$EVIDENCE_DIR/unsupported-runner-refusal.log"
  reference_id=$(jq -r '.reference_id' "$EVIDENCE_DIR/unsupported-runner-live-reference-before-fault.json")
  grep -rhF "live runner reference $reference_id declares unsupported protocol version $UNSUPPORTED_RUNNER_PROTOCOL_VERSION; supported range is" \
    "$EVIDENCE_DIR/apk-upgrade-fault.stdout.log" \
    "$EVIDENCE_DIR/apk-upgrade-fault.stderr.log" \
    "$EVIDENCE_DIR/daemon-logs" >"$output" ||
    fail "the failed upgrade was not refused because of runner reference $reference_id"
  kill -0 "$unsupported_runner_pid" 2>/dev/null ||
    fail "the refused upgrade ended unsupported runner pid $unsupported_runner_pid"
  [ -f "$unsupported_reference_path" ] ||
    fail "the refused upgrade removed a live runner's reference: $unsupported_reference_path"
}

# The operator's repair: end the session that blocks the upgrade. The runner
# removes its own reference; the test never edits the store. The runner's exit
# status is recorded as evidence and not judged.
end_unsupported_runner() {
  local waited=0
  touch "$UNSUPPORTED_STOP"
  while [ -e "$unsupported_reference_path" ]; do
    [ "$waited" -lt 60 ] ||
      fail "unsupported runner pid $unsupported_runner_pid did not remove its reference within 60s of its end"
    sleep 1
    waited=$((waited + 1))
  done
  # The launcher execs the runner, so this is our own child. Once it has ended it
  # is a zombie, or already collected by bash and gone from /proc.
  waited=0
  while grep -qs '^State:[[:space:]]*[^ZX[:space:]]' "/proc/$unsupported_runner_launcher_pid/status"; do
    [ "$waited" -lt 60 ] ||
      fail "unsupported runner pid $unsupported_runner_pid still runs 60s after it removed its reference"
    sleep 1
    waited=$((waited + 1))
  done
  set +e
  wait "$unsupported_runner_launcher_pid"
  printf '%s\n' "$?" >"$EVIDENCE_DIR/unsupported-runner-ended.status"
  set -e
  unsupported_runner_launcher_pid=
}

induce_current_pointer_directory_fault() {
  local current_pointer="$ACTIVATION_STORE/current"

  wait_for_json_root "$ACTIVATION_STORE/current.json" "$VERSION_N"
  if [ -e "$current_pointer" ] || [ -L "$current_pointer" ]; then
    readlink "$current_pointer" >"$EVIDENCE_DIR/current-pointer-before-publication-fault.txt" 2>/dev/null || true
    rm -f "$current_pointer"
  fi
  mkdir "$current_pointer"
  printf '%s\n' "$current_pointer" >"$EVIDENCE_DIR/current-pointer-directory-fault.path"
  cp "$ACTIVATION_STORE/current.json" "$EVIDENCE_DIR/current-json-before-publication-fault.json"
  [ -d "$current_pointer" ] || fail "failed to create current pointer directory fault"
}

clear_current_pointer_directory_fault() {
  local current_pointer="$ACTIVATION_STORE/current"

  [ -d "$current_pointer" ] || fail "current pointer directory fault was not present before repair"
  rmdir "$current_pointer"
  printf '%s\n' "$current_pointer" >"$EVIDENCE_DIR/current-pointer-directory-fault-cleared.path"
  wait_for_json_root "$ACTIVATION_STORE/current.json" "$VERSION_N"
}

assert_ai_tools_present() {
  local version=$1
  for tool in codex codex-acp claude-code-acp; do
    assert_file "$ACTIVATION_STORE/versions/$version/bin/$tool"
  done
  assert_file "$ACTIVATION_STORE/versions/$version/lib/agent-harbor/claude-code-acp/package-marker.txt"
}

assert_tool_metadata() {
  local file=$1
  local version=$2
  local tool=$3
  local expected_root="$ACTIVATION_STORE/versions/$version"
  grep -Fx "tool=$tool" "$file" >/dev/null || fail "$file did not report tool=$tool"
  grep -Fx "version=$version" "$file" >/dev/null || fail "$file did not report version=$version"
  grep -Fx "argv0=$expected_root/bin/$tool" "$file" >/dev/null ||
    fail "$file did not report activation-store argv0 for $tool version $version"
  grep -Fx "runtime_root=$expected_root" "$file" >/dev/null ||
    fail "$file did not report runtime root $expected_root"
  if grep -F "/usr/lib/agent-harbor/pkg/$version/bin/$tool" "$file" >/dev/null; then
    fail "$file reported package-source path for $tool version $version"
  fi
}

apk_installed_full_version() {
  local package=$1
  awk -v pkg="$package" '
    BEGIN { RS = ""; FS = "\n" }
    {
      name = "";
      version = "";
      for (i = 1; i <= NF; i++) {
        if ($i ~ /^P:/) {
          name = substr($i, 3);
        }
        if ($i ~ /^V:/) {
          version = substr($i, 3);
        }
      }
      if (name == pkg) {
        print version;
        exit;
      }
    }
  ' /lib/apk/db/installed
}

apk_installed_upstream_version() {
  local package=$1
  local full
  full=$(apk_installed_full_version "$package")
  if [ -z "$full" ]; then
    return 1
  fi
  printf '%s\n' "${full%-r*}"
}

assert_apk_installed_version() {
  local package=$1
  local version=$2
  local installed
  installed=$(apk_installed_upstream_version "$package") ||
    fail "$package is not installed"
  printf '%s\n' "$installed" >"$EVIDENCE_DIR/${package}-installed-${version}.txt"
  [ "$installed" = "$version" ] || fail "$package is installed at $installed, expected $version"
}

run_apk_environment_probe() {
  set +e
  env \
    AH_DAEMON_UPGRADE_FAULT=before-adoption \
    AH_DAEMON_ACTIVATION_FAULT=after-successor-before-publication \
    apk add --allow-untrusted "$PACKAGES_DIR"/probe/ah-apk-env-probe_*.apk \
    >"$EVIDENCE_DIR/apk-env-probe.stdout.log" \
    2>"$EVIDENCE_DIR/apk-env-probe.stderr.log"
  local status=$?
  set -e
  printf '%s\n' "$status" >"$EVIDENCE_DIR/apk-env-probe.status"
  [ "$status" -eq 0 ] || fail "APK environment probe package failed to install"
  cp /apk-scriptlet-env-probe.env "$EVIDENCE_DIR/apk-scriptlet-env-probe.env"
  cp /apk-scriptlet-env-probe.fault "$EVIDENCE_DIR/apk-scriptlet-env-probe.fault"
  grep -qx 'AH_DAEMON_UPGRADE_FAULT=unset' "$EVIDENCE_DIR/apk-scriptlet-env-probe.fault" ||
    fail "apk preserved AH_DAEMON_UPGRADE_FAULT unexpectedly; inspect apk-scriptlet-env-probe.*"
  grep -qx 'AH_DAEMON_ACTIVATION_FAULT=unset' "$EVIDENCE_DIR/apk-scriptlet-env-probe.fault" ||
    fail "apk preserved AH_DAEMON_ACTIVATION_FAULT unexpectedly; inspect apk-scriptlet-env-probe.*"
  if grep -q '^AH_DAEMON_UPGRADE_FAULT=' "$EVIDENCE_DIR/apk-scriptlet-env-probe.env"; then
    fail "apk scriptlet environment unexpectedly contained AH_DAEMON_UPGRADE_FAULT"
  fi
  if grep -q '^AH_DAEMON_ACTIVATION_FAULT=' "$EVIDENCE_DIR/apk-scriptlet-env-probe.env"; then
    fail "apk scriptlet environment unexpectedly contained AH_DAEMON_ACTIVATION_FAULT"
  fi
}

assert_scriptlet_failure_evidence() {
  local output="$EVIDENCE_DIR/apk-upgrade-fault.expected-error-lines.log"
  local found=0
  local file
  : >"$output"
  for file in \
    "$EVIDENCE_DIR/apk-upgrade-fault.stdout.log" \
    "$EVIDENCE_DIR/apk-upgrade-fault.stderr.log"; do
    if [ -f "$file" ]; then
      case "$FAULT_MODE" in
      unsupported-runner-protocol)
        if grep -E 'post-upgrade|script exited with error|successor daemon pid|exited with status|ERROR: agent-harbor-(cli|ai-tools)' "$file" >>"$output"; then
          found=1
        fi
        ;;
      after-successor-before-publication)
        if grep -E 'after successor daemon takeover|before publishing current pointer|commit symlink|Is a directory|script exited with error|successor daemon pid|exited with status|ERROR: agent-harbor-(cli|ai-tools)|daemon rollback succeeded' "$file" >>"$output"; then
          found=1
        fi
        ;;
      esac
    fi
  done
  [ "$found" -eq 1 ] || fail "faulted apk upgrade did not expose scriptlet or activation rollback failure evidence"
  case "$FAULT_MODE" in
  after-successor-before-publication)
    grep -q 'after successor daemon takeover' "$output" ||
      fail "post-takeover fault evidence did not mention successor takeover"
    grep -Eq 'before publishing current pointer|commit symlink|Is a directory' "$output" ||
      fail "post-takeover fault evidence did not mention current-pointer publication failure"
    grep -q 'daemon rollback succeeded' "$output" ||
      fail "post-takeover fault evidence did not mention daemon rollback success"
    ;;
  esac
}

apk_install_version() {
  local version=$1
  run_logged "apk-add-$version" \
    env \
    AH_NFPM_DAEMON_PID_FILE="$PID_FILE" \
    AH_NFPM_DAEMON_CONTROL_SOCK="$CONTROL_SOCK" \
    apk add --allow-untrusted \
    "$PACKAGES_DIR/$version"/agent-harbor-fs_*.apk \
    "$PACKAGES_DIR/$version"/agent-harbor_*.apk \
    "$PACKAGES_DIR/$version"/agent-harbor-ai-tools_*.apk
}

apk_upgrade_with_fault_expect_failure() {
  case "$FAULT_MODE" in
  unsupported-runner-protocol)
    set +e
    env \
      AH_NFPM_DAEMON_PID_FILE="$PID_FILE" \
      AH_NFPM_DAEMON_CONTROL_SOCK="$CONTROL_SOCK" \
      AH_DAEMON_UPGRADE_FAULT=before-adoption \
      apk add --allow-untrusted \
      "$PACKAGES_DIR/$VERSION_N_PLUS_ONE"/agent-harbor-fs_*.apk \
      "$PACKAGES_DIR/$VERSION_N_PLUS_ONE"/agent-harbor_*.apk \
      "$PACKAGES_DIR/$VERSION_N_PLUS_ONE"/agent-harbor-ai-tools_*.apk \
      >"$EVIDENCE_DIR/apk-upgrade-fault.stdout.log" \
      2>"$EVIDENCE_DIR/apk-upgrade-fault.stderr.log"
    faulted_apk_status=$?
    set -e
    ;;
  after-successor-before-publication)
    induce_current_pointer_directory_fault
    set +e
    env \
      AH_NFPM_DAEMON_PID_FILE="$PID_FILE" \
      AH_NFPM_DAEMON_CONTROL_SOCK="$CONTROL_SOCK" \
      apk add --allow-untrusted \
      "$PACKAGES_DIR/$VERSION_N_PLUS_ONE"/agent-harbor-fs_*.apk \
      "$PACKAGES_DIR/$VERSION_N_PLUS_ONE"/agent-harbor_*.apk \
      "$PACKAGES_DIR/$VERSION_N_PLUS_ONE"/agent-harbor-ai-tools_*.apk \
      >"$EVIDENCE_DIR/apk-upgrade-fault.stdout.log" \
      2>"$EVIDENCE_DIR/apk-upgrade-fault.stderr.log"
    faulted_apk_status=$?
    set -e
    ;;
  *)
    fail "unsupported APK AI-tools rollback fault mode: $FAULT_MODE"
    ;;
  esac
  printf '%s\n' "$faulted_apk_status" >"$EVIDENCE_DIR/apk-upgrade-fault.status"
  [ "$faulted_apk_status" -ne 0 ] || fail "faulted apk upgrade unexpectedly succeeded"
  assert_scriptlet_failure_evidence

  local fs_version core_version ai_tools_version
  fs_version=$(apk_installed_upstream_version agent-harbor-fs || true)
  core_version=$(apk_installed_upstream_version agent-harbor || true)
  ai_tools_version=$(apk_installed_upstream_version agent-harbor-ai-tools || true)
  {
    printf 'apk_status=%s\n' "$faulted_apk_status"
    printf 'agent_harbor_fs_version=%s\n' "$fs_version"
    printf 'agent_harbor_version=%s\n' "$core_version"
    printf 'agent_harbor_ai_tools_version=%s\n' "$ai_tools_version"
  } >"$EVIDENCE_DIR/apk-fault-transaction-result.txt"

  [ "$fs_version" = "$VERSION_N_PLUS_ONE" ] ||
    fail "apk did not record agent-harbor-fs at $VERSION_N_PLUS_ONE after scriptlet failure: $fs_version"
  [ "$core_version" = "$VERSION_N_PLUS_ONE" ] ||
    fail "apk did not record agent-harbor at $VERSION_N_PLUS_ONE after scriptlet failure: $core_version"
  [ "$ai_tools_version" = "$VERSION_N_PLUS_ONE" ] ||
    fail "apk did not record agent-harbor-ai-tools at $VERSION_N_PLUS_ONE after scriptlet failure: $ai_tools_version"
  apk_recorded_n_plus_one_after_fault=true
  printf 'true\n' >"$EVIDENCE_DIR/apk-recorded-n-plus-one-after-fault.txt"
}

apk_repair_after_fault() {
  local repair_repo="$WORK_DIR/apk-repair-repo"
  local repair_arch repair_arch_dir fs_full_version core_full_version ai_tools_full_version
  fs_full_version=$(apk_installed_full_version agent-harbor-fs)
  core_full_version=$(apk_installed_full_version agent-harbor)
  ai_tools_full_version=$(apk_installed_full_version agent-harbor-ai-tools)
  repair_arch=$(apk --print-arch)
  repair_arch_dir="$repair_repo/$repair_arch"
  mkdir -p "$repair_arch_dir"
  cp "$PACKAGES_DIR/$VERSION_N_PLUS_ONE"/agent-harbor-fs_*.apk "$repair_arch_dir/agent-harbor-fs-$fs_full_version.apk"
  cp "$PACKAGES_DIR/$VERSION_N_PLUS_ONE"/agent-harbor_*.apk "$repair_arch_dir/agent-harbor-$core_full_version.apk"
  cp "$PACKAGES_DIR/$VERSION_N_PLUS_ONE"/agent-harbor-ai-tools_*.apk "$repair_arch_dir/agent-harbor-ai-tools-$ai_tools_full_version.apk"
  run_logged apk-index-repair-repo \
    apk index --allow-untrusted --output "$repair_arch_dir/APKINDEX.tar.gz" "$repair_arch_dir"/*.apk
  cp "$repair_arch_dir/APKINDEX.tar.gz" "$EVIDENCE_DIR/APKINDEX.repair.tar.gz"
  find "$repair_repo" -type f -print | sort >"$EVIDENCE_DIR/apk-repair-repository.files"
  printf '%s\n' "$repair_repo" >"$EVIDENCE_DIR/apk-repair-repository.txt"
  run_logged apk-fix-after-fault \
    apk fix --allow-untrusted --repository "$repair_repo" --reinstall \
    agent-harbor-fs agent-harbor-ai-tools agent-harbor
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

start_ai_tool_runner() {
  local label=$1
  local session_id=$2
  local session_sock=$3
  local manifest=$4
  local ready_file=$5
  local stop_file=$6

  /usr/bin/ah agent record \
    --headless \
    --passthrough \
    --session-id "$session_id" \
    --task-manager-socket "$TASK_MANAGER_SOCK" \
    --session-socket "$session_sock" \
    --runner-manifest "$manifest" \
    --out-file "$EVIDENCE_DIR/$label-ai-tool-runner.ahr" \
    -- \
    /usr/bin/codex --hold "$ready_file" "$stop_file" \
    >"$EVIDENCE_DIR/$label-ai-tool-runner.stdout.log" \
    2>"$EVIDENCE_DIR/$label-ai-tool-runner.stderr.log" &
}

create_stale_runner_reference() {
  start_runner "$VERSION_N" stale stale-apk-ai-tools-rollback-session "$STALE_SESSION_SOCK" "$STALE_MANIFEST" "$STALE_STOP"
  stale_runner_launcher_pid=$!
  wait_for_manifest_root "$STALE_MANIFEST" "$VERSION_N"
  stale_runner_pid=$(jq -r '.pid' "$STALE_MANIFEST")
  kill -0 "$stale_runner_pid" 2>/dev/null || fail "stale runner pid $stale_runner_pid was not live before kill"
  assert_proc_exe_under_version "$stale_runner_pid" "$VERSION_N" stale-runner-before-kill
  assert_live_reference_for_runner "$VERSION_N" stale-apk-ai-tools-rollback-session
  kill -KILL "$stale_runner_pid" 2>/dev/null || fail "failed to SIGKILL stale runner pid $stale_runner_pid"
  set +e
  wait "$stale_runner_launcher_pid" 2>/dev/null
  set -e
  stale_runner_launcher_pid=
  wait_for_dead_pid "$stale_runner_pid"
  assert_stale_runner_reference "$VERSION_N" stale-apk-ai-tools-rollback-session "$stale_runner_pid"
  copy_evidence_snapshot after-stale-runner
}

# A live N runner that declares a protocol version no daemon accepts. The
# daemon refuses its registration but doesn't end it, and a hand-over is
# refused while it lives.
create_unsupported_runner() {
  AH_RUNNER_PROTOCOL_VERSION=$UNSUPPORTED_RUNNER_PROTOCOL_VERSION \
    start_runner "$VERSION_N" unsupported unsupported-apk-ai-tools-rollback-session "$UNSUPPORTED_SESSION_SOCK" "$UNSUPPORTED_MANIFEST" "$UNSUPPORTED_STOP"
  unsupported_runner_launcher_pid=$!
  wait_for_manifest_root "$UNSUPPORTED_MANIFEST" "$VERSION_N"
  unsupported_runner_pid=$(jq -r '.pid' "$UNSUPPORTED_MANIFEST")
  kill -0 "$unsupported_runner_pid" 2>/dev/null || fail "unsupported runner pid $unsupported_runner_pid is not live"
  assert_proc_exe_under_version "$unsupported_runner_pid" "$VERSION_N" unsupported-runner-before-failed-upgrade
  assert_live_reference_for_runner "$VERSION_N" unsupported-apk-ai-tools-rollback-session
  unsupported_reference_path=$(find_runner_reference_path unsupported-apk-ai-tools-rollback-session) ||
    fail "missing live reference of the unsupported runner"
  cp "$unsupported_reference_path" "$EVIDENCE_DIR/unsupported-runner-live-reference-before-fault.json"
  jq -e --arg protocol "$UNSUPPORTED_RUNNER_PROTOCOL_VERSION" --argjson pid "$unsupported_runner_pid" \
    '.pid == $pid and .metadata.runner_protocol_version == $protocol' \
    "$unsupported_reference_path" >/dev/null ||
    fail "the unsupported runner's reference does not declare protocol version $UNSUPPORTED_RUNNER_PROTOCOL_VERSION"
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
  [ "$status" -ne 0 ] || fail "cleanup unexpectedly succeeded while old AI-tool runners were live"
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

case "$FAULT_MODE" in
unsupported-runner-protocol | after-successor-before-publication) ;;
*)
  fail "unsupported APK AI-tools rollback fault mode: $FAULT_MODE"
  ;;
esac

printf 'version_n=%s\nversion_n_plus_one=%s\nfault_mode=%s\n' \
  "$VERSION_N" "$VERSION_N_PLUS_ONE" "$FAULT_MODE" >"$EVIDENCE_DIR/versions.txt"

run_logged apk-prereqs apk add --quiet jq procps ca-certificates fuse3 tmux
run_apk_environment_probe
copy_evidence_snapshot before-install

apk_install_version "$VERSION_N"
wait_for_json_root "$ACTIVATION_STORE/current.json" "$VERSION_N"
assert_apk_installed_version agent-harbor-fs "$VERSION_N"
assert_apk_installed_version agent-harbor "$VERSION_N"
assert_apk_installed_version agent-harbor-ai-tools "$VERSION_N"
assert_dir "$ACTIVATION_STORE/versions/$VERSION_N"
assert_file "$ACTIVATION_STORE/versions/$VERSION_N/bin/ah"
assert_ai_tools_present "$VERSION_N"
run_logged ah-version-n /usr/bin/ah --version
run_logged codex-direct-n /usr/bin/codex
assert_tool_metadata "$EVIDENCE_DIR/codex-direct-n.stdout.log" "$VERSION_N" codex
copy_evidence_snapshot after-install-n

start_daemon "$VERSION_N"
daemon_pid_before=$(wait_for_daemon_version "$VERSION_N")
wait_for_path "$TASK_MANAGER_SOCK" 30
assert_proc_exe_under_version "$daemon_pid_before" "$VERSION_N" daemon-before-failed-upgrade

start_ai_tool_runner old old-apk-ai-tools-rollback-session "$OLD_SESSION_SOCK" "$OLD_MANIFEST" "$OLD_READY" "$OLD_STOP"
old_runner_launcher_pid=$!
wait_for_manifest_root "$OLD_MANIFEST" "$VERSION_N"
wait_for_path "$OLD_READY" 30
assert_tool_metadata "$OLD_READY" "$VERSION_N" codex
old_tool_pid=$(grep '^pid=' "$OLD_READY" | cut -d= -f2)
kill -0 "$old_tool_pid" 2>/dev/null || fail "old codex pid $old_tool_pid is not live before failed upgrade"
assert_shell_tool_cmdline_under_version "$old_tool_pid" "$VERSION_N" codex old-codex-before-failed-upgrade
old_runner_pid=$(jq -r '.pid' "$OLD_MANIFEST")
kill -0 "$old_runner_pid" 2>/dev/null || fail "old runner pid $old_runner_pid is not live before failed upgrade"
assert_proc_exe_under_version "$old_runner_pid" "$VERSION_N" old-ai-tool-runner-before-failed-upgrade
assert_live_reference_for_runner "$VERSION_N" old-apk-ai-tools-rollback-session

if [ "$FAULT_MODE" = unsupported-runner-protocol ]; then
  create_stale_runner_reference
  create_unsupported_runner
fi

apk_upgrade_with_fault_expect_failure
copy_evidence_snapshot after-failed-upgrade
if [ "$FAULT_MODE" = unsupported-runner-protocol ]; then
  assert_unsupported_runner_refusal
fi
wait_for_json_root "$ACTIVATION_STORE/current.json" "$VERSION_N"
case "$FAULT_MODE" in
unsupported-runner-protocol)
  assert_daemon_still_old_after_failed_upgrade
  daemon_pid_after_fault=$daemon_pid_before
  ;;
after-successor-before-publication)
  assert_daemon_rolled_back_after_post_takeover_fault
  daemon_pid_after_fault=$(jq -r '.pid // empty' "$PID_FILE")
  ;;
esac
kill -0 "$old_tool_pid" 2>/dev/null || fail "old codex pid $old_tool_pid died during faulted apk upgrade"
assert_tool_metadata "$OLD_READY" "$VERSION_N" codex
assert_shell_tool_cmdline_under_version "$old_tool_pid" "$VERSION_N" codex old-codex-after-failed-upgrade
kill -0 "$old_runner_pid" 2>/dev/null || fail "old runner pid $old_runner_pid died during faulted apk upgrade"
assert_proc_exe_under_version "$old_runner_pid" "$VERSION_N" old-ai-tool-runner-after-failed-upgrade
assert_live_reference_for_runner "$VERSION_N" old-apk-ai-tools-rollback-session
if [ "$FAULT_MODE" = unsupported-runner-protocol ]; then
  assert_stale_runner_reference "$VERSION_N" stale-apk-ai-tools-rollback-session "$stale_runner_pid"
fi

run_logged codex-direct-after-failed-upgrade /usr/bin/codex
assert_tool_metadata "$EVIDENCE_DIR/codex-direct-after-failed-upgrade.stdout.log" "$VERSION_N" codex

start_ai_tool_runner post-failure post-failure-apk-ai-tools-rollback-session "$POST_FAILURE_SESSION_SOCK" "$POST_FAILURE_MANIFEST" "$POST_FAILURE_READY" "$POST_FAILURE_STOP"
post_failure_runner_launcher_pid=$!
wait_for_manifest_root "$POST_FAILURE_MANIFEST" "$VERSION_N"
wait_for_path "$POST_FAILURE_READY" 30
assert_tool_metadata "$POST_FAILURE_READY" "$VERSION_N" codex
post_failure_tool_pid=$(grep '^pid=' "$POST_FAILURE_READY" | cut -d= -f2)
kill -0 "$post_failure_tool_pid" 2>/dev/null || fail "post-failure codex pid $post_failure_tool_pid is not live"
assert_shell_tool_cmdline_under_version "$post_failure_tool_pid" "$VERSION_N" codex post-failure-codex-before-repair
post_failure_runner_pid=$(jq -r '.pid' "$POST_FAILURE_MANIFEST")
kill -0 "$post_failure_runner_pid" 2>/dev/null || fail "post-failure runner pid $post_failure_runner_pid is not live"
assert_proc_exe_under_version "$post_failure_runner_pid" "$VERSION_N" post-failure-ai-tool-runner-before-repair
assert_live_reference_for_runner "$VERSION_N" post-failure-apk-ai-tools-rollback-session
copy_evidence_snapshot before-repair

case "$FAULT_MODE" in
unsupported-runner-protocol)
  end_unsupported_runner
  ;;
after-successor-before-publication)
  clear_current_pointer_directory_fault
  ;;
esac
apk_repair_after_fault
assert_apk_installed_version agent-harbor-fs "$VERSION_N_PLUS_ONE"
assert_apk_installed_version agent-harbor "$VERSION_N_PLUS_ONE"
assert_apk_installed_version agent-harbor-ai-tools "$VERSION_N_PLUS_ONE"
wait_for_json_root "$ACTIVATION_STORE/current.json" "$VERSION_N_PLUS_ONE"
assert_ai_tools_present "$VERSION_N_PLUS_ONE"
daemon_pid_after=$(wait_for_daemon_version "$VERSION_N_PLUS_ONE" "$daemon_pid_after_fault")
[ "$daemon_pid_after" != "$daemon_pid_after_fault" ] || fail "daemon PID did not advance after apk repair"
assert_proc_exe_under_version "$daemon_pid_after" "$VERSION_N_PLUS_ONE" daemon-after-repair
copy_evidence_snapshot after-repair
if [ "$FAULT_MODE" = unsupported-runner-protocol ]; then
  assert_stale_runner_reference_removed
fi

kill -0 "$old_tool_pid" 2>/dev/null || fail "old codex pid $old_tool_pid died during repair"
assert_tool_metadata "$OLD_READY" "$VERSION_N" codex
assert_shell_tool_cmdline_under_version "$old_tool_pid" "$VERSION_N" codex old-codex-after-repair
kill -0 "$old_runner_pid" 2>/dev/null || fail "old runner pid $old_runner_pid died during repair"
assert_proc_exe_under_version "$old_runner_pid" "$VERSION_N" old-ai-tool-runner-after-repair
assert_live_reference_for_runner "$VERSION_N" old-apk-ai-tools-rollback-session

kill -0 "$post_failure_tool_pid" 2>/dev/null || fail "post-failure codex pid $post_failure_tool_pid died during repair"
assert_tool_metadata "$POST_FAILURE_READY" "$VERSION_N" codex
assert_shell_tool_cmdline_under_version "$post_failure_tool_pid" "$VERSION_N" codex post-failure-codex-after-repair
kill -0 "$post_failure_runner_pid" 2>/dev/null || fail "post-failure runner pid $post_failure_runner_pid died during repair"
assert_proc_exe_under_version "$post_failure_runner_pid" "$VERSION_N" post-failure-ai-tool-runner-after-repair
assert_live_reference_for_runner "$VERSION_N" post-failure-apk-ai-tools-rollback-session

run_logged codex-direct-after-repair /usr/bin/codex
assert_tool_metadata "$EVIDENCE_DIR/codex-direct-after-repair.stdout.log" "$VERSION_N_PLUS_ONE" codex

start_ai_tool_runner new new-apk-ai-tools-rollback-session "$NEW_SESSION_SOCK" "$NEW_MANIFEST" "$NEW_READY" "$NEW_STOP"
new_runner_launcher_pid=$!
wait_for_manifest_root "$NEW_MANIFEST" "$VERSION_N_PLUS_ONE"
wait_for_path "$NEW_READY" 30
assert_tool_metadata "$NEW_READY" "$VERSION_N_PLUS_ONE" codex
new_tool_pid=$(grep '^pid=' "$NEW_READY" | cut -d= -f2)
kill -0 "$new_tool_pid" 2>/dev/null || fail "new codex pid $new_tool_pid is not live"
assert_shell_tool_cmdline_under_version "$new_tool_pid" "$VERSION_N_PLUS_ONE" codex new-codex-after-repair
new_runner_pid=$(jq -r '.pid' "$NEW_MANIFEST")
kill -0 "$new_runner_pid" 2>/dev/null || fail "new runner pid $new_runner_pid is not live"
assert_proc_exe_under_version "$new_runner_pid" "$VERSION_N_PLUS_ONE" new-ai-tool-runner-after-repair
assert_live_reference_for_runner "$VERSION_N_PLUS_ONE" new-apk-ai-tools-rollback-session

cleanup_old_version_expect_refusal

touch "$OLD_STOP" "$POST_FAILURE_STOP"
wait "$old_runner_launcher_pid"
old_runner_launcher_pid=
wait "$post_failure_runner_launcher_pid"
post_failure_runner_launcher_pid=
copy_evidence_snapshot after-old-runners-exit

cleanup_old_version_expect_success
assert_no_dir "$ACTIVATION_STORE/versions/$VERSION_N"
assert_dir "$ACTIVATION_STORE/versions/$VERSION_N_PLUS_ONE"
wait_for_json_root "$ACTIVATION_STORE/current.json" "$VERSION_N_PLUS_ONE"
kill -0 "$new_tool_pid" 2>/dev/null || fail "new codex died before final assertions"
kill -0 "$new_runner_pid" 2>/dev/null || fail "new runner died before final assertions"

cat >"$EVIDENCE_DIR/assertions.json" <<EOF
{
  "apk_ai_tools_rollback_upgrade_used_apk_add_for_faulted_attempt": true,
  "apk_ai_tools_rollback_upgrade_used_apk_fix_reinstall_for_repair": true,
  "version_n": "$VERSION_N",
  "version_n_plus_one": "$VERSION_N_PLUS_ONE",
  "fault": "$FAULT_MODE",
  "fault_mode": "$FAULT_MODE",
  "apk_scriptlet_preserved_ah_daemon_upgrade_fault": false,
  "apk_scriptlet_preserved_ah_daemon_activation_fault": false,
  "apk_scriptlet_environment_probe_recorded": true,
  "fault_injection_route": "$([ "$FAULT_MODE" = unsupported-runner-protocol ] && printf unsupported-runner-protocol || printf activation-store-current-directory-publication-failure)",
  "faulted_apk_status": $faulted_apk_status,
  "apk_recorded_n_plus_one_after_fault": $apk_recorded_n_plus_one_after_fault,
  "scriptlet_failure_evidence_recorded": true,
  "stale_runner_pid": ${stale_runner_pid:-0},
  "stale_runner_live_reference_created": $([ "$FAULT_MODE" = unsupported-runner-protocol ] && printf true || printf false),
  "stale_runner_live_reference_kept_by_refused_upgrade": $([ "$FAULT_MODE" = unsupported-runner-protocol ] && printf true || printf false),
  "stale_runner_live_reference_removed_by_repair": $([ "$FAULT_MODE" = unsupported-runner-protocol ] && printf true || printf false),
  "unsupported_runner_pid": ${unsupported_runner_pid:-0},
  "unsupported_runner_live_reference_created": $([ "$FAULT_MODE" = unsupported-runner-protocol ] && printf true || printf false),
  "unsupported_runner_refusal_reported": $([ "$FAULT_MODE" = unsupported-runner-protocol ] && printf true || printf false),
  "unsupported_runner_ended_before_repair": $([ "$FAULT_MODE" = unsupported-runner-protocol ] && printf true || printf false),
  "current_pointer_directory_fault_created": $([ "$FAULT_MODE" = after-successor-before-publication ] && printf true || printf false),
  "current_pointer_directory_fault_cleared_before_repair": $([ "$FAULT_MODE" = after-successor-before-publication ] && printf true || printf false),
  "ai_tool_payloads_are_deterministic_shell_fixtures": true,
  "current_metadata_stayed_on_n_after_fault": true,
  "daemon_pid_after_fault": $daemon_pid_after_fault,
  "daemon_pid_unchanged_after_fault": $([ "$FAULT_MODE" = unsupported-runner-protocol ] && printf true || printf false),
  "daemon_version_n_after_fault": true,
  "post_takeover_fault_restored_daemon_from_new_n_process": $([ "$FAULT_MODE" = after-successor-before-publication ] && printf true || printf false),
  "post_takeover_fault_logs_reported_takeover_and_rollback_success": $([ "$FAULT_MODE" = after-successor-before-publication ] && printf true || printf false),
  "post_takeover_publication_failure_evidence_recorded": $([ "$FAULT_MODE" = after-successor-before-publication ] && printf true || printf false),
  "old_codex_survived_faulted_apk_upgrade": true,
  "old_ai_tool_runner_survived_faulted_apk_upgrade": true,
  "post_failure_direct_codex_payload_root": "$ACTIVATION_STORE/versions/$VERSION_N",
  "post_failure_runner_payload_root": "$ACTIVATION_STORE/versions/$VERSION_N",
  "apk_fix_reinstall_repair_succeeded": true,
  "current_metadata_advanced_to_n_plus_one_after_repair": true,
  "n_plus_one_activation_root_contains_ai_tools": true,
  "daemon_pid_before": $daemon_pid_before,
  "daemon_pid_after": $daemon_pid_after,
  "daemon_handoff_observed_after_repair": true,
  "old_n_ai_tool_runners_survived_repair": true,
  "new_direct_codex_payload_root": "$ACTIVATION_STORE/versions/$VERSION_N_PLUS_ONE",
  "new_runner_payload_root": "$ACTIVATION_STORE/versions/$VERSION_N_PLUS_ONE",
  "cleanup_refused_live_old_ai_tool_runners": true,
  "cleanup_removed_old_after_runners_exit": true
}
EOF

cp "$ACTIVATION_STORE/current.json" "$EVIDENCE_DIR/current.json" 2>/dev/null || true
find "$ACTIVATION_STORE" -maxdepth 4 -mindepth 1 -print >"$EVIDENCE_DIR/activation-store.tree" 2>/dev/null || true
copy_evidence_snapshot final-pass
printf 'APK AI tools package-manager rollback upgrade assertions passed\n'
