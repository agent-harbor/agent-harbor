#!/usr/bin/env bash
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

set -euo pipefail

PATH="$AH_HM_SWITCH_TEST_TOOLS/bin:/nix/var/nix/profiles/default/bin:$PATH"
export PATH
export NIX_PATH="nixpkgs=$AH_HM_SWITCH_NIXPKGS_PATH"
export NIX_CONFIG="experimental-features = nix-command flakes"

ROOT=/tmp/ah-hm-switch
HOME_DIR="$ROOT/home"
STATE_DIR="$ROOT/state"
RUNTIME_DIR="$ROOT/runtime"
CONFIG_DIR="$ROOT/config"
WORK_DIR="$ROOT/work"
EVIDENCE_DIR=/evidence
ACTIVATION_STORE="$STATE_DIR/agent-harbor/activation-store"
GC_ROOTS_DIR="$STATE_DIR/agent-harbor/nix-gcroots"
AH_HOME_DIR="$STATE_DIR/agent-harbor"
PID_FILE="$AH_HOME_DIR/daemon.pid"
CONTROL_SOCK="$RUNTIME_DIR/agentharbor/daemon.sock"
TASK_MANAGER_SOCK="$RUNTIME_DIR/agentharbor/task-manager.sock"
SESSION_OLD_SOCK="$RUNTIME_DIR/old-runner.session.sock"
SESSION_NEW_SOCK="$RUNTIME_DIR/new-runner.session.sock"
OLD_MANIFEST="$EVIDENCE_DIR/old-runner.manifest.json"
NEW_MANIFEST="$EVIDENCE_DIR/new-runner.manifest.json"
OLD_STOP="$WORK_DIR/old.stop"
NEW_STOP="$WORK_DIR/new.stop"

mkdir -p \
  "$HOME_DIR" \
  "$STATE_DIR/nix/profiles" \
  "$RUNTIME_DIR/agentharbor" \
  "$CONFIG_DIR" \
  "$WORK_DIR" \
  "$EVIDENCE_DIR" \
  "$AH_HOME_DIR"
chmod 700 "$HOME_DIR" "$RUNTIME_DIR" "$AH_HOME_DIR" 2>/dev/null || true

export HOME="$HOME_DIR"
export XDG_STATE_HOME="$STATE_DIR"
export XDG_CONFIG_HOME="$HOME_DIR/.config"
export XDG_DATA_HOME="$HOME_DIR/.local/share"
export XDG_CACHE_HOME="$HOME_DIR/.cache"
export XDG_RUNTIME_DIR="$RUNTIME_DIR"
export AH_HOME="$AH_HOME_DIR"
export AH_ACTIVATION_STORE="$ACTIVATION_STORE"
export AH_NIX_GC_ROOTS_DIR="$GC_ROOTS_DIR"
export AH_NIX_STORE_BIN="$AH_HM_SWITCH_TEST_TOOLS/bin/nix-store"
export USER=ahuser
export LOGNAME=ahuser

fail() {
  printf 'FAIL: %s\n' "$*" >&2
  exit 1
}

write_home_config() {
  local package_root=$1
  local config_path=$2
  cat >"$config_path" <<EOF
{ config, lib, pkgs, ... }:
{
  imports = [ /workspace/nix/home-manager-module.nix ];

  home.username = "ahuser";
  home.homeDirectory = "$HOME_DIR";
  home.stateVersion = "24.05";

  systemd.user.startServices = "suggest";

  programs.agent-harbor = {
    enable = true;
    enableDaemon = true;
    package = $package_root;
    activationStore = "$ACTIVATION_STORE";
    gcRootsDir = "$GC_ROOTS_DIR";
    nixStoreBin = "$AH_HM_SWITCH_TEST_TOOLS/bin/nix-store";
  };
}
EOF
}

run_home_manager_switch() {
  local package_root=$1
  local label=$2
  local config_path="$CONFIG_DIR/home-$label.nix"
  write_home_config "$package_root" "$config_path"
  "$AH_HM_SWITCH_HOME_MANAGER/bin/home-manager" \
    -f "$config_path" \
    --show-trace \
    switch \
    >"$EVIDENCE_DIR/home-manager-$label.stdout.log" \
    2>"$EVIDENCE_DIR/home-manager-$label.stderr.log"
}

