#!/usr/bin/env bash
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

set -euo pipefail

VERSION_N=${AH_DEB_AI_TOOLS_ROLLBACK_UPGRADE_VERSION_N:-0.0.220}
VERSION_N_PLUS_ONE=${AH_DEB_AI_TOOLS_ROLLBACK_UPGRADE_VERSION_N_PLUS_ONE:-0.0.221}
FAULT_MODE=${AH_DEB_AI_TOOLS_ROLLBACK_UPGRADE_FAULT_MODE:-before-adoption}

EVIDENCE_DIR=/evidence
PACKAGES_DIR=/packages
ROOT=/tmp/ah-native-linux-deb-ai-tools-rollback-upgrade
HOME_DIR="$ROOT/home"
STATE_DIR="$ROOT/state"
RUNTIME_DIR="$ROOT/runtime"
WORK_DIR="$ROOT/work"
AH_HOME="$STATE_DIR/agent-harbor"
ACTIVATION_STORE=/var/lib/agent-harbor
PID_FILE="$AH_HOME/server.pid"
CONTROL_SOCK="$RUNTIME_DIR/agentharbor/daemon.sock"
TASK_MANAGER_SOCK="$RUNTIME_DIR/agentharbor/task-manager.sock"
OLD_SESSION_SOCK="$RUNTIME_DIR/old-ai-tool-runner.session.sock"
POST_FAILURE_SESSION_SOCK="$RUNTIME_DIR/post-failure-ai-tool-runner.session.sock"
NEW_SESSION_SOCK="$RUNTIME_DIR/new-ai-tool-runner.session.sock"
OLD_MANIFEST="$EVIDENCE_DIR/old-ai-tool-runner.manifest.json"
POST_FAILURE_MANIFEST="$EVIDENCE_DIR/post-failure-ai-tool-runner.manifest.json"
NEW_MANIFEST="$EVIDENCE_DIR/new-ai-tool-runner.manifest.json"
OLD_READY="$EVIDENCE_DIR/old-codex.ready"
POST_FAILURE_READY="$EVIDENCE_DIR/post-failure-codex.ready"
NEW_READY="$EVIDENCE_DIR/new-codex.ready"
OLD_STOP="$WORK_DIR/old-codex.stop"
POST_FAILURE_STOP="$WORK_DIR/post-failure-codex.stop"
NEW_STOP="$WORK_DIR/new-codex.stop"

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
export DEBIAN_FRONTEND=noninteractive
export USER=root
export LOGNAME=root

old_runner_launcher_pid=
post_failure_runner_launcher_pid=
new_runner_launcher_pid=
daemon_pid_before=
daemon_pid_after=
daemon_pid_after_fault=

fail() {
  printf 'FAIL: %s\n' "$*" >&2
  exit 1
}

run_logged() {
  local label=$1
  shift
  "$@" >"$EVIDENCE_DIR/${label}.stdout.log" 2>"$EVIDENCE_DIR/${label}.stderr.log"
}

copy_package_logs() {
  cp /var/log/apt/history.log "$EVIDENCE_DIR/apt-history.log" 2>/dev/null || true
  cp /var/log/apt/term.log "$EVIDENCE_DIR/apt-term.log" 2>/dev/null || true
  cp /var/log/dpkg.log "$EVIDENCE_DIR/dpkg.log" 2>/dev/null || true
}

