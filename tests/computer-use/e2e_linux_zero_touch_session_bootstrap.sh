#!/usr/bin/env bash
# Copyright 2025 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# e2e_linux_zero_touch_session_bootstrap
# ---------------------------------------
# Black-box integration test for the production Linux desktop lifecycle. The
# CLI must create the private D-Bus and Wayland substrate, launch a real GTK
# fixture into it, expose that fixture through the managed AT-SPI WebDriver,
# and remove every owned process and socket when the session is killed.
#
# Substrate-aware (support/linux_desktop_lib.sh). The documented contract is
# asserted on whichever substrate `ah desktop` selects: `session new` / `info`
# / `show` describe a ready isolated session with its display and
# accessibility handles, the live session's doctor reports tree.read
# available, `launch` starts the fixture into the session, the tree carries
# the fixture's contract in Agent Harbor's role vocabulary, the pointer and
# semantic input change the fixture's state, and `session kill` leaves no
# process, runtime directory or registry entry behind.
#
# * GuiAssert (the Linux default): GuiAssert runs the desktop
#   (GUIASSERT_SESSION_BACKEND, set by the suite recipe, picks linux-sway or
#   linux-xvfb), with a private session registry and GuiAssert state
#   directory; the session is read back through GuiAssert itself; `tree`
#   without --app is the focused application (GuiAssert-Substrate.md, the
#   `tree` row); pointer coordinates come from the tree's bounds, since the
#   window layout is the session's.
# * Native (AH_DESKTOP_SUBSTRATE=native) additionally asserts what only the
#   native implementation produces, and keeps it native-only: the bundled
#   sway config and IPC socket, the AT-SPI WebDriver endpoint, the "desktop
#   frame" tree root, `launch_method == "swaymsg"`, the `wlrctl` provider and
#   injection point, the fixed 1920x1080 coordinates, and the lifecycle
#   host's process group.

set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd "$SCRIPT_DIR/../.." && pwd)"
# shellcheck source=support/linux_desktop_lib.sh
source "$SCRIPT_DIR/support/linux_desktop_lib.sh"

# This target is part of the Linux substrate suite. Other hosts exercise their
# own platform-specific session creation tests.
if [[ "$(uname -s)" != "Linux" ]]; then
  echo "SKIP: This test only runs on Linux"
  exit 0
fi

POINTER_ROUNDTRIP=${AH_COMPUTER_USE_POINTER_ROUNDTRIP:-0}
if [[ "$POINTER_ROUNDTRIP" == "1" ]]; then
  LOG_ROOT="$REPO_ROOT/target/test-logs/computer-use-pointer-roundtrip"
  SUCCESS_MESSAGE="Managed session pointer and semantic input roundtrip succeeded"
else
  LOG_ROOT="$REPO_ROOT/target/test-logs/computer-use-zero-touch"
  SUCCESS_MESSAGE="Zero-touch production desktop session bootstrap and cleanup succeeded"