wait_for_file() {
  local path=$1
  local timeout=${2:-20}
  local waited=0
  while [ "$waited" -lt "$timeout" ]; do
    [ -e "$path" ] && return 0
    sleep 1
    waited=$((waited + 1))
  done
  fail "timed out waiting for $path"
}

wait_for_pid_file_version() {
  local expected_version=$1
  local old_pid=${2:-}
  local timeout=${3:-30}
  local waited=0
  while [ "$waited" -lt "$timeout" ]; do
    if [ -f "$PID_FILE" ]; then
      local pid version
      pid=$(jq -r '.pid // empty' "$PID_FILE" 2>/dev/null || true)
      version=$(jq -r '.version // empty' "$PID_FILE" 2>/dev/null || true)
      if [ "$version" = "$expected_version" ] && { [ -z "$old_pid" ] || [ "$pid" != "$old_pid" ]; }; then
        kill -0 "$pid" 2>/dev/null || fail "PID file points at non-live daemon $pid"
        printf '%s\n' "$pid"
        return 0
      fi
    fi
    sleep 1
    waited=$((waited + 1))
  done
  cp "$PID_FILE" "$EVIDENCE_DIR/final-daemon.pid.json" 2>/dev/null || true
  fail "timed out waiting for daemon version $expected_version in $PID_FILE"
}

wait_for_manifest_root() {
  local manifest=$1
  local expected_root=$2
  local timeout=${3:-20}
  local waited=0
  while [ "$waited" -lt "$timeout" ]; do
    if [ -f "$manifest" ] && jq -e --arg root "$expected_root" '.payload_root == $root' "$manifest" >/dev/null 2>&1; then
      return 0
    fi
    sleep 1
    waited=$((waited + 1))
  done
  [ -f "$manifest" ] && cp "$manifest" "$EVIDENCE_DIR/failed-$(basename "$manifest")" || true
  fail "manifest $manifest did not record payload root $expected_root"
}

assert_json() {
  local file=$1
  local message=$2
  shift 2
  jq -e "$@" "$file" >/dev/null || fail "$message"
}

