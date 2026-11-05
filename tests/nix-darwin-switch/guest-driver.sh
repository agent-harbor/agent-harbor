#!/usr/bin/env bash
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

set -euo pipefail

SCRIPT_DIR=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)
REPO_ROOT=$(cd "$SCRIPT_DIR/../.." && pwd)
EVIDENCE_DIR=${AH_NIX_DARWIN_SWITCH_EVIDENCE_DIR:-"$REPO_ROOT/target/test-logs/nix-darwin-switch/guest-$(date -u +%Y%m%dT%H%M%SZ)-$$"}
AH_ATTR=${AH_NIX_DARWIN_SWITCH_AH_ATTR:-ah}
CONFIG_NAME=${AH_NIX_DARWIN_SWITCH_CONFIG_NAME:-ah-darwin-switch-test}
LABEL=${AH_NIX_DARWIN_SWITCH_LAUNCHD_LABEL:-com.agent-harbor.daemon}
SUDO_CMD=${AH_NIX_DARWIN_SWITCH_SUDO:-sudo -n}
export NIX_CONFIG="${NIX_CONFIG:-experimental-features = nix-command flakes}"

mkdir -p "$EVIDENCE_DIR"

fail() {
  printf 'FAIL: %s\n' "$*" >&2
  exit 1
}

need() {
  command -v "$1" >/dev/null 2>&1 || fail "missing required command '$1'"
}

run_logged() {
  local label=$1
  shift
  set +e
  "$@" >"$EVIDENCE_DIR/$label.stdout.log" 2>"$EVIDENCE_DIR/$label.stderr.log"
  local status=$?
  set -e
  if [ "$status" -ne 0 ]; then
    printf '%s failed with exit code %s\n' "$label" "$status" >&2
    printf '%s\n' "--- stderr ($label) ---" >&2
    tail -120 "$EVIDENCE_DIR/$label.stderr.log" >&2 || true
    printf '%s\n' "--- stdout ($label) ---" >&2
    tail -80 "$EVIDENCE_DIR/$label.stdout.log" >&2 || true
    exit "$status"
  fi
}

nix_escape() {
  printf '%s' "$1" | sed \
    -e 's/\\/\\\\/g' \
    -e 's/"/\\"/g'
}

json_escape() {
  jq -Rs .
}

wait_for_file() {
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
  local expected_root=$2
  local timeout=${3:-90}
  local waited=0
  while [ "$waited" -lt "$timeout" ]; do
    if [ -f "$file" ] && jq -e --arg root "$expected_root" \
      '.root == $root and .source.immutable_package_root.channel == "nix"' \
      "$file" >/dev/null 2>&1; then
      return 0
    fi
    sleep 1
    waited=$((waited + 1))
  done
  [ -f "$file" ] && cp "$file" "$EVIDENCE_DIR/failed-$(basename "$file")" || true
  fail "timed out waiting for $file to point at $expected_root"
}

wait_for_daemon_pid() {
  local old_pid=${1:-}
  local timeout=${2:-90}
  local waited=0
  while [ "$waited" -lt "$timeout" ]; do
    if [ -f "$PID_FILE" ]; then
      local pid task_manager_sock
      pid=$(jq -r '.pid // empty' "$PID_FILE" 2>/dev/null || true)
      task_manager_sock=$(jq -r '.task_manager_sock // empty' "$PID_FILE" 2>/dev/null || true)
      if [ -n "$pid" ] && { [ -z "$old_pid" ] || [ "$pid" != "$old_pid" ]; } &&
        kill -0 "$pid" 2>/dev/null &&
        [ -n "$task_manager_sock" ] &&
        [ -S "$task_manager_sock" ]; then
        printf '%s\n' "$pid"
        return 0
      fi
    fi
    sleep 1
    waited=$((waited + 1))
  done
  [ -f "$PID_FILE" ] && cp "$PID_FILE" "$EVIDENCE_DIR/failed-daemon.pid.json" || true
  fail "timed out waiting for live daemon PID in $PID_FILE"
}