record_dpkg_configure_order() {
  local label=$1
  if [ ! -f /var/log/dpkg.log ]; then
    return 0
  fi
  grep -E ' (configure agent-harbor-(fs|cli|ai-tools)(:| )|status [^ ]+ agent-harbor-(fs|cli|ai-tools)(:| ))' /var/log/dpkg.log \
    >"$EVIDENCE_DIR/dpkg-agent-harbor-state-${label}.log" 2>/dev/null || true
  grep -E ' configure agent-harbor-(fs|cli|ai-tools)(:| )' /var/log/dpkg.log \
    >"$EVIDENCE_DIR/dpkg-configure-order-${label}.log" 2>/dev/null || true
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
  local label=${1:-final}
  copy_daemon_logs
  cp "$ACTIVATION_STORE/current.json" "$EVIDENCE_DIR/current-${label}.json" 2>/dev/null || true
  cp "$PID_FILE" "$EVIDENCE_DIR/daemon-${label}.pid.json" 2>/dev/null || true
  run_logged "dpkg-query-${label}" dpkg-query -W 'agent-harbor*' || true
  run_logged "dpkg-status-${label}" dpkg -s agent-harbor-fs agent-harbor-ai-tools agent-harbor || true
  if [ -d "$ACTIVATION_STORE/live-references" ]; then
    mkdir -p "$EVIDENCE_DIR/live-references-${label}"
    cp "$ACTIVATION_STORE"/live-references/*.json "$EVIDENCE_DIR/live-references-${label}/" 2>/dev/null || true
  fi
  find "$ACTIVATION_STORE" -maxdepth 4 -mindepth 1 -print >"$EVIDENCE_DIR/activation-store-${label}.tree" 2>/dev/null || true
  record_dpkg_configure_order "$label"
  copy_package_logs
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

assert_live_reference_for_runner() {
  local version=$1
  local session_id=$2
  jq -e --arg version "$version" --arg session_id "$session_id" \
    'select(.kind == "runner" and .runtime_root.root == ("/var/lib/agent-harbor/versions/" + $version) and .metadata.session_id == $session_id)' \
    "$ACTIVATION_STORE"/live-references/*.json >/dev/null ||
    fail "missing runner live reference for $session_id on version $version"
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

assert_dpkg_configured_version() {
  local package=$1
  local version=$2
  local status
  status=$(dpkg-query -W -f='${Status} ${Version}\n' "$package")
  printf '%s\n' "$status" >"$EVIDENCE_DIR/${package}-configured-${version}.txt"
  case "$status" in
  "install ok installed ${version}"*) ;;
  *)
    fail "$package is not configured at $version: $status"
    ;;
  esac
}

assert_configure_order_recorded() {
  local label=$1
  [ -s "$EVIDENCE_DIR/dpkg-configure-order-${label}.log" ] ||
    fail "missing dpkg configure-order evidence for $label"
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

apt_install_version() {
  local version=$1
  run_logged "apt-install-$version" \
    env \
    AH_NFPM_DAEMON_PID_FILE="$PID_FILE" \
    AH_NFPM_DAEMON_CONTROL_SOCK="$CONTROL_SOCK" \
    apt-get install -y --no-install-recommends \
    "$PACKAGES_DIR/$version"/agent-harbor-fs_*.deb \
    "$PACKAGES_DIR/$version"/agent-harbor_*.deb \
    "$PACKAGES_DIR/$version"/agent-harbor-ai-tools_*.deb
}

apt_upgrade_with_fault_expect_failure_or_incomplete_config() {
  set +e
  case "$FAULT_MODE" in
  before-adoption)
    env \
      AH_NFPM_DAEMON_PID_FILE="$PID_FILE" \
      AH_NFPM_DAEMON_CONTROL_SOCK="$CONTROL_SOCK" \
      AH_DAEMON_UPGRADE_FAULT=before-adoption \
      apt-get install -y --no-install-recommends \
      "$PACKAGES_DIR/$VERSION_N_PLUS_ONE"/agent-harbor-fs_*.deb \
      "$PACKAGES_DIR/$VERSION_N_PLUS_ONE"/agent-harbor_*.deb \
      "$PACKAGES_DIR/$VERSION_N_PLUS_ONE"/agent-harbor-ai-tools_*.deb \
      >"$EVIDENCE_DIR/apt-upgrade-fault.stdout.log" \
      2>"$EVIDENCE_DIR/apt-upgrade-fault.stderr.log"
    ;;
  after-successor-before-publication)
    env \
      AH_NFPM_DAEMON_PID_FILE="$PID_FILE" \
      AH_NFPM_DAEMON_CONTROL_SOCK="$CONTROL_SOCK" \
      AH_DAEMON_ACTIVATION_FAULT=after-successor-before-publication \
      apt-get install -y --no-install-recommends \
      "$PACKAGES_DIR/$VERSION_N_PLUS_ONE"/agent-harbor-fs_*.deb \
      "$PACKAGES_DIR/$VERSION_N_PLUS_ONE"/agent-harbor_*.deb \
      "$PACKAGES_DIR/$VERSION_N_PLUS_ONE"/agent-harbor-ai-tools_*.deb \
      >"$EVIDENCE_DIR/apt-upgrade-fault.stdout.log" \
      2>"$EVIDENCE_DIR/apt-upgrade-fault.stderr.log"
    ;;
  *)
    fail "unsupported DEB AI-tools rollback fault mode: $FAULT_MODE"
    ;;
  esac
  local status=$?
  set -e
  printf '%s\n' "$status" >"$EVIDENCE_DIR/apt-upgrade-fault.status"
  dpkg --audit >"$EVIDENCE_DIR/dpkg-audit-after-failed-upgrade.txt" 2>&1 || true
  record_dpkg_configure_order after-failed-upgrade
  copy_package_logs

  if [ "$status" -eq 0 ] && [ ! -s "$EVIDENCE_DIR/dpkg-audit-after-failed-upgrade.txt" ]; then
    fail "faulted apt upgrade unexpectedly succeeded without incomplete dpkg configuration"
  fi

  case "$FAULT_MODE" in
  before-adoption)
    grep -E 'before-adoption|fault injection|post-installation script|returned an error|dpkg returned an error|Sub-process|not fully installed|half-configured|unpacked but not configured' \
      "$EVIDENCE_DIR/apt-upgrade-fault.stdout.log" \
      "$EVIDENCE_DIR/apt-upgrade-fault.stderr.log" \
      "$EVIDENCE_DIR/dpkg-audit-after-failed-upgrade.txt" \
      >"$EVIDENCE_DIR/apt-upgrade-fault.expected-error-lines.log" ||
      fail "faulted apt upgrade did not expose maintainer-script or dpkg incomplete-configuration evidence"
    ;;
  after-successor-before-publication)
    grep -E 'after successor daemon takeover|after-successor-before-publication|activation fault injection|post-installation script|returned an error|dpkg returned an error|Sub-process|not fully installed|half-configured|unpacked but not configured|daemon rollback succeeded' \
      "$EVIDENCE_DIR/apt-upgrade-fault.stdout.log" \
      "$EVIDENCE_DIR/apt-upgrade-fault.stderr.log" \
      "$EVIDENCE_DIR/dpkg-audit-after-failed-upgrade.txt" \
      >"$EVIDENCE_DIR/apt-upgrade-fault.expected-error-lines.log" ||
      fail "post-takeover faulted apt upgrade did not expose activation rollback failure evidence"
    grep -q 'after successor daemon takeover' "$EVIDENCE_DIR/apt-upgrade-fault.expected-error-lines.log" ||
      fail "post-takeover fault evidence did not mention successor takeover"
    grep -q 'daemon rollback succeeded' "$EVIDENCE_DIR/apt-upgrade-fault.expected-error-lines.log" ||
      fail "post-takeover fault evidence did not mention daemon rollback success"
    ;;
  esac
}

retry_configuration_without_fault() {
  run_logged dpkg-configure-after-fault \
    env \
    AH_NFPM_DAEMON_PID_FILE="$PID_FILE" \
    AH_NFPM_DAEMON_CONTROL_SOCK="$CONTROL_SOCK" \
    dpkg --configure -a
  run_logged apt-repair-after-fault \
    env \
    AH_NFPM_DAEMON_PID_FILE="$PID_FILE" \
    AH_NFPM_DAEMON_CONTROL_SOCK="$CONTROL_SOCK" \
    apt-get install -f -y --no-install-recommends
  dpkg --audit >"$EVIDENCE_DIR/dpkg-audit-after-repair.txt" 2>&1 || true
  [ ! -s "$EVIDENCE_DIR/dpkg-audit-after-repair.txt" ] ||
    fail "dpkg audit still reports incomplete configuration after repair"
  record_dpkg_configure_order after-repair
  copy_package_logs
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
before-adoption | after-successor-before-publication) ;;
*)
  fail "unsupported DEB AI-tools rollback fault mode: $FAULT_MODE"
  ;;
esac

printf 'version_n=%s\nversion_n_plus_one=%s\nfault_mode=%s\n' \
  "$VERSION_N" "$VERSION_N_PLUS_ONE" "$FAULT_MODE" >"$EVIDENCE_DIR/versions.txt"

run_logged apt-update apt-get update -qq
run_logged apt-prereqs apt-get install -y --no-install-recommends jq procps ca-certificates

apt_install_version "$VERSION_N"
record_dpkg_configure_order after-install-n
assert_configure_order_recorded after-install-n
wait_for_json_root "$ACTIVATION_STORE/current.json" "$VERSION_N"
assert_dir "$ACTIVATION_STORE/versions/$VERSION_N"
assert_file "$ACTIVATION_STORE/versions/$VERSION_N/bin/ah"
assert_ai_tools_present "$VERSION_N"
assert_dpkg_configured_version agent-harbor-fs "$VERSION_N"
assert_dpkg_configured_version agent-harbor "$VERSION_N"
assert_dpkg_configured_version agent-harbor-ai-tools "$VERSION_N"
run_logged ah-version-n /usr/bin/ah --version
run_logged codex-direct-n /usr/bin/codex
assert_tool_metadata "$EVIDENCE_DIR/codex-direct-n.stdout.log" "$VERSION_N" codex
copy_evidence_snapshot after-install-n

start_daemon "$VERSION_N"
daemon_pid_before=$(wait_for_daemon_version "$VERSION_N")
wait_for_path "$TASK_MANAGER_SOCK" 30
assert_proc_exe_under_version "$daemon_pid_before" "$VERSION_N" daemon-before-failed-upgrade

start_ai_tool_runner old old-deb-ai-tools-rollback-session "$OLD_SESSION_SOCK" "$OLD_MANIFEST" "$OLD_READY" "$OLD_STOP"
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
assert_live_reference_for_runner "$VERSION_N" old-deb-ai-tools-rollback-session

apt_upgrade_with_fault_expect_failure_or_incomplete_config
copy_evidence_snapshot after-failed-upgrade
assert_configure_order_recorded after-failed-upgrade
wait_for_json_root "$ACTIVATION_STORE/current.json" "$VERSION_N"
case "$FAULT_MODE" in
before-adoption)
  assert_daemon_still_old_after_failed_upgrade
  daemon_pid_after_fault=$daemon_pid_before
  ;;
after-successor-before-publication)
  assert_daemon_rolled_back_after_post_takeover_fault
  daemon_pid_after_fault=$(jq -r '.pid // empty' "$PID_FILE")
  ;;
esac
kill -0 "$old_tool_pid" 2>/dev/null || fail "old codex pid $old_tool_pid died during faulted apt upgrade"
assert_tool_metadata "$OLD_READY" "$VERSION_N" codex
assert_shell_tool_cmdline_under_version "$old_tool_pid" "$VERSION_N" codex old-codex-after-failed-upgrade
kill -0 "$old_runner_pid" 2>/dev/null || fail "old runner pid $old_runner_pid died during faulted apt upgrade"
assert_proc_exe_under_version "$old_runner_pid" "$VERSION_N" old-ai-tool-runner-after-failed-upgrade
assert_live_reference_for_runner "$VERSION_N" old-deb-ai-tools-rollback-session

run_logged codex-direct-after-failed-upgrade /usr/bin/codex
assert_tool_metadata "$EVIDENCE_DIR/codex-direct-after-failed-upgrade.stdout.log" "$VERSION_N" codex

start_ai_tool_runner post-failure post-failure-deb-ai-tools-rollback-session "$POST_FAILURE_SESSION_SOCK" "$POST_FAILURE_MANIFEST" "$POST_FAILURE_READY" "$POST_FAILURE_STOP"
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
assert_live_reference_for_runner "$VERSION_N" post-failure-deb-ai-tools-rollback-session
copy_evidence_snapshot before-repair

retry_configuration_without_fault
assert_configure_order_recorded after-repair
assert_dpkg_configured_version agent-harbor-fs "$VERSION_N_PLUS_ONE"
assert_dpkg_configured_version agent-harbor "$VERSION_N_PLUS_ONE"
assert_dpkg_configured_version agent-harbor-ai-tools "$VERSION_N_PLUS_ONE"
wait_for_json_root "$ACTIVATION_STORE/current.json" "$VERSION_N_PLUS_ONE"
assert_ai_tools_present "$VERSION_N_PLUS_ONE"
daemon_pid_after=$(wait_for_daemon_version "$VERSION_N_PLUS_ONE" "$daemon_pid_after_fault")
[ "$daemon_pid_after" != "$daemon_pid_after_fault" ] || fail "daemon PID did not advance after dpkg configure retry"
assert_proc_exe_under_version "$daemon_pid_after" "$VERSION_N_PLUS_ONE" daemon-after-repair
copy_evidence_snapshot after-repair

kill -0 "$old_tool_pid" 2>/dev/null || fail "old codex pid $old_tool_pid died during repair"
assert_tool_metadata "$OLD_READY" "$VERSION_N" codex
assert_shell_tool_cmdline_under_version "$old_tool_pid" "$VERSION_N" codex old-codex-after-repair
kill -0 "$old_runner_pid" 2>/dev/null || fail "old runner pid $old_runner_pid died during repair"
assert_proc_exe_under_version "$old_runner_pid" "$VERSION_N" old-ai-tool-runner-after-repair
assert_live_reference_for_runner "$VERSION_N" old-deb-ai-tools-rollback-session

kill -0 "$post_failure_tool_pid" 2>/dev/null || fail "post-failure codex pid $post_failure_tool_pid died during repair"
assert_tool_metadata "$POST_FAILURE_READY" "$VERSION_N" codex
assert_shell_tool_cmdline_under_version "$post_failure_tool_pid" "$VERSION_N" codex post-failure-codex-after-repair
kill -0 "$post_failure_runner_pid" 2>/dev/null || fail "post-failure runner pid $post_failure_runner_pid died during repair"
assert_proc_exe_under_version "$post_failure_runner_pid" "$VERSION_N" post-failure-ai-tool-runner-after-repair
assert_live_reference_for_runner "$VERSION_N" post-failure-deb-ai-tools-rollback-session

run_logged codex-direct-after-repair /usr/bin/codex
assert_tool_metadata "$EVIDENCE_DIR/codex-direct-after-repair.stdout.log" "$VERSION_N_PLUS_ONE" codex

start_ai_tool_runner new new-deb-ai-tools-rollback-session "$NEW_SESSION_SOCK" "$NEW_MANIFEST" "$NEW_READY" "$NEW_STOP"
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
assert_live_reference_for_runner "$VERSION_N_PLUS_ONE" new-deb-ai-tools-rollback-session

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

if [ -s "$EVIDENCE_DIR/dpkg-audit-after-failed-upgrade.txt" ]; then
  dpkg_audit_after_fault_has_output=true
else
  dpkg_audit_after_fault_has_output=false
fi

cat >"$EVIDENCE_DIR/assertions.json" <<EOF
{
  "deb_ai_tools_rollback_upgrade_used_apt_for_faulted_attempt": true,
  "deb_ai_tools_rollback_upgrade_used_dpkg_configure_for_repair": true,
  "version_n": "$VERSION_N",
  "version_n_plus_one": "$VERSION_N_PLUS_ONE",
  "fault": "$FAULT_MODE",
  "fault_mode": "$FAULT_MODE",
  "faulted_apt_status": $(cat "$EVIDENCE_DIR/apt-upgrade-fault.status"),
  "dpkg_audit_after_fault_has_output": $dpkg_audit_after_fault_has_output,
  "faulted_upgrade_failed_or_left_configuration_incomplete": true,
  "dpkg_configure_order_recorded": true,
  "ai_tool_payloads_are_deterministic_shell_fixtures": true,
  "current_metadata_stayed_on_n_after_fault": true,
  "daemon_pid_after_fault": $daemon_pid_after_fault,
  "daemon_version_n_after_fault": true,
  "daemon_pid_unchanged_after_fault": $([ "$FAULT_MODE" = before-adoption ] && printf true || printf false),
  "post_takeover_fault_restored_daemon_from_new_n_process": $([ "$FAULT_MODE" = after-successor-before-publication ] && printf true || printf false),
  "post_takeover_fault_logs_reported_takeover_and_rollback_success": $([ "$FAULT_MODE" = after-successor-before-publication ] && printf true || printf false),
  "old_codex_survived_faulted_apt_upgrade": true,
  "old_ai_tool_runner_survived_faulted_apt_upgrade": true,
  "post_failure_direct_codex_payload_root": "$ACTIVATION_STORE/versions/$VERSION_N",
  "post_failure_runner_payload_root": "$ACTIVATION_STORE/versions/$VERSION_N",
  "dpkg_configure_retry_succeeded": true,
  "current_metadata_advanced_to_n_plus_one_after_retry": true,
  "n_plus_one_activation_root_contains_ai_tools": true,
  "daemon_pid_before": $daemon_pid_before,
  "daemon_pid_after": $daemon_pid_after,
  "daemon_handoff_observed_after_retry": true,
  "old_n_ai_tool_runners_survived_retry": true,
  "new_direct_codex_payload_root": "$ACTIVATION_STORE/versions/$VERSION_N_PLUS_ONE",
  "new_runner_payload_root": "$ACTIVATION_STORE/versions/$VERSION_N_PLUS_ONE",
  "cleanup_refused_live_old_ai_tool_runners": true,
  "cleanup_removed_old_after_runners_exit": true
}
EOF

copy_evidence_snapshot final-pass
printf 'DEB AI tools package-manager rollback upgrade assertions passed\n'