fi
mkdir -p "$LOG_ROOT"
RUN_DIR=$(mktemp -d "$LOG_ROOT/run-XXXXXXXXXX")
RUN_ID=${RUN_DIR##*/}
LOG_FILE="$RUN_DIR/full.log"
METADATA_DIR="$RUN_DIR/session-metadata"
TEST_TMPDIR="$RUN_DIR/tmp"
mkdir -p "$METADATA_DIR" "$TEST_TMPDIR"
chmod 700 "$RUN_DIR" "$METADATA_DIR" "$TEST_TMPDIR"
: >"$LOG_FILE"

# Keep the normal test output small while retaining complete diagnostics.
exec 3>&1 4>&2
exec >>"$LOG_FILE" 2>&1

AH=""
SESSION_ID=""
SESSION_ID_VALIDATED=0
SESSION_HOST_PID=""
SESSION_HOST_START_TIME=""
SESSION_RUNTIME_DIR=""
SESSION_RUNTIME_OWNED=0
FIXTURE_PID=""
FIXTURE_START_TIME=""
ARTIFACTS_DIR=""
ARTIFACTS_DIR_OWNED=0
TEST_SUCCEEDED=0
FAILURE_MESSAGE="test exited before reporting success"

fail() {
  FAILURE_MESSAGE="$1"
  printf 'FAIL: %s\n' "$FAILURE_MESSAGE"
  exit 1
}

need() {
  command -v "$1" >/dev/null 2>&1 || fail "missing required Nix-managed command: $1"
}

wait_for_tree_match() {
  local output=$1
  local filter=$2

  for _ in $(seq 1 40); do
    "$AH" desktop tree --json --session "$SESSION_ID" >"$output" || return 1
    if jq -e "$filter" "$output" >/dev/null; then
      cat "$output"
      return 0
    fi
    sleep 0.05
  done
  cat "$output"
  return 1
}

process_group_members() {
  local pgid=$1
  ps -eo pid=,ppid=,pgid=,stat=,comm=,args= | awk -v pgid="$pgid" '$3 == pgid'
}

process_parent_pid() {
  local pid=$1
  local stat
  local fields
  local parent
  [[ -r "/proc/$pid/stat" ]] || return 1
  stat=$(<"/proc/$pid/stat") || return 1
  # The command name is parenthesized and may contain spaces. Fields after its
  # final `)` begin with state and parent PID.
  fields=${stat##*) }
  read -r _ parent _ <<<"$fields" || return 1
  [[ "$parent" =~ ^[0-9]+$ ]] || return 1
  printf '%s\n' "$parent"
}

process_start_time() {
  local pid=$1
  local stat
  local fields
  local -a values
  [[ -r "/proc/$pid/stat" ]] || return 1
  stat=$(<"/proc/$pid/stat") || return 1
  fields=${stat##*) }
  read -r -a values <<<"$fields" || return 1
  # /proc/<pid>/stat field 22 is index 19 after removing pid and comm.
  [[ "${values[19]:-}" =~ ^[0-9]+$ ]] || return 1
  printf '%s\n' "${values[19]}"
}

process_identity_is_live() {
  local pid=$1
  local expected_start_time=$2
  local actual_start_time
  actual_start_time=$(process_start_time "$pid") || return 1
  [[ "$actual_start_time" == "$expected_start_time" ]]
}

process_is_descendant_of() {
  local current=$1
  local ancestor=$2
  local parent
  local hops=0

  while ((current > 1 && hops < 1024)); do
    parent=$(process_parent_pid "$current") || return 1
    [[ "$parent" == "$ancestor" ]] && return 0
    [[ "$parent" == "$current" ]] && return 1
    current=$parent
    ((hops += 1))
  done
  return 1
}

wait_for_cleanup() {
  local pgid=$1
  local runtime_dir=$2
  local metadata_file=$3

  for _ in $(seq 1 100); do
    if [[ -z "$(process_group_members "$pgid")" && ! -e "$runtime_dir" && ! -e "$metadata_file" ]]; then
      return 0
    fi
    sleep 0.05
  done
  return 1
}

collect_process_logs() {
  local child_log_dir="$RUN_DIR/child-logs"
  local source
  mkdir -p "$child_log_dir"

  shopt -s nullglob
  for source in \
    "$TEST_TMPDIR/ah-desktop-lifecycle-logs/${SESSION_ID}.log" \
    "$TEST_TMPDIR/ah-desktop-lifecycle-logs/ah-cu-${SESSION_HOST_PID}-"*.log; do
    [[ -f "$source" ]] || continue
    cp "$source" "$child_log_dir/$(basename "$source")"
    printf '\n===== child log: %s =====\n' "$source"
    cat "$source"
  done
  if ((ARTIFACTS_DIR_OWNED != 0)) && [[ -f "$ARTIFACTS_DIR/webdriver.log" ]]; then
    source="$ARTIFACTS_DIR/webdriver.log"
    cp "$source" "$child_log_dir/$(basename "$source")"
    printf '\n===== child log: %s =====\n' "$source"
    cat "$source"
  fi
  shopt -u nullglob
}

cleanup() {
  local original_status=$?
  local cleanup_failed=0
  local owned_ids=""
  local id
  local -a sessions_to_kill=()

  trap - EXIT INT TERM
  set +e
  printf '\n==> Cleaning up production desktop session\n'

  # If session creation succeeded but stdout parsing did not, recover only
  # sessions owned by this test process. Never use `session kill --all` here.
  if [[ -n "$AH" && -x "$AH" ]]; then
    owned_ids=$("$AH" desktop session list --json 2>/dev/null | jq -r --argjson owner "$$" \
      '.sessions[] | select(.owner_pid == $owner) | .id' 2>/dev/null)
  fi
  mapfile -t sessions_to_kill < <({
    ((SESSION_ID_VALIDATED != 0)) && printf '%s\n' "$SESSION_ID"
    [[ -n "$owned_ids" ]] && printf '%s\n' "$owned_ids"
  } | awk 'NF && !seen[$0]++')
  for id in "${sessions_to_kill[@]}"; do
    printf 'killing test-owned desktop session %s\n' "$id"
    "$AH" desktop session kill "$id" || cleanup_failed=1
  done

  if ((SESSION_ID_VALIDATED != 0)); then
    local post_kill_sessions
    post_kill_sessions=$("$AH" desktop session list --json 2>&1) || cleanup_failed=1
    printf '%s\n' "$post_kill_sessions"
    if jq -e --arg id "$SESSION_ID" 'any(.sessions[]?; .id == $id)' \
      <<<"$post_kill_sessions" >/dev/null 2>&1; then
      printf 'desktop registry retained killed session %s\n' "$SESSION_ID"
      cleanup_failed=1
    fi
    if "$AH" desktop session info "$SESSION_ID" --json >/dev/null 2>&1; then
      printf 'desktop session info still resolved killed session %s\n' "$SESSION_ID"
      cleanup_failed=1
    fi
  fi

  if cu_guiassert && ((SESSION_ID_VALIDATED != 0)); then
    # GuiAssert's own reading: the desktop is gone (session-info exit 3), and
    # so are the lifecycle host and the session's runtime directory.
    local ga_status=0
    cu_ga session-info "$SESSION_ID" >/dev/null 2>&1 || ga_status=$?
    if ((ga_status != 3)); then
      printf 'GuiAssert still finds killed session %s (session-info exit %s)\n' "$SESSION_ID" "$ga_status"
      cu_ga session-stop "$SESSION_ID" --force >/dev/null 2>&1
      cleanup_failed=1
    fi
    for _ in $(seq 1 100); do
      if ! process_identity_is_live "$SESSION_HOST_PID" "$SESSION_HOST_START_TIME" &&
        [[ -z "$SESSION_RUNTIME_DIR" || ! -e "$SESSION_RUNTIME_DIR" ]]; then
        break
      fi
      sleep 0.05
    done
    if process_identity_is_live "$SESSION_HOST_PID" "$SESSION_HOST_START_TIME"; then
      printf 'lifecycle host %s survived session kill\n' "$SESSION_HOST_PID"
      cleanup_failed=1
    fi
    if [[ -n "$SESSION_RUNTIME_DIR" && -e "$SESSION_RUNTIME_DIR" ]]; then
      printf 'the GuiAssert session runtime directory survived session kill\n'
      cleanup_failed=1
    fi
  fi

  if ((SESSION_RUNTIME_OWNED != 0)); then
    if ! wait_for_cleanup \
      "$SESSION_HOST_PID" \
      "$SESSION_RUNTIME_DIR" \
      "$METADATA_DIR/${SESSION_ID}.json"; then
      printf 'production cleanup left resources behind:\n'
      process_group_members "$SESSION_HOST_PID"
      find "$SESSION_RUNTIME_DIR" -maxdepth 2 -printf '%y %p\n' 2>/dev/null
      cleanup_failed=1

      # The test must not leak resources even while reporting a product
      # cleanup regression. This process group was created by this test.
      kill -TERM -- "-$SESSION_HOST_PID" 2>/dev/null
      sleep 0.2
      kill -KILL -- "-$SESSION_HOST_PID" 2>/dev/null
      rm -rf -- "$SESSION_RUNTIME_DIR"
      ((SESSION_ID_VALIDATED != 0)) && rm -f -- "$METADATA_DIR/${SESSION_ID}.json"
    fi
  fi

  collect_process_logs

  if ((ARTIFACTS_DIR_OWNED != 0)) && [[ -e "$ARTIFACTS_DIR" ]]; then
    rm -rf -- "$ARTIFACTS_DIR" || cleanup_failed=1
  fi

  if [[ -n "$FIXTURE_START_TIME" ]] &&
    process_identity_is_live "$FIXTURE_PID" "$FIXTURE_START_TIME"; then
    printf 'fixture process %s survived session cleanup\n' "$FIXTURE_PID"
    kill -KILL "$FIXTURE_PID" 2>/dev/null
    cleanup_failed=1
  fi
  if [[ -n "$SESSION_HOST_PID" && -n "$(process_group_members "$SESSION_HOST_PID")" ]]; then
    printf 'desktop process group %s survived forced cleanup\n' "$SESSION_HOST_PID"
    process_group_members "$SESSION_HOST_PID"
    cleanup_failed=1
  fi

  if ((cleanup_failed != 0)); then
    original_status=1
    FAILURE_MESSAGE="production desktop session cleanup leaked owned resources"
  fi
  if ((TEST_SUCCEEDED == 0 && original_status == 0)); then
    original_status=1
  fi

  local log_size
  log_size=$(wc -c <"$LOG_FILE" | tr -d ' ')
  if ((original_status == 0)); then
    printf 'PASS: %s\n' "$SUCCESS_MESSAGE" >&3
    printf 'log: %s (%s bytes)\n' "$LOG_FILE" "$log_size" >&3
  else
    printf 'e2e_linux_zero_touch_session_bootstrap failed\n' >&4
    printf 'error: %s\n' "$FAILURE_MESSAGE" >&4
    printf 'log: %s (%s bytes)\n' "$LOG_FILE" "$log_size" >&4
  fi
  exit "$original_status"
}

on_signal() {
  FAILURE_MESSAGE="test interrupted by $1"
  exit "$2"
}

trap cleanup EXIT
trap 'on_signal INT 130' INT
trap 'on_signal TERM 143' TERM

printf 'run_id=%s\n' "$RUN_ID"
printf 'repo_root=%s\n' "$REPO_ROOT"
printf 'metadata_dir=%s\n' "$METADATA_DIR"
printf 'tmpdir=%s\n' "$TEST_TMPDIR"

for command in awk cargo cmp curl find jq ps python3 realpath rg stat; do
  need "$command"
done

printf '\n==> Building the production ah CLI\n'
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

cu_detect_substrate || fail "could not determine the selected desktop substrate"
if cu_native; then
  # Native-only tools: the native session's compositor, WebDriver and
  # pointer provider.
  for command in selenium-webdriver-at-spi-run sway swaymsg; do
    need "$command"
  done
  if [[ "$POINTER_ROUNDTRIP" == "1" ]]; then
    need wlrctl
  fi
else
  # GuiAssert keeps its own session records; this test's are private, as
  # are its Agent Harbor registry entries.
  export AH_AUTOMATION_SESSIONS_DIR="$RUN_DIR/ah-sessions"
  export AH_GUIASSERT_STATE_DIR="$RUN_DIR/guiassert-state"
  mkdir -p "$AH_AUTOMATION_SESSIONS_DIR" "$AH_GUIASSERT_STATE_DIR"
  chmod 700 "$AH_AUTOMATION_SESSIONS_DIR" "$AH_GUIASSERT_STATE_DIR"
fi

# Isolate persisted desktop metadata while continuing to use the real global
# session registry (native) and process lifecycle implementation.
export AH_DESKTOP_SESSION_METADATA_DIR="$METADATA_DIR"
export TMPDIR="$TEST_TMPDIR"
unset AH_DESKTOP_SESSION
unset AH_DESKTOP_SESSION_BACKEND
unset AH_DESKTOP_REUSE_HOST_DISPLAY
unset AH_DESKTOP_REUSE_HOST_DBUS
unset WAYLAND_DISPLAY DISPLAY DBUS_SESSION_BUS_ADDRESS AT_SPI_BUS_ADDRESS
unset GTK_A11Y NO_AT_BRIDGE

if [[ -n "${XDG_RUNTIME_DIR:-}" && -d "$XDG_RUNTIME_DIR" ]]; then
  EXPECTED_RUNTIME_BASE=$(realpath -e -- "$XDG_RUNTIME_DIR")
else
  EXPECTED_RUNTIME_BASE="/run/user/$(id -u)"
fi
[[ -d "$EXPECTED_RUNTIME_BASE" ]] ||
  fail "no XDG runtime base is available for the managed compositor"

CREATE_JSON="$RUN_DIR/session-create.json"
INFO_JSON="$RUN_DIR/session-info.json"
METADATA_JSON="$RUN_DIR/session-show.json"
OUTPUTS_JSON="$RUN_DIR/sway-outputs.json"
STATUS_JSON="$RUN_DIR/webdriver-status.json"
DOCTOR_JSON="$RUN_DIR/doctor-managed-session.json"
LAUNCH_JSON="$RUN_DIR/launch.json"
TREE_JSON="$RUN_DIR/tree.json"
SCREENSHOT_JSON="$RUN_DIR/screenshot-before-input.json"
SCREENSHOT_PNG="$RUN_DIR/screenshot-before-input.png"
CLICK_JSON="$RUN_DIR/click.json"
TREE_AFTER_CLICK_JSON="$RUN_DIR/tree-after-click.json"
SCROLL_JSON="$RUN_DIR/scroll.json"
TREE_AFTER_SCROLL_JSON="$RUN_DIR/tree-after-scroll.json"
DRAG_JSON="$RUN_DIR/drag.json"
TREE_AFTER_DRAG_JSON="$RUN_DIR/tree-after-drag.json"
ACTION_JSON="$RUN_DIR/action-click.json"
TREE_AFTER_ACTION_JSON="$RUN_DIR/tree-after-action.json"
PROCESS_GROUP_BEFORE="$RUN_DIR/process-group-before-cleanup.txt"

printf '\n==> Creating a production managed desktop session\n'
if ! "$AH" desktop session new --idle-timeout 0 --json >"$CREATE_JSON"; then
  fail "ah desktop session new failed"
fi
cat "$CREATE_JSON"
SESSION_ID=$(jq -er '.id' "$CREATE_JSON") || fail "session creation did not return an id"
SESSION_HOST_PID=$(jq -er '.pid | select(type == "number")' "$CREATE_JSON") ||
  fail "session creation did not return a lifecycle host pid"
SESSION_HOST_START_TIME=$(jq -er '.pid_start_time | select(type == "number")' "$CREATE_JSON") ||
  fail "session creation did not return a lifecycle host start time"
[[ "$SESSION_ID" =~ ^d-[a-z0-9]+$ ]] || fail "session creation returned an unsafe id"
SESSION_ID_VALIDATED=1
[[ "$SESSION_HOST_PID" =~ ^[0-9]+$ && "$SESSION_HOST_PID" -gt 1 ]] ||
  fail "session creation returned an invalid lifecycle host pid"
[[ "$SESSION_HOST_START_TIME" =~ ^[0-9]+$ ]] ||
  fail "session creation returned an invalid lifecycle host start time"
process_identity_is_live "$SESSION_HOST_PID" "$SESSION_HOST_START_TIME" ||
  fail "lifecycle host pid identity disagrees with the session registry"
if cu_native; then
  ENDPOINT=$(jq -er '.endpoint | select(test("^http://127\\.0\\.0\\.1:[0-9]+$"))' "$CREATE_JSON") ||
    fail "session creation did not allocate a loopback WebDriver endpoint"
  jq -e --arg id "$SESSION_ID" --argjson owner "$$" \
    '.id == $id and .owner_pid == $owner and .backend == "real" and
     .state == "lifecycle-ready" and .idle_timeout_seconds == 0' \
    "$CREATE_JSON" >/dev/null || fail "created entity does not describe the requested real session"

  if ! "$AH" desktop session info "$SESSION_ID" --json >"$INFO_JSON"; then
    fail "ah desktop session info could not inspect the new session"
  fi
  cat "$INFO_JSON"
  jq -e --arg id "$SESSION_ID" --arg endpoint "$ENDPOINT" --argjson pid "$SESSION_HOST_PID" \
    '.id == $id and .endpoint == $endpoint and .pid == $pid and .state == "lifecycle-ready"' \
    "$INFO_JSON" >/dev/null || fail "session info disagrees with session creation"

  if ! "$AH" desktop session show --session "$SESSION_ID" --json >"$METADATA_JSON"; then
    fail "ah desktop session show could not read production metadata"
  fi
  cat "$METADATA_JSON"
  jq -e --arg id "$SESSION_ID" --arg endpoint "$ENDPOINT" \
    '.sessionId == $id and .executionMode == "isolated_executor_session" and
     .appiumEndpoint == $endpoint and .state == "ready"' \
    "$METADATA_JSON" >/dev/null || fail "persisted metadata does not describe a ready isolated session"
  ARTIFACTS_DIR=$(jq -er '.artifactsDir' "$METADATA_JSON") ||
    fail "managed session metadata did not include an artifacts directory"
  [[ "$ARTIFACTS_DIR" == "$TEST_TMPDIR/ah-desktop-artifacts/$SESSION_ID" ]] ||
    fail "managed artifacts directory escaped this test run"
  ARTIFACTS_DIR_OWNED=1

  DISPLAY_HANDLE=$(jq -er '.displayHandle | select(startswith("/"))' "$METADATA_JSON") ||
    fail "managed session did not persist an absolute Wayland socket"
  SESSION_RUNTIME_DIR=$(dirname "$DISPLAY_HANDLE")
  [[ "$(basename "$SESSION_RUNTIME_DIR")" == ah-desktop-* ]] ||
    fail "Wayland socket is not inside an Agent Harbor private runtime"
  [[ "$(realpath -e -- "$(dirname "$SESSION_RUNTIME_DIR")")" == "$EXPECTED_RUNTIME_BASE" ]] ||
    fail "managed desktop runtime escaped the expected XDG runtime base"
  [[ "$(stat -c '%u' "$SESSION_RUNTIME_DIR")" == "$(id -u)" ]] ||
    fail "private desktop runtime is not owned by the current user"
  SESSION_RUNTIME_OWNED=1
  [[ -S "$DISPLAY_HANDLE" ]] || fail "persisted Wayland display is not a socket: $DISPLAY_HANDLE"
  [[ "$(stat -c '%a' "$SESSION_RUNTIME_DIR")" == "700" ]] ||
    fail "private desktop runtime is not owner-only"

  mapfile -t SWAY_CONFIG_FILES < <(
    find "$SESSION_RUNTIME_DIR" -maxdepth 1 -type f -name '.ah-sway-headless-*.conf' -print | sort
  )
  [[ "${#SWAY_CONFIG_FILES[@]}" -eq 1 ]] ||
    fail "managed runtime did not retain exactly one bundled sway config"
  [[ "$(stat -c '%a' "${SWAY_CONFIG_FILES[0]}")" == "600" ]] ||
    fail "materialized sway config is not owner-only"
  cmp -s "$REPO_ROOT/nix/sway-headless.conf" "${SWAY_CONFIG_FILES[0]}" ||
    fail "materialized sway config differs from the bundled source"

  ACCESSIBILITY_HANDLE=$(jq -er '.accessibilityHandle' "$METADATA_JSON") ||
    fail "managed session did not persist its accessibility bus"
  EXPECTED_ACCESSIBILITY_HANDLE="unix:path=$SESSION_RUNTIME_DIR/dbus-session-bus"
  [[ "$ACCESSIBILITY_HANDLE" == "$EXPECTED_ACCESSIBILITY_HANDLE" ]] ||
    fail "accessibility bus is not scoped to the private runtime"
  [[ -S "$SESSION_RUNTIME_DIR/dbus-session-bus" ]] ||
    fail "persisted private D-Bus address is not a live socket"

  mapfile -t SWAY_IPC_SOCKETS < <(
    find "$SESSION_RUNTIME_DIR" -maxdepth 1 -type s -name 'ah-cu-*-ipc' -print | sort
  )
  [[ "${#SWAY_IPC_SOCKETS[@]}" -eq 1 ]] ||
    fail "managed runtime did not contain exactly one sway IPC socket"
  if ! swaymsg -s "${SWAY_IPC_SOCKETS[0]}" -t get_outputs >"$OUTPUTS_JSON"; then
    fail "managed sway IPC socket did not answer get_outputs"
  fi
  cat "$OUTPUTS_JSON"
  jq -e '
    .[] |
    select(
      .name == "HEADLESS-1" and
      .active == true and
      .current_mode.width == 1920 and
      .current_mode.height == 1080 and
      .current_mode.refresh == 60000
    )
  ' "$OUTPUTS_JSON" >/dev/null ||
    fail "managed sway did not apply the bundled 1920x1080@60 HEADLESS-1 config"

  if ! curl -fsS "$ENDPOINT/status" >"$STATUS_JSON"; then
    fail "managed AT-SPI WebDriver endpoint is unreachable"
  fi
  cat "$STATUS_JSON"
  jq -e '
    (.value.ready == true or .value.ready == "true") and
    (.value.message | type == "string")
  ' "$STATUS_JSON" >/dev/null ||
    fail "managed AT-SPI WebDriver did not report ready"

  printf '\n==> Probing the live session through the public desktop doctor\n'
  if ! "$AH" desktop doctor --json >"$DOCTOR_JSON"; then
    fail "ah desktop doctor failed while the managed session was live"
  fi
  cat "$DOCTOR_JSON"
  jq -e '
    .host == "linux" and
    .executionMode == "headless" and
    any(
      .capabilities[];
      .feature == "tree.read" and .state == "available" and (has("reasonCode") | not)
    )
  ' "$DOCTOR_JSON" >/dev/null ||
    fail "desktop doctor did not discover the live managed tree endpoint"

  [[ "$(ps -o pgid= -p "$SESSION_HOST_PID" | tr -d ' ')" == "$SESSION_HOST_PID" ]] ||
    fail "desktop lifecycle host is not the leader of its owned process group"

else
  # The same session, as GuiAssert runs it: Agent Harbor's registry entry
  # and metadata describe a ready isolated session whose desktop is the
  # GuiAssert session of the same id.
  jq -e --arg id "$SESSION_ID" --argjson owner "$$" \
    '.id == $id and .owner_pid == $owner and .backend == "guiassert" and
     .guiassertSession == $id and .state == "ready" and .idle_timeout_seconds == 0' \
    "$CREATE_JSON" >/dev/null || fail "created entity does not describe the requested GuiAssert session"
  SESSION_RUNTIME_DIR=$(jq -r '.guiassert.env.XDG_RUNTIME_DIR // empty' "$CREATE_JSON")

  if ! "$AH" desktop session info "$SESSION_ID" --json >"$INFO_JSON"; then
    fail "ah desktop session info could not inspect the new session"
  fi
  cat "$INFO_JSON"
  jq -e --arg id "$SESSION_ID" --argjson pid "$SESSION_HOST_PID" \
    '.id == $id and .pid == $pid and .state == "ready" and .guiassert.id == $id' \
    "$INFO_JSON" >/dev/null || fail "session info disagrees with session creation"

  if ! "$AH" desktop session show --session "$SESSION_ID" --json >"$METADATA_JSON"; then
    fail "ah desktop session show could not read the session metadata"
  fi
  cat "$METADATA_JSON"
  jq -e --arg id "$SESSION_ID" \
    '.sessionId == $id and .executionMode == "isolated_executor_session" and
     .appiumEndpoint == ("guiassert:" + $id) and .state == "ready"' \
    "$METADATA_JSON" >/dev/null || fail "persisted metadata does not describe a ready isolated session"
  ARTIFACTS_DIR=$(jq -er '.artifactsDir' "$METADATA_JSON") ||
    fail "session metadata did not include an artifacts directory"
  [[ "$ARTIFACTS_DIR" == "$TEST_TMPDIR/ah-desktop-artifacts/$SESSION_ID" ]] ||
    fail "session artifacts directory escaped this test run"
  ARTIFACTS_DIR_OWNED=1

  # displayHandle and accessibilityHandle come from GuiAssert's Session.env:
  # an absolute Wayland socket (sway) or an X display (Xvfb), and the
  # session's own accessibility bus.
  DISPLAY_HANDLE=$(jq -er '.displayHandle' "$METADATA_JSON") ||
    fail "session metadata did not include a display handle"
  if [[ "$DISPLAY_HANDLE" == /* ]]; then
    [[ -S "$DISPLAY_HANDLE" ]] || fail "persisted Wayland display is not a socket: $DISPLAY_HANDLE"
  else
    [[ "$DISPLAY_HANDLE" =~ ^:[0-9]+$ ]] || fail "persisted display is neither a Wayland socket nor an X display"
  fi
  jq -e '.accessibilityHandle | type == "string" and length > 0 and . != "unknown-display"' \
    "$METADATA_JSON" >/dev/null || fail "session metadata did not include an accessibility bus"

  # GuiAssert's own reading of the desktop (the independent read-back).
  cu_ga session-info "$SESSION_ID" >"$RUN_DIR/guiassert-session-info.json" ||
    fail "GuiAssert does not know the new session"
  cat "$RUN_DIR/guiassert-session-info.json"
  jq -e --arg id "$SESSION_ID" --arg backend "${GUIASSERT_SESSION_BACKEND:-}" \
    '.data.session.id == $id and .data.session.state == "running" and
     ($backend == "" or .data.session.backend == $backend)' \
    "$RUN_DIR/guiassert-session-info.json" >/dev/null ||
    fail "GuiAssert does not run the session (or on another session backend)"

  printf '\n==> Probing the live session through the public desktop doctor\n'
  # The doctor has no --session; it reads the session AH_DESKTOP_SESSION names.
  if ! AH_DESKTOP_SESSION="$SESSION_ID" "$AH" desktop doctor --json >"$DOCTOR_JSON"; then
    fail "ah desktop doctor failed while the session was live"
  fi
  cat "$DOCTOR_JSON"
  jq -e '
    .host == "linux" and .substrate == "guiassert" and
    any(
      .capabilities[];
      .feature == "tree.read" and .state == "available" and (has("reasonCode") | not)
    )
  ' "$DOCTOR_JSON" >/dev/null ||
    fail "desktop doctor did not report the live session's tree available"
fi

printf '\n==> Launching the GTK fixture through the public desktop CLI\n'
FIXTURE_COMMAND=(python3 "$REPO_ROOT/fixtures/computer-use/gtk/fixture.py")
if [[ "$POINTER_ROUNDTRIP" == "1" ]]; then
  FIXTURE_COMMAND=(
    python3 -c
    'import os, runpy, sys; os.environ["AH_COMPUTER_USE_FIXTURE_TIMER_MS"] = "0"; runpy.run_path(sys.argv[1], run_name="__main__")'
    "$REPO_ROOT/fixtures/computer-use/gtk/fixture.py"
  )
fi
if cu_guiassert; then
  # No timer dialog in the session: it would take the focus, and `tree`
  # without --app reads the focused application.
  FIXTURE_COMMAND+=(--no-timer-dialog)
fi
if ! "$AH" desktop launch --json --session "$SESSION_ID" --timeout 30 -- \
  "${FIXTURE_COMMAND[@]}" >"$LAUNCH_JSON"; then
  fail "ah desktop launch could not expose the GTK fixture"
fi
cat "$LAUNCH_JSON"
jq -e --arg id "$SESSION_ID" \
  '.sessionId == $id and .success == true and (.data | has("warning") | not)' \
  "$LAUNCH_JSON" >/dev/null || fail "desktop launch did not report success in the session"
if cu_native; then
  # Native-only: the native launcher's method and result shape.
  jq -e '.data.launch_method == "swaymsg" and .data.app_name == "python3"' \
    "$LAUNCH_JSON" >/dev/null || fail "desktop launch did not use the managed sway session"
  FIXTURE_PID=$(jq -er '.data.pid | select(type == "number")' "$LAUNCH_JSON") ||
    fail "desktop launch did not return the fixture pid"
else
  jq -e '.data.app.name == "python3"' "$LAUNCH_JSON" >/dev/null ||
    fail "desktop launch did not report the launched application"
  FIXTURE_PID=$(jq -er '.data.app.pid | select(type == "number")' "$LAUNCH_JSON") ||
    fail "desktop launch did not return the fixture pid"
fi
[[ "$FIXTURE_PID" =~ ^[0-9]+$ && "$FIXTURE_PID" -gt 1 ]] ||
  fail "desktop launch returned an invalid fixture pid"
FIXTURE_START_TIME=$(process_start_time "$FIXTURE_PID") ||
  fail "launched GTK fixture exited before tree inspection"

FIXTURE_CONTRACT='
  any(.. | objects; .role? == "frame" and .name? == "Agent Harbor Test Fixture") and
  any(.. | objects; .name? == "Username") and
  any(.. | objects; .name? == "Password") and
  any(.. | objects; .name? == "Login") and
  any(.. | objects; .name? == "Status: Ready")'
if cu_native; then
  if ! "$AH" desktop tree --json --session "$SESSION_ID" >"$TREE_JSON"; then
    fail "ah desktop tree failed for the managed session"
  fi
  cat "$TREE_JSON"
  # Native-only: the native reader's desktop root.
  jq -e ".role == \"desktop frame\" and (.children | length > 0) and $FIXTURE_CONTRACT" \
    "$TREE_JSON" >/dev/null || fail "public tree did not contain the deterministic GTK fixture contract"
else
  # The window can be mapped before its accessible tree is complete.
  wait_for_tree_match "$TREE_JSON" "$FIXTURE_CONTRACT" ||
    fail "public tree did not contain the deterministic GTK fixture contract"
  # `tree` without --app is the focused application (GuiAssert-Substrate.md,
  # the `tree` row), in Agent Harbor's role vocabulary.
  jq -e '.role == "application" and any(.children[]?; .role == "frame" and .name == "Agent Harbor Test Fixture")' \
    "$TREE_JSON" >/dev/null || fail "tree without --app is not the focused application"
fi

# node_center FILTER: the centre "x y" of the first tree node matching FILTER,
# from its bounds in desktop coordinates (GuiAssert sessions place windows
# themselves, so the native test's fixed layout does not apply).
node_center() {
  jq -er "first(.. | objects | select($1) | select(.bounds != null)) | .bounds |
    \"\(.[0] + .[2] / 2 | floor) \(.[1] + .[3] / 2 | floor)\"" "$2"
}

if [[ "$POINTER_ROUNDTRIP" == "1" ]]; then
  printf '\n==> Delivering pointer input through the session\n'
  if ! "$AH" desktop screenshot --json --session "$SESSION_ID" \
    --output "$SCREENSHOT_PNG" >"$SCREENSHOT_JSON"; then
    fail "managed screenshot before pointer input failed"
  fi
  cat "$SCREENSHOT_JSON"
  [[ -s "$SCREENSHOT_PNG" ]] || fail "managed screenshot did not create a PNG"
  if cu_native; then
    # Native-only: the bundled 1920x1080 layout.
    CLICK_AT=(71 219)
    SCROLL_AT=(960 350)
    DRAG_FROM=960,472
    DRAG_TO=1400,472
  else
    read -r -a CLICK_AT < <(node_center '.name? == "Login" and (.actions? // [] | length) > 0' "$TREE_JSON") ||
      fail "the Login button has no bounds"
    read -r -a SCROLL_AT < <(node_center '.role? == "list"' "$TREE_JSON") ||
      fail "the list has no bounds"
    # The widest slider (the list's scroll bar is a slider too), from its
    # centre to its right end.
    SLIDER=$(jq -er '[.. | objects | select(.role? == "slider" and .bounds != null)] | max_by(.bounds[2]) |
      .bounds | map(floor) | "\(.[0] + .[2] / 2 | floor),\(.[1] + .[3] / 2 | floor) \(.[0] + .[2] - 2),\(.[1] + .[3] / 2 | floor)"' \
      "$TREE_JSON") || fail "the slider has no bounds"
    read -r DRAG_FROM DRAG_TO <<<"$SLIDER"
  fi
  jq -e 'all(.. | objects; .name? != "Status: Logged in 1")' "$TREE_JSON" >/dev/null ||
    fail "coordinate-click postcondition was already present before input"
  if ! "$AH" desktop click --json --session "$SESSION_ID" "${CLICK_AT[@]}" >"$CLICK_JSON"; then
    fail "managed coordinate click failed"
  fi
  cat "$CLICK_JSON"
  jq -e '.success == true' "$CLICK_JSON" >/dev/null || fail "managed coordinate click did not report success"
  # The documented result fields, on both substrates (specs/CLI/desktop.md
  # § "JSON results").
  jq -e --argjson x "${CLICK_AT[0]}" --argjson y "${CLICK_AT[1]}" \
    '.data.x == $x and .data.y == $y and .data.button == "left"' "$CLICK_JSON" >/dev/null ||
    fail "managed coordinate click did not report its point and button"
  # The documented result fields, on both substrates (specs/CLI/desktop.md
  # § "JSON results").
  jq -e --argjson x "${CLICK_AT[0]}" --argjson y "${CLICK_AT[1]}" \
    '.data.x == $x and .data.y == $y and .data.button == "left"' "$CLICK_JSON" >/dev/null ||
    fail "managed coordinate click did not report its point and button"
  if cu_native; then
    # Native-only: the native pointer provider's name.
    jq -e '.data.provider == "wlrctl"' "$CLICK_JSON" >/dev/null ||
      fail "managed coordinate click did not report the protocol provider"
  fi
  wait_for_tree_match "$TREE_AFTER_CLICK_JSON" \
    'any(.. | objects; .name? == "Status: Logged in 1")' ||
    fail "coordinate click reported success without activating Login"

  jq -e 'all(.. | objects; ((.name? // "") | startswith("Status: Scrolled ")) | not)' \
    "$TREE_AFTER_CLICK_JSON" >/dev/null ||
    fail "scroll postcondition was already present before scrolling"
  if ! "$AH" desktop scroll --json --session "$SESSION_ID" \
    --x "${SCROLL_AT[0]}" --y "${SCROLL_AT[1]}" --direction down --amount 120 >"$SCROLL_JSON"; then
    fail "managed pointer scroll failed"
  fi
  cat "$SCROLL_JSON"
  jq -e '.success == true' "$SCROLL_JSON" >/dev/null || fail "managed scroll did not report success"
  jq -e --argjson x "${SCROLL_AT[0]}" --argjson y "${SCROLL_AT[1]}" \
    '.data.x == $x and .data.y == $y and .data.direction == "down" and .data.amount == 120' \
    "$SCROLL_JSON" >/dev/null || fail "managed scroll did not report its point, direction and amount"
  jq -e --argjson x "${SCROLL_AT[0]}" --argjson y "${SCROLL_AT[1]}" \
    '.data.x == $x and .data.y == $y and .data.direction == "down" and .data.amount == 120' \
    "$SCROLL_JSON" >/dev/null || fail "managed scroll did not report its point, direction and amount"
  if cu_native; then
    jq -e '.data.provider == "wlrctl"' "$SCROLL_JSON" >/dev/null ||
      fail "managed scroll did not report the protocol provider"
  fi
  wait_for_tree_match "$TREE_AFTER_SCROLL_JSON" \
    'any(.. | objects; (.name? // "") | startswith("Status: Scrolled "))' ||
    fail "scroll reported success without changing the list adjustment"

  jq -e 'all(.. | objects; ((.name? // "") | startswith("Status: Slider ")) | not)' \
    "$TREE_AFTER_SCROLL_JSON" >/dev/null ||
    fail "drag postcondition was already present before dragging"
  if ! "$AH" desktop drag --json --session "$SESSION_ID" \
    --from "$DRAG_FROM" --to "$DRAG_TO" >"$DRAG_JSON"; then
    fail "managed pointer drag failed"
  fi
  cat "$DRAG_JSON"
  jq -e '.success == true' "$DRAG_JSON" >/dev/null || fail "managed drag did not report success"
  jq -e '(.data.from.x | type) == "number" and (.data.from.y | type) == "number" and
    (.data.to.x | type) == "number" and (.data.to.y | type) == "number"' "$DRAG_JSON" >/dev/null ||
    fail "managed drag did not report its endpoints"
  jq -e '(.data.from.x | type) == "number" and (.data.from.y | type) == "number" and
    (.data.to.x | type) == "number" and (.data.to.y | type) == "number"' "$DRAG_JSON" >/dev/null ||
    fail "managed drag did not report its endpoints"
  if cu_native; then
    jq -e '.data.provider == "wlrctl"' "$DRAG_JSON" >/dev/null ||
      fail "managed drag did not report the protocol provider"
  fi
  wait_for_tree_match "$TREE_AFTER_DRAG_JSON" \
    'any(.. | objects; ((.name? // "") | startswith("Status: Slider ")) and .name? != "Status: Slider 50")' ||
    fail "drag reported success without changing the slider value"

  LOGIN_PATH=$(jq -er \
    'first(.. | objects | select(.role? == "push button" and .name? == "Login") | .path)' \
    "$TREE_AFTER_DRAG_JSON" 2>/dev/null) ||
    LOGIN_PATH=$(jq -er \
      'first(.. | objects | select(.role? == "button" and .name? == "Login") | .path)' \
      "$TREE_AFTER_DRAG_JSON") || fail "Login button path was absent after pointer operations"
  jq -e 'all(.. | objects; .name? != "Status: Logged in 2")' \
    "$TREE_AFTER_DRAG_JSON" >/dev/null ||
    fail "semantic-click postcondition was already present before the action"
  if ! "$AH" desktop action --json --session "$SESSION_ID" \
    "$LOGIN_PATH" click >"$ACTION_JSON"; then
    fail "managed semantic element click failed"
  fi
  cat "$ACTION_JSON"
  jq -e '.success == true' "$ACTION_JSON" >/dev/null || fail "managed semantic element click did not report success"
  jq -e --arg p "$LOGIN_PATH" '.data.path == $p and .data.action == "click"' "$ACTION_JSON" >/dev/null ||
    fail "managed semantic element click did not report its path and action"
  jq -e --arg p "$LOGIN_PATH" '.data.path == $p and .data.action == "click"' "$ACTION_JSON" >/dev/null ||
    fail "managed semantic element click did not report its path and action"
  if cu_native; then
    # Native-only: the native semantic click is a pointer click at a point.
    jq -e '.data.provider == "wlrctl" and
      (.data.injectionPoint.x | type) == "number" and
      (.data.injectionPoint.y | type) == "number"' "$ACTION_JSON" >/dev/null ||
      fail "managed semantic element click did not report protocol geometry"
  fi
  wait_for_tree_match "$TREE_AFTER_ACTION_JSON" \
    'any(.. | objects; .name? == "Status: Logged in 2")' ||
    fail "semantic click reported success without a second Login activation"
fi

if cu_native; then
  # Native-only: everything the native session runs is in the lifecycle
  # host's process group (GuiAssert's session host owns its own).
  process_group_members "$SESSION_HOST_PID" >"$PROCESS_GROUP_BEFORE"
  ps -o pid=,ppid=,pgid=,sid=,stat=,comm=,args= -p "$FIXTURE_PID" >>"$PROCESS_GROUP_BEFORE"
  cat "$PROCESS_GROUP_BEFORE"
  rg -q 'dbus-daemon' "$PROCESS_GROUP_BEFORE" || fail "private D-Bus is outside the owned process group"
  rg -q 'sway' "$PROCESS_GROUP_BEFORE" || fail "sway is outside the owned process group"
  rg -q 'selenium-webdriver-at-spi' "$PROCESS_GROUP_BEFORE" ||
    fail "AT-SPI WebDriver is outside the owned process group"
  process_is_descendant_of "$FIXTURE_PID" "$SESSION_HOST_PID" ||
    fail "GTK fixture is not owned by the desktop lifecycle process tree"
fi

TEST_SUCCEEDED=1
FAILURE_MESSAGE=""