assert_live_reference() {
  local kind=$1
  local root=$2
  local gc_root_required=$3
  local filter
  filter='.kind == $kind and .runtime_root.root == $root and .runtime_root.source.immutable_package_root.channel == "nix"'
  if [ "$gc_root_required" = "yes" ]; then
    filter="$filter and (.runtime_root.gc_root | type == \"string\")"
  fi
  jq -e --arg kind "$kind" --arg root "$root" "select($filter)" "$ACTIVATION_STORE"/live-references/*.json >/dev/null ||
    fail "missing live reference kind=$kind root=$root gc_root_required=$gc_root_required"
}

assert_symlink_target() {
  local link=$1
  local expected=$2
  [ -L "$link" ] || fail "expected GC root symlink $link"
  local target
  target=$(readlink "$link")
  [ "$target" = "$expected" ] || fail "GC root $link points at $target, expected $expected"
}

copy_evidence_snapshot() {
  cp "$PID_FILE" "$EVIDENCE_DIR/daemon.pid.json" 2>/dev/null || true
  cp "$ACTIVATION_STORE/current.json" "$EVIDENCE_DIR/current.json" 2>/dev/null || true
  if [ -d "$ACTIVATION_STORE/live-references" ]; then
    mkdir -p "$EVIDENCE_DIR/live-references"
    cp "$ACTIVATION_STORE"/live-references/*.json "$EVIDENCE_DIR/live-references/" 2>/dev/null || true
  fi
  find "$GC_ROOTS_DIR" -maxdepth 1 -type l -print -exec readlink {} \; >"$EVIDENCE_DIR/gcroots.txt" 2>/dev/null || true
}

cleanup() {
  set +e
  touch "$OLD_STOP" "$NEW_STOP"
  [ -n "${old_runner_pid:-}" ] && wait "$old_runner_pid" 2>/dev/null
  [ -n "${new_runner_pid:-}" ] && wait "$new_runner_pid" 2>/dev/null
  if [ -f "$PID_FILE" ]; then
    daemon_pid=$(jq -r '.pid // empty' "$PID_FILE" 2>/dev/null || true)
    [ -n "$daemon_pid" ] && kill "$daemon_pid" 2>/dev/null
  fi
  [ -n "${daemon_n_pid:-}" ] && kill "$daemon_n_pid" 2>/dev/null
  copy_evidence_snapshot
}
trap cleanup EXIT

printf 'version_n=%s\nversion_n_plus_one=%s\n' \
  "$AH_HM_SWITCH_VERSION_N" \
  "$AH_HM_SWITCH_VERSION_N_PLUS_ONE" \
  >"$EVIDENCE_DIR/package-roots.txt"

# Install order: a user who registered the startup service with
# `ah server autostart enable` (or onboarding) before enabling the module has a
# regular unit file and wants link at the paths Home Manager links. The switch
# must take them over (the module sets `force` on both) instead of aborting in
# checkLinkTargets.
cli_unit="$XDG_CONFIG_HOME/systemd/user/agent-harbor-daemon.service"
cli_wants="$XDG_CONFIG_HOME/systemd/user/default.target.wants/agent-harbor-daemon.service"
mkdir -p "$(dirname "$cli_wants")"
printf '[Unit]\nDescription=Agent Harbor per-user daemon\n[Service]\nExecStart=/bin/false\n[Install]\nWantedBy=default.target\n' >"$cli_unit"
ln -sf "$cli_unit" "$cli_wants"

run_home_manager_switch "$AH_HM_SWITCH_VERSION_N" "n"
[ -L "$cli_unit" ] && [ "$(readlink -f "$cli_unit")" != "$cli_unit" ] ||
  fail "Home Manager did not take over the CLI-registered unit at $cli_unit"
assert_json "$ACTIVATION_STORE/current.json" \
  "initial Home Manager switch did not publish version N as current" \
  --arg root "$AH_HM_SWITCH_VERSION_N" '.root == $root and .source.immutable_package_root.channel == "nix"'

daemon_version_n=$(basename "$AH_HM_SWITCH_VERSION_N")
AH_DAEMON_PAYLOAD_VERSION="$daemon_version_n" \
  "$AH_HM_SWITCH_VERSION_N/bin/ah" daemon serve \
  --pid-file "$PID_FILE" \
  --control-sock "$CONTROL_SOCK" \
  --task-manager-sock "$TASK_MANAGER_SOCK" \
  --no-rest \
  --no-acp \
  >"$EVIDENCE_DIR/daemon-n.stdout.log" \
  2>"$EVIDENCE_DIR/daemon-n.stderr.log" &
daemon_n_pid=$!

daemon_pid_before=$(wait_for_pid_file_version "$daemon_version_n")
wait_for_file "$TASK_MANAGER_SOCK" 20
assert_live_reference daemon "$AH_HM_SWITCH_VERSION_N" yes
assert_symlink_target "$GC_ROOTS_DIR/daemon-$(basename "$AH_HM_SWITCH_VERSION_N")" "$AH_HM_SWITCH_VERSION_N"

old_script="printf 'old:pre\n'; while [ ! -f '$OLD_STOP' ]; do printf 'old:tick\n'; sleep 1; done; printf 'old:post\n'"
"$AH_HM_SWITCH_VERSION_N/bin/ah" agent record \
  --headless \
  --passthrough \
  --session-id old-live-session \
  --task-manager-socket "$TASK_MANAGER_SOCK" \
  --session-socket "$SESSION_OLD_SOCK" \
  --runner-manifest "$OLD_MANIFEST" \
  --out-file "$EVIDENCE_DIR/old-runner.ahr" \
  -- \
  "$AH_HM_SWITCH_TEST_TOOLS/bin/bash" -lc "$old_script" \
  >"$EVIDENCE_DIR/old-runner.stdout.log" \
  2>"$EVIDENCE_DIR/old-runner.stderr.log" &
old_runner_pid=$!

wait_for_manifest_root "$OLD_MANIFEST" "$AH_HM_SWITCH_VERSION_N"
old_manifest_pid=$(jq -r '.pid' "$OLD_MANIFEST")
kill -0 "$old_manifest_pid" 2>/dev/null || fail "old runner PID $old_manifest_pid is not live before switch"
assert_live_reference runner "$AH_HM_SWITCH_VERSION_N" yes

run_home_manager_switch "$AH_HM_SWITCH_VERSION_N_PLUS_ONE" "n-plus-one"

daemon_version_n_plus_one=$(basename "$AH_HM_SWITCH_VERSION_N_PLUS_ONE")
daemon_pid_after=$(wait_for_pid_file_version "$daemon_version_n_plus_one" "$daemon_pid_before")
[ "$daemon_pid_after" != "$daemon_pid_before" ] || fail "daemon PID did not advance after activation switch"
kill -0 "$old_manifest_pid" 2>/dev/null || fail "old runner PID $old_manifest_pid died during Home Manager switch"

assert_json "$ACTIVATION_STORE/current.json" \
  "second Home Manager switch did not publish N+1 as current" \
  --arg root "$AH_HM_SWITCH_VERSION_N_PLUS_ONE" '.root == $root and .source.immutable_package_root.channel == "nix"'
assert_live_reference runner "$AH_HM_SWITCH_VERSION_N" yes
assert_live_reference daemon "$AH_HM_SWITCH_VERSION_N_PLUS_ONE" yes
assert_symlink_target "$GC_ROOTS_DIR/daemon-$(basename "$AH_HM_SWITCH_VERSION_N_PLUS_ONE")" "$AH_HM_SWITCH_VERSION_N_PLUS_ONE"

unit="$XDG_CONFIG_HOME/systemd/user/agent-harbor-daemon.service"
grep -q '^X-RestartIfChanged=false$' "$unit" || fail "generated Home Manager user service lacks X-RestartIfChanged=false"
grep -q "^ExecStart=$AH_HM_SWITCH_VERSION_N_PLUS_ONE/bin/ah server start --no-access-point-loop --at-startup$" "$unit" ||
  fail "generated Home Manager user service does not point at N+1 package"

profile_ah="$HOME/.nix-profile/bin/ah"
[ -x "$profile_ah" ] || fail "Home Manager profile did not expose $profile_ah"

new_script="printf 'new:pre\n'; while [ ! -f '$NEW_STOP' ]; do printf 'new:tick\n'; sleep 1; done; printf 'new:post\n'"
"$profile_ah" agent record \
  --headless \
  --passthrough \
  --session-id new-post-switch-session \
  --task-manager-socket "$TASK_MANAGER_SOCK" \
  --session-socket "$SESSION_NEW_SOCK" \
  --runner-manifest "$NEW_MANIFEST" \
  --out-file "$EVIDENCE_DIR/new-runner.ahr" \
  -- \
  "$AH_HM_SWITCH_TEST_TOOLS/bin/bash" -lc "$new_script" \
  >"$EVIDENCE_DIR/new-runner.stdout.log" \
  2>"$EVIDENCE_DIR/new-runner.stderr.log" &
new_runner_pid=$!

wait_for_manifest_root "$NEW_MANIFEST" "$AH_HM_SWITCH_VERSION_N_PLUS_ONE"
new_manifest_pid=$(jq -r '.pid' "$NEW_MANIFEST")
kill -0 "$new_manifest_pid" 2>/dev/null || fail "new runner PID $new_manifest_pid is not live"
assert_live_reference runner "$AH_HM_SWITCH_VERSION_N_PLUS_ONE" yes

cat >"$EVIDENCE_DIR/assertions.json" <<EOF
{
  "old_runner_survived_home_manager_switch": true,
  "old_runner_payload_root": "$AH_HM_SWITCH_VERSION_N",
  "new_runner_payload_root": "$AH_HM_SWITCH_VERSION_N_PLUS_ONE",
  "daemon_pid_before": $daemon_pid_before,
  "daemon_pid_after": $daemon_pid_after,
  "current_root_after_switch": "$AH_HM_SWITCH_VERSION_N_PLUS_ONE",
  "generated_user_service_restart_if_changed_false": true
}
EOF

copy_evidence_snapshot
printf 'Home Manager switch-flow assertions passed\n'