wait_for_manifest_root() {
  local manifest=$1
  local expected_root=$2
  local timeout=${3:-90}
  local waited=0
  while [ "$waited" -lt "$timeout" ]; do
    if [ -f "$manifest" ] && jq -e --arg root "$expected_root" \
      '.payload_root == $root and .runtime_root_pin.status == "pinned"' \
      "$manifest" >/dev/null 2>&1; then
      return 0
    fi
    sleep 1
    waited=$((waited + 1))
  done
  [ -f "$manifest" ] && cp "$manifest" "$EVIDENCE_DIR/failed-$(basename "$manifest")" || true
  fail "manifest $manifest did not record pinned payload root $expected_root"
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

assert_live_reference_gc_root_symlink() {
  local kind=$1
  local root=$2
  local link
  link=$(jq -r --arg kind "$kind" --arg root "$root" \
    'select(.kind == $kind and .runtime_root.root == $root) | .runtime_root.gc_root // empty' \
    "$ACTIVATION_STORE"/live-references/*.json | head -n 1)
  [ -n "$link" ] || fail "missing GC root in live reference kind=$kind root=$root"
  assert_symlink_target "$link" "$root"
}

launchctl_domain() {
  local domain
  for domain in "gui/$USER_UID/$LABEL" "user/$USER_UID/$LABEL" "$LABEL"; do
    if launchctl print "$domain" >/dev/null 2>&1; then
      printf '%s\n' "$domain"
      return 0
    fi
  done
  return 1
}

start_launch_agent() {
  local plist=$1
  mkdir -p "$EVIDENCE_DIR/launchctl"
  launchctl print "gui/$USER_UID/$LABEL" >"$EVIDENCE_DIR/launchctl/print-gui-before-kickstart.txt" 2>&1 || true
  launchctl print "user/$USER_UID/$LABEL" >"$EVIDENCE_DIR/launchctl/print-user-before-kickstart.txt" 2>&1 || true
  launchctl kickstart -k "gui/$USER_UID/$LABEL" >"$EVIDENCE_DIR/launchctl/kickstart-gui.log" 2>&1 ||
    launchctl kickstart -k "user/$USER_UID/$LABEL" >"$EVIDENCE_DIR/launchctl/kickstart-user.log" 2>&1 ||
    launchctl bootstrap "gui/$USER_UID" "$plist" >"$EVIDENCE_DIR/launchctl/bootstrap-gui.log" 2>&1 ||
    launchctl bootstrap "user/$USER_UID" "$plist" >"$EVIDENCE_DIR/launchctl/bootstrap-user.log" 2>&1 ||
    true
}

find_launch_agent_plist() {
  local candidate
  for candidate in \
    "$USER_HOME/Library/LaunchAgents/$LABEL.plist" \
    "$HOME/Library/LaunchAgents/$LABEL.plist" \
    "/Library/LaunchAgents/$LABEL.plist" \
    "/var/root/Library/LaunchAgents/$LABEL.plist"; do
    if [ -f "$candidate" ]; then
      printf '%s\n' "$candidate"
      return 0
    fi
  done
  return 1
}

assert_launch_agent_plist_stable() {
  local plist=$1
  cp "$plist" "$EVIDENCE_DIR/launch-agent.plist"
  plutil -p "$plist" >"$EVIDENCE_DIR/launch-agent.plutil.txt" 2>&1 || true
  grep -F '/run/current-system/sw/bin/ah' "$plist" >/dev/null ||
    fail "LaunchAgent plist does not use stable /run/current-system/sw/bin/ah"
  if grep -F "$VERSION_N" "$plist" >/dev/null || grep -F "$VERSION_N_PLUS_ONE" "$plist" >/dev/null; then
    fail "LaunchAgent plist contains a versioned Nix store package path"
  fi
}

copy_evidence_snapshot() {
  [ -n "${PID_FILE:-}" ] && cp "$PID_FILE" "$EVIDENCE_DIR/daemon.pid.json" 2>/dev/null || true
  [ -n "${ACTIVATION_STORE:-}" ] && cp "$ACTIVATION_STORE/current.json" "$EVIDENCE_DIR/current.json" 2>/dev/null || true
  if [ -n "${ACTIVATION_STORE:-}" ] && [ -d "$ACTIVATION_STORE/live-references" ]; then
    mkdir -p "$EVIDENCE_DIR/live-references"
    cp "$ACTIVATION_STORE"/live-references/*.json "$EVIDENCE_DIR/live-references/" 2>/dev/null || true
  fi
  if [ -n "${GC_ROOTS_DIR:-}" ]; then
    find "$GC_ROOTS_DIR" -maxdepth 1 -type l -print -exec readlink {} \; >"$EVIDENCE_DIR/gcroots.txt" 2>/dev/null || true
  fi
  if [ -n "${USER_UID:-}" ] && command -v launchctl >/dev/null 2>&1 && domain=$(launchctl_domain); then
    launchctl print "$domain" >"$EVIDENCE_DIR/launchctl-state.txt" 2>&1 || true
    printf '%s\n' "$domain" >"$EVIDENCE_DIR/launchctl-domain.txt"
  fi
  if command -v log >/dev/null 2>&1; then
    log show --last 15m --style syslog \
      --predicate "process == \"launchd\" OR eventMessage CONTAINS \"$LABEL\" OR eventMessage CONTAINS \"Agent Harbor\"" \
      >"$EVIDENCE_DIR/launchd.log" 2>&1 || true
  fi
  if [ -n "${LOG_DIR:-}" ] && [ -d "$LOG_DIR" ]; then
    mkdir -p "$EVIDENCE_DIR/daemon-launchagent-logs"
    cp "$LOG_DIR"/*.log "$EVIDENCE_DIR/daemon-launchagent-logs/" 2>/dev/null || true
  fi
}

cleanup() {
  set +eu
  [ -n "${OLD_STOP:-}" ] && touch "$OLD_STOP"
  [ -n "${NEW_STOP:-}" ] && touch "$NEW_STOP"
  [ -n "${old_runner_launcher_pid:-}" ] && wait "$old_runner_launcher_pid" 2>/dev/null
  [ -n "${new_runner_launcher_pid:-}" ] && wait "$new_runner_launcher_pid" 2>/dev/null
  copy_evidence_snapshot
  if [ -n "${USER_UID:-}" ] && command -v launchctl >/dev/null 2>&1; then
    launchctl bootout "gui/$USER_UID/$LABEL" >/dev/null 2>&1 || true
    launchctl bootout "user/$USER_UID/$LABEL" >/dev/null 2>&1 || true
  fi
  if [ -f "${PID_FILE:-}" ]; then
    daemon_pid=$(jq -r '.pid // empty' "$PID_FILE" 2>/dev/null || true)
    [ -n "$daemon_pid" ] && kill "$daemon_pid" 2>/dev/null || true
  fi
}
trap cleanup EXIT

[ "$(uname -s)" = "Darwin" ] || fail "nix-darwin switch proof must run on macOS; use AH_NIX_DARWIN_SWITCH_HOST to target a prepared macOS guest"
[ "$(id -u)" != "0" ] || fail "run this driver as the managed macOS user, not root; darwin-rebuild itself is invoked through sudo"

need nix
need nix-build
need launchctl
need plutil

USER_NAME=${AH_NIX_DARWIN_SWITCH_USER_NAME:-$(id -un)}
USER_UID=$(id -u "$USER_NAME")
USER_HOME=${AH_NIX_DARWIN_SWITCH_USER_HOME:-$(dscl . -read "/Users/$USER_NAME" NFSHomeDirectory 2>/dev/null | awk '{print $2}')}
USER_HOME=${USER_HOME:-$HOME}
WORK_DIR=${AH_NIX_DARWIN_SWITCH_WORK_DIR:-"$(mktemp -d "${TMPDIR:-/tmp}/ah-nix-darwin-switch.XXXXXX")"}
CONFIG_DIR="$WORK_DIR/darwin-config"
APP_SUPPORT_DIR="$USER_HOME/Library/Application Support/Agent Harbor Switch Proof"
ACTIVATION_STORE="$APP_SUPPORT_DIR/activation-store"
GC_ROOTS_DIR="$APP_SUPPORT_DIR/nix-gcroots"
PID_FILE="$APP_SUPPORT_DIR/daemon.pid"
LOG_DIR="$USER_HOME/Library/Logs/Agent Harbor Switch Proof"
OLD_MANIFEST="$EVIDENCE_DIR/old-runner.manifest.json"
NEW_MANIFEST="$EVIDENCE_DIR/new-runner.manifest.json"
OLD_STOP="$WORK_DIR/old.stop"
NEW_STOP="$WORK_DIR/new.stop"
SESSION_OLD_SOCK="$WORK_DIR/old-runner.session.sock"
SESSION_NEW_SOCK="$WORK_DIR/new-runner.session.sock"

mkdir -p "$CONFIG_DIR" "$APP_SUPPORT_DIR" "$LOG_DIR" "$WORK_DIR" "$EVIDENCE_DIR/launchctl"

run_logged detect-system nix eval --impure --raw --expr builtins.currentSystem
SYSTEM=$(tail -n 1 "$EVIDENCE_DIR/detect-system.stdout.log")

run_logged build-real-ah \
  nix build "$REPO_ROOT#$AH_ATTR" --no-link --print-out-paths
REAL_AH_PACKAGE=$(tail -n 1 "$EVIDENCE_DIR/build-real-ah.stdout.log")
[ -x "$REAL_AH_PACKAGE/bin/ah" ] || fail "built package $REAL_AH_PACKAGE does not expose bin/ah"

run_logged build-test-tools \
  nix-build "$SCRIPT_DIR/packages.nix" --arg repo "$REPO_ROOT" --arg ahPackage "$REAL_AH_PACKAGE" -A testTools --no-out-link
TEST_TOOLS=$(tail -n 1 "$EVIDENCE_DIR/build-test-tools.stdout.log")
PATH="$TEST_TOOLS/bin:$PATH"
export PATH

need jq
need darwin-rebuild
need readlink

run_logged build-version-n \
  nix-build "$SCRIPT_DIR/packages.nix" --arg repo "$REPO_ROOT" --arg ahPackage "$REAL_AH_PACKAGE" -A versionN --no-out-link
VERSION_N=$(tail -n 1 "$EVIDENCE_DIR/build-version-n.stdout.log")

run_logged build-version-n-plus-one \
  nix-build "$SCRIPT_DIR/packages.nix" --arg repo "$REPO_ROOT" --arg ahPackage "$REAL_AH_PACKAGE" -A versionNPlusOne --no-out-link
VERSION_N_PLUS_ONE=$(tail -n 1 "$EVIDENCE_DIR/build-version-n-plus-one.stdout.log")

cat >"$EVIDENCE_DIR/package-roots.txt" <<EOF
real_ah_package=$REAL_AH_PACKAGE
version_n=$VERSION_N
version_n_plus_one=$VERSION_N_PLUS_ONE
test_tools=$TEST_TOOLS
EOF

write_darwin_flake() {
  local package_root=$1
  local package_attr=$2
  local real_ah_package_nix repo_root_nix user_name_nix user_home_nix activation_store_nix gc_roots_nix pid_file_nix log_dir_nix
  printf 'expected_package_root=%s\n' "$package_root" >"$EVIDENCE_DIR/darwin-config-$package_attr.expected-root"
  real_ah_package_nix=$(nix_escape "$REAL_AH_PACKAGE")
  repo_root_nix=$(nix_escape "$REPO_ROOT")
  user_name_nix=$(nix_escape "$USER_NAME")
  user_home_nix=$(nix_escape "$USER_HOME")
  activation_store_nix=$(nix_escape "$ACTIVATION_STORE")
  gc_roots_nix=$(nix_escape "$GC_ROOTS_DIR")
  pid_file_nix=$(nix_escape "$PID_FILE")
  log_dir_nix=$(nix_escape "$LOG_DIR")
  cat >"$CONFIG_DIR/flake.nix" <<EOF
{
  inputs.agent-harbor.url = "path:$repo_root_nix";
  inputs.nixpkgs.follows = "agent-harbor/nixpkgs";
  inputs.nix-darwin.follows = "agent-harbor/nixos-modules/nix-darwin";

  outputs = { self, agent-harbor, nixpkgs, nix-darwin }:
  let
    system = "$SYSTEM";
    switchPackages = import (agent-harbor.outPath + "/tests/nix-darwin-switch/packages.nix") {
      inherit system;
      pkgs = nixpkgs.legacyPackages.\${system};
      ahPackage = $real_ah_package_nix;
    };
  in
  {
    darwinConfigurations.$CONFIG_NAME = nix-darwin.lib.darwinSystem {
      inherit system;
      modules = [
        agent-harbor.darwinModules.agent-harbor
        ({ pkgs, ... }: {
          nix.enable = false;
          system.primaryUser = "$user_name_nix";
          system.stateVersion = 6;
          users.users."$user_name_nix".home = "$user_home_nix";

          services.agent-harbor = {
            enable = true;
            user = "$user_name_nix";
            userHome = "$user_home_nix";
            package = switchPackages.$package_attr;
            activationStore = "$activation_store_nix";
            gcRootsDir = "$gc_roots_nix";
            pidFile = "$pid_file_nix";
            logDir = "$log_dir_nix";
            nixStoreBin = "\${pkgs.nix}/bin/nix-store";
            launchAgentAh = "/run/current-system/sw/bin/ah";
          };
        })
      ];
    };
  };
}
EOF
}

run_darwin_switch() {
  local label=$1
  local package_root=$2
  local package_attr=$3
  write_darwin_flake "$package_root" "$package_attr"
  cp "$CONFIG_DIR/flake.nix" "$EVIDENCE_DIR/darwin-config-$label.flake.nix"
  run_logged "darwin-rebuild-$label" \
    $SUDO_CMD darwin-rebuild switch --flake "$CONFIG_DIR#$CONFIG_NAME" --show-trace
}

ah_env() {
  env \
    HOME="$USER_HOME" \
    USER="$USER_NAME" \
    LOGNAME="$USER_NAME" \
    AH_ACTIVATION_STORE="$ACTIVATION_STORE" \
    AH_NIX_GC_ROOTS_DIR="$GC_ROOTS_DIR" \
    AH_NIX_STORE_BIN="$TEST_TOOLS/bin/nix-store" \
    "$@"
}

# The LaunchAgent is the per-user startup service: it starts a daemon only
# when the user's run-at-startup setting is on (Packaging.md "Installed
# Services vs. Activated Modes"), so turn it on before the first switch loads
# the job, the way onboarding records it, as a boolean.
user_config_dir="$USER_HOME/Library/Application Support/agent-harbor"
mkdir -p "$user_config_dir"
printf '[daemon]\nautostart = true\n' >"$user_config_dir/config.toml"
chown -R "$USER_NAME" "$user_config_dir" 2>/dev/null || true

run_darwin_switch "n" "$VERSION_N" "versionN"
wait_for_json_root "$ACTIVATION_STORE/current.json" "$VERSION_N"
plist=$(find_launch_agent_plist) || fail "missing LaunchAgent plist for $LABEL after version N switch"
assert_launch_agent_plist_stable "$plist"
start_launch_agent "$plist"
daemon_pid_before=$(wait_for_daemon_pid)
task_manager_sock=$(jq -r '.task_manager_sock' "$PID_FILE")
assert_live_reference daemon "$VERSION_N" yes
assert_symlink_target "$GC_ROOTS_DIR/daemon-$(basename "$VERSION_N")" "$VERSION_N"
copy_evidence_snapshot

old_script="printf 'old:pre\n'; while [ ! -f '$OLD_STOP' ]; do printf 'old:tick\n'; sleep 1; done; printf 'old:post\n'"
ah_env "$VERSION_N/bin/ah" agent record \
  --headless \
  --passthrough \
  --session-id old-live-session \
  --task-manager-socket "$task_manager_sock" \
  --session-socket "$SESSION_OLD_SOCK" \
  --runner-manifest "$OLD_MANIFEST" \
  --out-file "$EVIDENCE_DIR/old-runner.ahr" \
  -- \
  "$TEST_TOOLS/bin/bash" -lc "$old_script" \
  >"$EVIDENCE_DIR/old-runner.stdout.log" \
  2>"$EVIDENCE_DIR/old-runner.stderr.log" &
old_runner_launcher_pid=$!

wait_for_manifest_root "$OLD_MANIFEST" "$VERSION_N"
old_manifest_pid=$(jq -r '.pid' "$OLD_MANIFEST")
kill -0 "$old_manifest_pid" 2>/dev/null || fail "old runner PID $old_manifest_pid is not live before switch"
assert_live_reference runner "$VERSION_N" yes
assert_live_reference_gc_root_symlink runner "$VERSION_N"

run_darwin_switch "n-plus-one" "$VERSION_N_PLUS_ONE" "versionNPlusOne"
wait_for_json_root "$ACTIVATION_STORE/current.json" "$VERSION_N_PLUS_ONE"
daemon_pid_after=$(wait_for_daemon_pid "$daemon_pid_before")
[ "$daemon_pid_after" != "$daemon_pid_before" ] || fail "daemon PID did not advance after Darwin switch"
kill -0 "$old_manifest_pid" 2>/dev/null || fail "old runner PID $old_manifest_pid died during Darwin switch"

plist=$(find_launch_agent_plist) || fail "missing LaunchAgent plist for $LABEL after N+1 switch"
assert_launch_agent_plist_stable "$plist"
assert_live_reference runner "$VERSION_N" yes
assert_live_reference daemon "$VERSION_N_PLUS_ONE" yes
assert_symlink_target "$GC_ROOTS_DIR/daemon-$(basename "$VERSION_N_PLUS_ONE")" "$VERSION_N_PLUS_ONE"

profile_ah=/run/current-system/sw/bin/ah
[ -x "$profile_ah" ] || fail "Darwin current-system profile did not expose $profile_ah"
readlink -f "$profile_ah" >"$EVIDENCE_DIR/current-system-ah-realpath.txt"
grep -Fxq "$VERSION_N_PLUS_ONE/bin/ah" "$EVIDENCE_DIR/current-system-ah-realpath.txt" ||
  fail "current-system ah does not resolve to N+1 package"

task_manager_sock=$(jq -r '.task_manager_sock' "$PID_FILE")
new_script="printf 'new:pre\n'; while [ ! -f '$NEW_STOP' ]; do printf 'new:tick\n'; sleep 1; done; printf 'new:post\n'"
ah_env "$profile_ah" agent record \
  --headless \
  --passthrough \
  --session-id new-post-switch-session \
  --task-manager-socket "$task_manager_sock" \
  --session-socket "$SESSION_NEW_SOCK" \
  --runner-manifest "$NEW_MANIFEST" \
  --out-file "$EVIDENCE_DIR/new-runner.ahr" \
  -- \
  "$TEST_TOOLS/bin/bash" -lc "$new_script" \
  >"$EVIDENCE_DIR/new-runner.stdout.log" \
  2>"$EVIDENCE_DIR/new-runner.stderr.log" &
new_runner_launcher_pid=$!

wait_for_manifest_root "$NEW_MANIFEST" "$VERSION_N_PLUS_ONE"
new_manifest_pid=$(jq -r '.pid' "$NEW_MANIFEST")
kill -0 "$new_manifest_pid" 2>/dev/null || fail "new runner PID $new_manifest_pid is not live"
assert_live_reference runner "$VERSION_N_PLUS_ONE" yes
assert_live_reference_gc_root_symlink runner "$VERSION_N_PLUS_ONE"

domain=$(launchctl_domain || true)
cat >"$EVIDENCE_DIR/assertions.json" <<EOF
{
  "darwin_rebuild_switch_command": "darwin-rebuild switch",
  "old_runner_survived_darwin_switch": true,
  "old_runner_payload_root": $(printf '%s' "$VERSION_N" | json_escape),
  "new_runner_payload_root": $(printf '%s' "$VERSION_N_PLUS_ONE" | json_escape),
  "daemon_pid_before": $daemon_pid_before,
  "daemon_pid_after": $daemon_pid_after,
  "launch_agent_label": $(printf '%s' "$LABEL" | json_escape),
  "launchctl_domain": $(printf '%s' "$domain" | json_escape),
  "launch_agent_uses_stable_program_arguments": true,
  "current_system_ah_resolves_to_n_plus_one": true,
  "current_root_after_switch": $(printf '%s' "$VERSION_N_PLUS_ONE" | json_escape)
}
EOF

copy_evidence_snapshot
printf 'nix_darwin_rebuild_switch_preserves_live_sessions passed\n'
