# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
# shellcheck shell=bash
#
# linux_desktop_lib.sh
# --------------------
# Sourced (never run) by the Linux computer-use e2e scripts
# (tests/computer-use/e2e_linux_*.sh), so each asserts Agent Harbor's
# documented desktop contract on whichever desktop substrate `ah desktop`
# selects (specs/Computer-Use/GuiAssert-Substrate.md § "Configuration and
# selection"): GuiAssert, the Linux default, or native, selected with
# AH_DESKTOP_SUBSTRATE=native.
#
# The substrate is read from `ah desktop doctor --json` (its `substrate`
# field), never re-derived here, so a script follows the product's own
# default. A script keeps an assertion on a detail only the native substrate
# produces (a tool name such as wlrctl, the native tree's "desktop frame"
# root, Appium) inside `cu_native` blocks and says so where it does.
#
# On the GuiAssert substrate a script never depends on "whatever desktop is
# available": cu_ga_session_begin starts a private GuiAssert session with
# `ah desktop session new` (GuiAssert's session backend is
# GUIASSERT_SESSION_BACKEND, a GuiAssert variable the suite recipe sets and
# Agent Harbor never does), with a private session registry, metadata
# directory and GuiAssert state directory under the script's run directory,
# exports AH_DESKTOP_SESSION so every `ah desktop` verb targets it, and
# cu_ga_session_end stops it and checks, through GuiAssert itself, that
# nothing it started is left behind. A failure that the native script treats
# as "the environment is not ready" (SKIP) is a failure there (cu_soft_fail),
# because the script made the environment itself.

# cu_target_dir: the cargo target directory (CARGO_TARGET_DIR, made absolute
# against REPO_ROOT, or REPO_ROOT/target).
cu_target_dir() {
  local dir=${CARGO_TARGET_DIR:-$REPO_ROOT/target}
  [[ "$dir" = /* ]] || dir="$REPO_ROOT/$dir"
  printf '%s\n' "$dir"
}

# cu_build_ah: build ah-cli and set AH to the built binary.
cu_build_ah() {
  (cd "$REPO_ROOT" && cargo build -p ah-cli --quiet) || return 1
  AH="$(cu_target_dir)/debug/ah"
  [[ -x "$AH" ]]
}

# cu_detect_substrate: set CU_SUBSTRATE to the substrate `ah desktop` selects
# here (`native` or `guiassert`), as `ah desktop doctor --json` reports it.
# The doctor runs with a throw-away GuiAssert state directory, so detecting
# touches no shared state. Returns non-zero when it cannot be determined.
cu_detect_substrate() {
  local probe_dir report
  probe_dir=$(mktemp -d "${TMPDIR:-/tmp}/ah-cu-probe-XXXXXX") || return 1
  report=$(AH_GUIASSERT_STATE_DIR="$probe_dir/guiassert" \
    AH_DESKTOP_SESSION_METADATA_DIR="$probe_dir/metadata" \
    "$AH" desktop doctor --json 2>"$probe_dir/doctor.err") || {
    printf 'cu_detect_substrate: ah desktop doctor failed: %s\n' "$(tail -3 "$probe_dir/doctor.err")" >&2
    rm -rf -- "$probe_dir"
    return 1
  }
  rm -rf -- "$probe_dir"
  CU_SUBSTRATE=$(jq -er '.substrate | select(. == "native" or . == "guiassert")' <<<"$report") || {
    printf 'cu_detect_substrate: the doctor reports no substrate\n' >&2
    return 1
  }
  export CU_SUBSTRATE
  printf 'desktop substrate: %s\n' "$CU_SUBSTRATE"
}

# cu_native / cu_guiassert: whether that substrate is selected.
cu_native() { [[ "${CU_SUBSTRATE:-}" == native ]]; }
cu_guiassert() { [[ "${CU_SUBSTRATE:-}" == guiassert ]]; }

# cu_soft_fail MESSAGE: what the native scripts treat as an unprepared
# environment. Native: SKIP (exit 0), as before. GuiAssert: FAIL (exit 1),
# because the script started the session and the fixture itself.
cu_soft_fail() {
  if cu_guiassert; then
    printf 'FAIL: %s\n' "$1"
    exit 1
  fi
  printf 'SKIP: %s\n' "$1"
  exit 0
}

# cu_ga ARGS...: GuiAssert itself on the private state directory, the
# independent read-back of every effect (never Agent Harbor's own report).
cu_ga() {
  local ga=${AH_GUIASSERT_BIN:-$(command -v guiassert)}
  "$ga" --state-dir "$AH_GUIASSERT_STATE_DIR" "$@"
}

# cu_proc_start PID: the process's start time (field 22 of /proc/PID/stat,
# proc(5)), or nothing when it is gone; a pid with its start time names one
# process, so a recycled pid is never mistaken for one this script started.
cu_proc_start() {
  local stat
  stat=$(cat "/proc/$1/stat" 2>/dev/null) || return 0
  local -a rest
  read -r -a rest <<<"${stat##*) }"
  printf '%s' "${rest[19]}"
}

# cu_still_running PID START: that process is alive and not a zombie.
cu_still_running() {
  local stat
  [[ -n "$2" && "$(cu_proc_start "$1")" == "$2" ]] || return 1
  stat=$(cat "/proc/$1/stat" 2>/dev/null) || return 1
  [[ "${stat##*) }" != Z* ]]
}

# cu_ga_session_begin RUN_DIR [session new options...]: the private GuiAssert
# session described above. Sets CU_SESSION_ID, CU_SESSION_JSON,
# CU_SESSION_HOST_PID / _START and CU_SESSION_RUNTIME_DIR, and exports
# AH_DESKTOP_SESSION. The caller's own display never reaches the verbs.
CU_SESSION_ID=""
CU_LAUNCHED=()
cu_ga_session_begin() {
  local run_dir=$1
  shift
  export AH_AUTOMATION_SESSIONS_DIR="$run_dir/ah-sessions"
  export AH_DESKTOP_SESSION_METADATA_DIR="$run_dir/ah-metadata"
  export AH_GUIASSERT_STATE_DIR="$run_dir/guiassert-state"
  mkdir -p "$AH_AUTOMATION_SESSIONS_DIR" "$AH_DESKTOP_SESSION_METADATA_DIR" "$AH_GUIASSERT_STATE_DIR"
  chmod 700 "$AH_AUTOMATION_SESSIONS_DIR" "$AH_DESKTOP_SESSION_METADATA_DIR" "$AH_GUIASSERT_STATE_DIR"
  unset WAYLAND_DISPLAY DISPLAY DBUS_SESSION_BUS_ADDRESS AT_SPI_BUS_ADDRESS SWAYSOCK XDG_CURRENT_DESKTOP
  unset AH_DESKTOP_SESSION AH_DESKTOP_SESSION_BACKEND
  CU_SESSION_JSON="$run_dir/cu-session.json"
  "$AH" desktop session new --idle-timeout 0 --width 1280 --height 800 --json "$@" \
    >"$CU_SESSION_JSON" 2>"$CU_SESSION_JSON.err" || {
    printf 'ah desktop session new failed: %s\n' "$(tail -3 "$CU_SESSION_JSON.err")"
    return 1
  }
  cat "$CU_SESSION_JSON"
  CU_SESSION_ID=$(jq -er '.id | select(test("^d-[a-z0-9]+$"))' "$CU_SESSION_JSON") || return 1
  CU_SESSION_HOST_PID=$(jq -er '.pid' "$CU_SESSION_JSON") || return 1
  CU_SESSION_HOST_START=$(cu_proc_start "$CU_SESSION_HOST_PID")
  CU_SESSION_RUNTIME_DIR=$(jq -r '.guiassert.env.XDG_RUNTIME_DIR // empty' "$CU_SESSION_JSON")
  export AH_DESKTOP_SESSION="$CU_SESSION_ID"
}

# cu_ga_launch OUT [ENV=VALUE...] -- ARGV...: `ah desktop launch` into the
# session (its JSON to OUT); sets CU_LAST_PID and remembers the process for
# the teardown check.
cu_ga_launch() {
  local out=$1
  shift
  local -a envs=()
  while [[ $# -gt 0 && "$1" != "--" ]]; do
    envs+=("$1")
    shift
  done
  shift
  env "${envs[@]}" "$AH" desktop launch --json --timeout 30 -- "$@" >"$out" 2>"$out.err" || {
    printf 'ah desktop launch failed: %s\n' "$(tail -3 "$out.err")"
    return 1
  }
  cat "$out"
  CU_LAST_PID=$(jq -er '.data.app.pid | select(type == "number")' "$out") || return 1
  CU_LAUNCHED+=("$CU_LAST_PID:$(cu_proc_start "$CU_LAST_PID")")
}

# cu_ga_launch_fixture OUT [ENV=VALUE...]: the Agent Harbor GTK 4 fixture
# (fixtures/computer-use/gtk/fixture.py) without its timer dialog, waited
# for until its tree contract is readable.
cu_ga_launch_fixture() {
  local out=$1
  shift
  cu_ga_launch "$out" AH_COMPUTER_USE_FIXTURE_TIMER_MS=0 "$@" -- \
    python3 "$REPO_ROOT/fixtures/computer-use/gtk/fixture.py" --no-timer-dialog || return 1
  cu_wait_tree 'any(.. | objects; .name? == "Agent Harbor Test Fixture") and
    any(.. | objects; .name? == "Status: Ready")' "$out.tree.json"
}

# cu_wait_tree FILTER OUT: poll `ah desktop tree --json` (to OUT) until the
# jq FILTER holds, up to 10 s.
cu_wait_tree() {
  local filter=$1 out=$2
  for _ in $(seq 1 100); do
    if "$AH" desktop tree --json >"$out" 2>"$out.err" && jq -e "$filter" "$out" >/dev/null 2>&1; then
      return 0
    fi
    sleep 0.1
  done
  cat "$out" "$out.err" 2>/dev/null
  return 1
}

# cu_ga_session_end: `ah desktop session kill`, then the teardown checks (the
# consumer leg's A9 row): GuiAssert no longer finds the session (exit 3),
# Agent Harbor no longer lists it, its lifecycle host has exited, every
# process launched into it is gone and its runtime directory is removed.
# Prints what was left behind and returns non-zero on any leak. Idempotent.
cu_ga_session_end() {
  [[ -n "$CU_SESSION_ID" ]] || return 0
  local id=$CU_SESSION_ID status=0 info_status=0 entry pid start left
  CU_SESSION_ID=""
  "$AH" desktop session kill "$id" || {
    printf 'teardown: ah desktop session kill %s failed\n' "$id"
    status=1
  }
  cu_ga session-info "$id" >/dev/null 2>&1 || info_status=$?
  if ((info_status != 3)); then
    printf 'teardown: GuiAssert still finds session %s (session-info exit %s)\n' "$id" "$info_status"
    cu_ga session-stop "$id" --force >/dev/null 2>&1
    status=1
  fi
  if "$AH" desktop session list --json 2>/dev/null | jq -e --arg id "$id" 'any(.sessions[]?; .id == $id)' >/dev/null; then
    printf 'teardown: Agent Harbor still lists session %s\n' "$id"
    status=1
  fi
  for _ in $(seq 1 100); do
    left=""
    cu_still_running "$CU_SESSION_HOST_PID" "$CU_SESSION_HOST_START" && left+=" host:$CU_SESSION_HOST_PID"
    for entry in "${CU_LAUNCHED[@]}"; do
      pid=${entry%%:*}
      start=${entry#*:}
      cu_still_running "$pid" "$start" && left+=" app:$pid"
    done
    [[ -z "$left" ]] && break
    sleep 0.1
  done
  if [[ -n "$left" ]]; then
    printf 'teardown: still running after the kill:%s\n' "$left"
    for entry in "${CU_LAUNCHED[@]}"; do
      pid=${entry%%:*}
      start=${entry#*:}
      cu_still_running "$pid" "$start" && kill -KILL "$pid" 2>/dev/null
    done
    status=1
  fi
  if [[ -n "${CU_SESSION_RUNTIME_DIR:-}" && -e "$CU_SESSION_RUNTIME_DIR" ]]; then
    printf 'teardown: the session runtime directory is left behind\n'
    status=1
  fi
  CU_LAUNCHED=()
  return "$status"
}

# cu_run_dir NAME: a private run directory for this script's logs and state
# under target/test-logs/computer-use-NAME/ (set as CU_RUN_DIR).
cu_run_dir() {
  local root
  root="$(cu_target_dir)/test-logs/computer-use-$1"
  mkdir -p "$root" || return 1
  CU_RUN_DIR=$(mktemp -d "$root/run-XXXXXXXXXX") || return 1
  chmod 700 "$CU_RUN_DIR"
}

# cu_ga_teardown_on_exit: an EXIT trap for scripts without one of their own:
# the session's teardown checks run however the script ends, and a leak
# turns a passing run into a failure.
cu_ga_teardown_on_exit() {
  local status=$?
  trap - EXIT
  if ! cu_ga_session_end >>"$CU_RUN_DIR/teardown.log" 2>&1; then
    printf 'FAIL: the GuiAssert session left resources behind (see %s)\n' "$CU_RUN_DIR/teardown.log"
    status=1
  fi
  exit "$status"
}

# cu_ga_fixture_session NAME [ENV=VALUE...]: on the GuiAssert substrate, the
# whole set-up of a script that drives Agent Harbor's GTK fixture: a run
# directory, the teardown trap, the private session, and the fixture (the
# ENV assignments go to its launch). A failure is a FAIL (cu_soft_fail).
cu_ga_fixture_session() {
  local name=$1
  shift
  cu_run_dir "$name" || cu_soft_fail "could not create a run directory"
  trap cu_ga_teardown_on_exit EXIT
  echo "==> Starting a private GuiAssert session with the GTK fixture (logs: $CU_RUN_DIR)"
  cu_ga_session_begin "$CU_RUN_DIR" >>"$CU_RUN_DIR/setup.log" 2>&1 ||
    cu_soft_fail "could not start a GuiAssert desktop session (see $CU_RUN_DIR/setup.log)"
  cu_ga_launch_fixture "$CU_RUN_DIR/launch.json" "$@" >>"$CU_RUN_DIR/setup.log" 2>&1 ||
    cu_soft_fail "the GTK fixture did not come up in the session (see $CU_RUN_DIR/setup.log)"
}
