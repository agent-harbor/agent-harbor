#!/usr/bin/env bash
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# parity_linux_guiassert_substrate
# --------------------------------
# Linux parity evidence for the GuiAssert desktop substrate (GuiAssert ledger
# GS13, this repo's GA5a input). Runs the scenarios of the Linux computer-use
# suite (tests/computer-use/e2e_linux_*) through `ah desktop` with
# AH_DESKTOP_SUBSTRATE=guiassert, against Agent Harbor's own GTK fixture
# (fixtures/computer-use/gtk/fixture.py) inside private GuiAssert sessions
# (linux-sway and linux-xvfb) that this script starts with `ah desktop session
# new` (GuiAssert runs the desktop; GUIASSERT_SESSION_BACKEND, a GuiAssert
# variable this harness sets and Agent Harbor never does, picks the session
# backend). Each scenario row records:
#
#   checks  the scenario's postconditions, restated where the native e2e test
#           asserts something only the native substrate produces; every effect
#           is read back through the accessibility tree, the produced file or
#           ffprobe, and every scenario has a negative control;
#   gaps    assertions of the native e2e test that do not hold under the
#           GuiAssert substrate, each with a disposition: "open" (the
#           switch-over, GuiAssert GS15 / GA5a, must close it before the
#           native test can run unchanged) or "native-specific" (it asserts a
#           detail of the native implementation that Agent Harbor's output
#           contract does not promise, so the native test is restated
#           instead; GA5a lists each).
#
# The verbs GA5a routed after GS13 (the session lifecycle, record-start/stop,
# capture-pass, run-script, --cadence and --motion) are rows G1-G10, each a
# real check with its effect read back through GuiAssert itself (a separate
# `guiassert` process on the same state directory), the tree, the file or
# ffprobe, and a negative control. With --with-native, the native e2e scripts
# also run with AH_DESKTOP_SUBSTRATE=native (GuiAssert is the Linux default
# since GA5a), each in its own private XDG_RUNTIME_DIR, for comparison. The
# Linux suite on the default substrate is run_linux_computer_use_suite.sh.
#
# Usage: tests/computer-use/parity_linux_guiassert_substrate.sh
#          [--sessions linux-sway,linux-xvfb] [--with-native] [--evidence PATH]
#
# Writes one JSON document (schema ah-guiassert-parity/1) to PATH (default
# target/test-logs/computer-use-guiassert-parity/run-*/evidence.json) and
# exits non-zero when a scenario's checks fail. A gap does not fail the run:
# gaps are the recorded input to the switch-over.
#
# Needs no AgentHarborFS, snapshot, branch or database: it only builds ah-cli
# and runs desktop sessions. Run it inside the Nix dev shell (guiassert,
# python3 with GTK 4 bindings, jq and ffprobe come from there).

set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd "$SCRIPT_DIR/../.." && pwd)"

if [[ "$(uname -s)" != "Linux" ]]; then
  echo "FAIL: parity_linux_guiassert_substrate requires Linux" >&2
  exit 1
fi

SESSIONS="linux-sway,linux-xvfb"
WITH_NATIVE=0
EVIDENCE=""
while [[ $# -gt 0 ]]; do
  case "$1" in
  --sessions)
    SESSIONS=$2
    shift 2
    ;;
  --with-native)
    WITH_NATIVE=1
    shift
    ;;
  --evidence)
    EVIDENCE=$2
    shift 2
    ;;
  *)
    echo "unknown argument: $1" >&2
    exit 2
    ;;
  esac
done

for cmd in cargo jq ffprobe python3; do
  command -v "$cmd" >/dev/null 2>&1 || {
    echo "FAIL: missing required Nix-managed command: $cmd" >&2
    exit 1
  }
done
GA=${AH_GUIASSERT_BIN:-$(command -v guiassert || true)}
[[ -n "$GA" && -x "$GA" ]] || {
  echo "FAIL: guiassert is not on PATH (run inside the dev shell) and AH_GUIASSERT_BIN is unset" >&2
  exit 1
}

LOG_ROOT="$REPO_ROOT/target/test-logs/computer-use-guiassert-parity"
mkdir -p "$LOG_ROOT"
RUN_DIR=$(mktemp -d "$LOG_ROOT/run-XXXXXXXXXX")
chmod 700 "$RUN_DIR"
LOG_FILE="$RUN_DIR/full.log"
ROWS="$RUN_DIR/rows.ndjson"
: >"$ROWS"
[[ -n "$EVIDENCE" ]] || EVIDENCE="$RUN_DIR/evidence.json"
FIXTURE="$REPO_ROOT/fixtures/computer-use/gtk/fixture.py"

exec 3>&1 4>&2
exec >>"$LOG_FILE" 2>&1

# Every session this script started, for the cleanup trap; the processes it
# launched are in "$RUN_DIR"/pids-<session> (see launch).
STARTED_SESSIONS=()
STATE_DIR="$RUN_DIR/guiassert-state"
mkdir -p "$STATE_DIR"

ga() { GUIASSERT_STATE_DIR="$STATE_DIR" "$GA" "$@"; }

# What every `ah desktop` call of this script runs with: the GuiAssert
# substrate and binary, and a private session registry, metadata directory
# and GuiAssert state directory, so nothing here sees or touches another
# campaign's sessions.
AH_ENV=(
  AH_DESKTOP_SUBSTRATE=guiassert
  AH_GUIASSERT_BIN="$GA"
  AH_GUIASSERT_STATE_DIR="$STATE_DIR"
  AH_AUTOMATION_SESSIONS_DIR="$RUN_DIR/ah-sessions"
  AH_DESKTOP_SESSION_METADATA_DIR="$RUN_DIR/ah-metadata"
)

# proc_start PID: the process's start time in clock ticks since boot (field 22
# of /proc/PID/stat, proc(5)), or nothing when it is gone. A pid together with
# its start time names one process, so a recycled pid is never mistaken for
# one this script launched.
proc_start() {
  local stat
  stat=$(cat "/proc/$1/stat" 2>/dev/null) || return 0
  # Fields after the command name, which is in parentheses and may hold spaces.
  local -a rest
  read -r -a rest <<<"${stat##*) }"
  printf '%s' "${rest[19]}"
}

# still_running PID START: the process launched as PID at START is alive (not
# a zombie).
still_running() {
  local stat
  [[ -n "$2" && "$(proc_start "$1")" == "$2" ]] || return 1
  stat=$(cat "/proc/$1/stat" 2>/dev/null) || return 1
  [[ "${stat##*) }" != Z* ]]
}

cleanup() {
  local status=$?
  trap - EXIT INT TERM
  set +e
  local pid start
  while read -r pid start; do
    still_running "$pid" "$start" && kill -TERM "$pid" 2>/dev/null
  done < <(cat "$RUN_DIR"/pids-* 2>/dev/null)
  # Agent Harbor's own teardown first (it stops the desktops and ends the
  # lifecycle hosts), then GuiAssert's directly for anything left.
  [[ -x "${AH:-}" ]] && env "${AH_ENV[@]}" "$AH" desktop session kill --all >/dev/null 2>&1
  for name in "${STARTED_SESSIONS[@]}"; do
    ga session-stop "$name" >/dev/null 2>&1 || ga session-stop "$name" --force >/dev/null 2>&1
  done
  exit "$status"
}
trap cleanup EXIT
trap 'exit 130' INT
trap 'exit 143' TERM

say() { printf '%s\n' "$*" >&3; }

# --- rows ---------------------------------------------------------------------

CHECKS=()
GAPS=()

# chk NAME true|false [OBSERVED]
chk() {
  local ok=false
  [[ "$2" == true ]] && ok=true
  CHECKS+=("$(jq -cn --arg n "$1" --argjson ok "$ok" --arg o "${3:-}" \
    '{check: $n, ok: $ok, observed: $o}')")
}
# gap NAME [OBSERVED]: a native assertion that does not hold on the substrate
# yet, and that the switch-over has to close (disposition "open").
gap() {
  GAPS+=("$(jq -cn --arg n "$1" --arg o "${2:-}" '{assertion: $n, observed: $o, disposition: "open"}')")
}
# native_only NAME [OBSERVED]: a native assertion on a detail of the native
# implementation that Agent Harbor's documented output contract does not
# promise (a tool name, the shape of a root no spec defines); the substrate is
# not made to imitate it, and the native test is restated at the switch-over
# (disposition "native-specific", GA5a).
native_only() {
  GAPS+=("$(jq -cn --arg n "$1" --arg o "${2:-}" '{assertion: $n, observed: $o, disposition: "native-specific"}')")
}
# expect NAME COMMAND...: chk NAME by the command's success.
expect() {
  local name=$1
  shift
  if "$@"; then chk "$name" true; else chk "$name" false; fi
}

# row SESSION ID CONSUMER_SCENARIO TITLE [RESULT]
row() {
  local session=$1 id=$2 consumer=$3 title=$4 forced=${5:-}
  local checks gaps result
  checks=$(printf '%s\n' "${CHECKS[@]:-}" | jq -cs 'map(select(. != null))')
  gaps=$(printf '%s\n' "${GAPS[@]:-}" | jq -cs 'map(select(. != null))')
  if [[ -n "$forced" ]]; then
    result=$forced
  elif jq -e 'length > 0 and all(.ok)' <<<"$checks" >/dev/null; then
    result=pass
  else
    result=fail
  fi
  jq -cn --arg s "$session" --arg id "$id" --arg c "$consumer" --arg t "$title" \
    --arg r "$result" --argjson checks "$checks" --argjson gaps "$gaps" \
    '{session: $s, id: $id, consumerScenario: $c, scenario: $t, result: $r,
      checks: $checks, gaps: $gaps}' >>"$ROWS"
  local failed
  failed=$(jq -r '[.[] | select(.ok | not) | .check] | first // ""' <<<"$checks")
  say "PARITY-AH $session $id $(tr '[:lower:]' '[:upper:]' <<<"$result") ($(jq 'map(select(.ok)) | length' <<<"$checks")/$(jq length <<<"$checks") checks, $(jq length <<<"$gaps") gaps) $title${failed:+ — failed: $failed}"
  CHECKS=()
  GAPS=()
}

# --- ah -----------------------------------------------------------------------

say "==> building ah-cli"
(cd "$REPO_ROOT" && cargo build -p ah-cli --quiet) || {
  echo "FAIL: failed to build ah-cli" >&4
  exit 1
}
TARGET_DIR=${CARGO_TARGET_DIR:-$REPO_ROOT/target}
[[ "$TARGET_DIR" = /* ]] || TARGET_DIR="$REPO_ROOT/$TARGET_DIR"
AH="$TARGET_DIR/debug/ah"
[[ -x "$AH" ]] || {
  echo "FAIL: built ah CLI is not executable at $AH" >&4
  exit 1
}

# ah_g OUT ARGS...: `ah desktop ARGS` on the GuiAssert substrate, stdout to OUT.
ah_g() {
  local out=$1
  shift
  env "${AH_ENV[@]}" AH_DESKTOP_SESSION="$SESSION" "$AH" desktop "$@" >"$out" 2>"$out.err"
}

# wait_tree FILTER: poll the tree until the jq FILTER holds (5 s).
wait_tree() {
  local filter=$1 out="$RUN_DIR/wait-tree.json"
  for _ in $(seq 1 50); do
    if ah_g "$out" tree --json && jq -e "$filter" "$out" >/dev/null; then return 0; fi
    sleep 0.1
  done
  return 1
}

# node_field FILTER FIELD: FIELD of the first tree node matching jq FILTER.
node_bounds() {
  ah_g "$RUN_DIR/nb.json" tree --json || return 1
  jq -er "first(.. | objects | select($1)) | .bounds | map(floor) | @csv" "$RUN_DIR/nb.json"
}
node_path() {
  ah_g "$RUN_DIR/np.json" tree --json || return 1
  jq -er "first(.. | objects | select($1)) | .path" "$RUN_DIR/np.json"
}

# launch [ENV=VALUE...] -- ARGV: `ah desktop launch` into the session; sets
# LAST_LAUNCH (its JSON) and LAST_PID, and appends the pid to the session's
# pid file: the scenarios run in a subshell, so a shell variable would not
# reach the cleanup trap or the teardown row.
LAST_LAUNCH=""
LAST_PID=""
launch() {
  local out="$RUN_DIR/launch-$RANDOM.json"
  LAST_LAUNCH="$out"
  LAST_PID=""
  local -a envs=()
  while [[ $# -gt 0 && "$1" != "--" ]]; do
    envs+=("$1")
    shift
  done
  shift
  env "${envs[@]}" "${AH_ENV[@]}" AH_DESKTOP_SESSION="$SESSION" \
    "$AH" desktop launch --json --timeout 30 -- "$@" >"$out" 2>"$out.err" || return 1
  LAST_PID=$(jq -er '.data.app.pid' "$out") || return 1
  printf '%s %s\n' "$LAST_PID" "$(proc_start "$LAST_PID")" >>"$RUN_DIR/pids-$SESSION"
}

# bool COMMAND...: "true" or "false" by the command's success (for chk).
bool() { if "$@"; then echo true; else echo false; fi; }

quit_pid() { ga --session "$SESSION" app-quit "$1" >/dev/null 2>&1 || kill -TERM "$1" 2>/dev/null || true; }

# --- the scenarios ---------------------------------------------------------------

scenario_wait() {
  # e2e_linux_wait_observes_timer_driven_dialog: the fixture's own timer
  # dialog, 3 s after start (the native test spawns zenity after 1 s).
  local pid
  if ! launch AH_COMPUTER_USE_FIXTURE_TIMER_MS=3000 -- python3 "$FIXTURE"; then
    chk "the fixture launches" false "$(tail -1 "$LAST_LAUNCH.err" 2>/dev/null)"
    row "$SESSION_BACKEND" A7 e2e_linux_wait_observes_timer_driven_dialog "wait for a timer-driven dialog"
    return
  fi
  pid=$LAST_PID
  local t0 t1
  t0=$(date +%s%N)
  if ah_g "$RUN_DIR/wait-early.json" wait "role:dialog,name:Timer Dialog" --timeout 1 --json; then
    chk "before the timer the wait times out (negative control)" false "matched early"
  else
    chk "before the timer the wait times out (negative control)" true
  fi
  if ah_g "$RUN_DIR/wait.json" wait "role:dialog,name:Timer Dialog" --timeout 15 --json; then
    t1=$(date +%s%N)
    chk "desktop wait resolves on the dialog" "$(jq 'length >= 1 and .[0].name == "Timer Dialog"' "$RUN_DIR/wait.json")" \
      "$(jq -c '[.[].name]' "$RUN_DIR/wait.json")"
    chk "it resolves after the timer" "$(bool test $(((t1 - t0) / 1000000)) -ge 1500)" "$(((t1 - t0) / 1000000)) ms"
  else
    chk "desktop wait resolves on the dialog" false "$(tail -1 "$RUN_DIR/wait.json.err")"
  fi
  quit_pid "$pid"
  row "$SESSION_BACKEND" A7 e2e_linux_wait_observes_timer_driven_dialog "wait for a timer-driven dialog"
}

scenario_bootstrap() {
  # e2e_linux_zero_touch_session_bootstrap: launch into the session, read the
  # fixture's tree contract. The session itself is GuiAssert's (session new
  # is a gap row below).
  if ! launch AH_COMPUTER_USE_FIXTURE_TIMER_MS=0 -- python3 "$FIXTURE" --no-timer-dialog; then
    chk "desktop launch starts the fixture" false "$(tail -1 "$LAST_LAUNCH.err" 2>/dev/null)"
    row "$SESSION_BACKEND" A0 e2e_linux_zero_touch_session_bootstrap "launch and tree contract"
    return 1
  fi
  FIXTURE_PID=$LAST_PID
  chk "desktop launch reports success and the pid" \
    "$(jq --arg s "$SESSION" '.success == true and .sessionId == $s and (.data.app.pid | type == "number")' "$LAST_LAUNCH")"
  expect "the tree carries the fixture contract (window, Username, Password, Login, Status: Ready)" \
    wait_tree 'any(.. | objects; .name? == "Agent Harbor Test Fixture") and
      any(.. | objects; .name? == "Username") and any(.. | objects; .name? == "Password") and
      any(.. | objects; .name? == "Login") and any(.. | objects; .name? == "Status: Ready")'
  ah_g "$RUN_DIR/tree.json" tree --json
  # The substrate spec maps `tree` without --app to `tree --focused`
  # (GuiAssert-Substrate.md, the `tree` row): the root is the focused
  # application, not the native reader's desktop.
  jq -e '.role == "desktop frame"' "$RUN_DIR/tree.json" >/dev/null ||
    native_only "tree root role is \"desktop frame\" (no --app reads the focused application)" "$(jq -r .role "$RUN_DIR/tree.json")"
  chk "tree without --app is the focused application" \
    "$(jq '.role == "application" and any(.children[]?; .name? == "Agent Harbor Test Fixture")' "$RUN_DIR/tree.json")" \
    "$(jq -r .role "$RUN_DIR/tree.json")"
  # Roles are Agent Harbor's AT-SPI spellings on both substrates
  # (ah_desktop_guiassert::mapping::ah_role).
  chk "the fixture window has role \"frame\"" \
    "$(jq 'any(.. | objects; .role? == "frame" and .name? == "Agent Harbor Test Fixture")' "$RUN_DIR/tree.json")" \
    "$(jq -r 'first(.. | objects | select(.name? == "Agent Harbor Test Fixture")) | .role' "$RUN_DIR/tree.json")"
  jq -e '.data.launch_method == "swaymsg"' "$LAST_LAUNCH" >/dev/null ||
    native_only "launch reports .data.launch_method == \"swaymsg\" (native launcher detail)" "$(jq -c '.data | keys' "$LAST_LAUNCH")"
  row "$SESSION_BACKEND" A0 e2e_linux_zero_touch_session_bootstrap "launch and tree contract"
}

scenario_pointer() {
  # e2e_linux_click_scroll_drag_roundtrip (the zero-touch harness with
  # AH_COMPUTER_USE_POINTER_ROUNDTRIP=1). Coordinates come from the tree's
  # bounds instead of the native test's fixed 1920x1080 layout.
  local b x y
  expect "no Logged in status before the click (negative control)" \
    jq -e 'all(.. | objects; .name? != "Status: Logged in 1")' "$RUN_DIR/tree.json"
  b=$(node_bounds '.name? == "Login" and (.actions? // [] | length) > 0') || b=""
  if [[ -n "$b" ]]; then
    IFS=, read -r x y w h <<<"$b"
    expect "desktop click reports success" ah_g "$RUN_DIR/click.json" click --json $((x + w / 2)) $((y + h / 2))
    jq -e '.data.provider == "wlrctl"' "$RUN_DIR/click.json" >/dev/null ||
      native_only "click reports .data.provider == \"wlrctl\" (native provider name)" "$(jq -c '.data.input.delivery' "$RUN_DIR/click.json")"
    expect "the coordinate click activates Login" wait_tree 'any(.. | objects; .name? == "Status: Logged in 1")'
  else
    chk "the Login button has bounds" false
  fi
  b=$(node_bounds '.role? == "list"') || b=""
  if [[ -n "$b" ]]; then
    IFS=, read -r x y w h <<<"$b"
    expect "desktop scroll reports success" ah_g "$RUN_DIR/scroll.json" scroll --json \
      --x $((x + w / 2)) --y $((y + h / 2)) --direction down --amount 120
    expect "the scroll moves the list" wait_tree 'any(.. | objects; (.name? // "") | startswith("Status: Scrolled "))'
  else
    chk "the list has bounds" false
  fi
  # The widest slider: the list's scroll bar is a slider too.
  ah_g "$RUN_DIR/nb.json" tree --json
  b=$(jq -er '[.. | objects | select(.role? == "slider" and .bounds != null)] | max_by(.bounds[2]) | .bounds | map(floor) | @csv' "$RUN_DIR/nb.json") || b=""
  if [[ -n "$b" ]]; then
    IFS=, read -r x y w h <<<"$b"
    expect "no Slider status before the drag (negative control)" \
      jq -e 'all(.. | objects; ((.name? // "") | startswith("Status: Slider ")) | not)' "$RUN_DIR/nb.json"
    expect "desktop drag reports success" ah_g "$RUN_DIR/drag.json" drag --json \
      --from "$((x + w / 2)),$((y + h / 2))" --to "$((x + w - 2)),$((y + h / 2))"
    expect "the drag moves the slider" wait_tree \
      'any(.. | objects; ((.name? // "") | startswith("Status: Slider ")) and .name? != "Status: Slider 50")'
  else
    chk "the slider has bounds" false
  fi
  local login
  login=$(node_path '.name? == "Login" and (.actions? // [] | length) > 0') || login=""
  expect "desktop action click reports success" ah_g "$RUN_DIR/action.json" action --json "$login" click
  expect "the semantic click activates Login a second time" wait_tree 'any(.. | objects; .name? == "Status: Logged in 2")'
  row "$SESSION_BACKEND" A1 e2e_linux_click_scroll_drag_roundtrip "click, scroll and drag roundtrip"
}

scenario_find() {
  # e2e_linux_find_elements_filters_role_name_and_state.
  # The native test's own role name (AT-SPI spelling, Agent Harbor's role
  # vocabulary on both substrates).
  expect "find --role \"push button\" finds Login and the disabled button" \
    ah_g "$RUN_DIR/find-b.json" find --role "push button" --json
  chk "both buttons, each with path and role \"push button\"" \
    "$(jq '([.[].name] | index("Login") != null and index("Disabled Action") != null) and all(.path and .role == "push button")' "$RUN_DIR/find-b.json")" \
    "$(jq -c '[.[].name]' "$RUN_DIR/find-b.json")"
  # Negative control: GuiAssert's own spelling is not Agent Harbor's.
  ah_g "$RUN_DIR/find-gb.json" find --role button --json || true
  chk "find --role button (GuiAssert's spelling) finds none of them (negative control)" \
    "$(jq 'all(.[]?; .name != "Login")' "$RUN_DIR/find-gb.json" 2>/dev/null || echo true)"
  expect "find --state enabled" ah_g "$RUN_DIR/find-e.json" find --state enabled --json
  chk "every element found by state enabled has it" \
    "$(jq 'length >= 1 and ([.[] | .states | index("enabled")] | all)' "$RUN_DIR/find-e.json")"
  chk "the disabled button is not among them (negative control)" \
    "$(jq 'all(.role != "push button" or .name != "Disabled Action")' "$RUN_DIR/find-e.json")"
  expect "find --name (substring, any case)" ah_g "$RUN_DIR/find-n.json" find --name "login" --json
  chk "name filter finds Login" "$(jq 'any(.name == "Login")' "$RUN_DIR/find-n.json")"
  row "$SESSION_BACKEND" A2 e2e_linux_find_elements_filters_role_name_and_state "find by role, name and state"
}

scenario_form() {
  # e2e_linux_form_fill_submit_and_status_readback.
  local entry
  # The native test's query and its first result. The password entry is a
  # `password text` (protected), so `--role text` never returns it.
  expect "find --role text --state editable" \
    ah_g "$RUN_DIR/form-entries.json" find --role text --state editable --json
  entry=$(jq -er '.[0].path' "$RUN_DIR/form-entries.json") || entry=""
  chk "the first editable entry is found by role text and state, and is not protected" \
    "$(jq 'length >= 1 and (.[0].states | index("protected") | not)' "$RUN_DIR/form-entries.json" 2>/dev/null || echo false)" \
    "$(jq -c '[.[].name]' "$RUN_DIR/form-entries.json" 2>/dev/null)"
  # Negative control for the focus: move the focus to the password entry
  # first, so focusing the username entry has to move it.
  local pw
  pw=$(node_path '.role? == "password text"') || pw=""
  chk "the password entry is a \"password text\"" "$(bool test -n "$pw")"
  [[ -n "$pw" ]] && ah_g "$RUN_DIR/focus-pw.json" focus "$pw" --json
  expect "desktop focus on it" ah_g "$RUN_DIR/focus.json" focus "$entry" --json
  chk "focus reports success" "$(jq '.success == true' "$RUN_DIR/focus.json" 2>/dev/null || echo false)" \
    "$(tail -1 "$RUN_DIR/focus.json.err" | cut -c1-160)"
  chk "the entry reports focused, and nothing else does" \
    "$(ah_g "$RUN_DIR/focused.json" find --state focused --json && jq --arg p "$entry" '[.[].path] == [$p]' "$RUN_DIR/focused.json")" \
    "$(jq -c '[.[].name]' "$RUN_DIR/focused.json" 2>/dev/null)"
  if ! jq -e '.success == true' "$RUN_DIR/focus.json" >/dev/null 2>&1; then
    # Not the native flow: click into the entry so the rest of the form can
    # still be checked; the focus failure above stays a failed check.
    local eb
    eb=$(jq -er --arg p "$entry" 'first(.[] | select(.path == $p)) | .bounds | map(floor) | @csv' "$RUN_DIR/form-entries.json") &&
      IFS=, read -r ex ey ew eh <<<"$eb" &&
      ah_g "$RUN_DIR/focus-click.json" click --json $((ex + ew / 2)) $((ey + eh / 2))
    sleep 0.3
  fi
  expect "desktop type" ah_g "$RUN_DIR/type.json" type testuser --json
  chk "type reports success and only the length" \
    "$(jq '.success == true and (tostring | contains("testuser") | not)' "$RUN_DIR/type.json")"
  expect "the entry holds the typed text" wait_tree \
    'any(.. | objects; .role? == "text" and ((.value? // .text? // "") | contains("testuser")))'
  local login
  login=$(node_path '.name? == "Login" and (.actions? // [] | length) > 0') || login=""
  # The fixture counts sign-ins ("Status: Logged in <n>") and the pointer
  # scenario has already signed in, so the submit must be seen as the NEXT
  # count, not as any "Logged in" status.
  local before_count want
  ah_g "$RUN_DIR/form-before.json" find --role label --json
  before_count=$(jq -r 'first(.[] | .name // "" | capture("^Status: Logged in (?<n>[0-9]+)$").n) // "0"' \
    "$RUN_DIR/form-before.json" 2>/dev/null || echo 0)
  want="Status: Logged in $((before_count + 1))"
  chk "the status does not read \"$want\" before the submit (negative control)" \
    "$(jq --arg w "$want" 'all(.name != $w)' "$RUN_DIR/form-before.json")"
  expect "desktop action click on Login" ah_g "$RUN_DIR/submit.json" action "$login" click --json
  expect "the status label reads the next sign-in after submit" wait_tree \
    "any(.. | objects; .role? == \"label\" and .name? == \"$want\")"
  # The keyboard focus survives between verbs (GuiAssert keeps the session's
  # seat keyboard; the native flow does not assert it, the Tab only has to
  # succeed): focus the entry again, Tab, and the focus is elsewhere.
  ah_g "$RUN_DIR/focus-again.json" focus "$entry" --json
  expect "desktop key Tab" ah_g "$RUN_DIR/key.json" key Tab --json
  chk "key reports success" "$(jq '.success == true' "$RUN_DIR/key.json")"
  chk "after Tab one element reports focused, and it is not the entry" \
    "$(ah_g "$RUN_DIR/focused-tab.json" find --state focused --json && jq --arg p "$entry" 'length == 1 and .[0].path != $p' "$RUN_DIR/focused-tab.json")" \
    "$(jq -c '[.[].name]' "$RUN_DIR/focused-tab.json" 2>/dev/null)"
  row "$SESSION_BACKEND" A3 e2e_linux_form_fill_submit_and_status_readback "form fill, submit and status readback"
}

scenario_doctor() {
  # e2e_linux_doctor_reports_capabilities.
  expect "desktop doctor --json succeeds" ah_g "$RUN_DIR/doctor.json" doctor --json
  chk "host, executionMode and capabilities present" \
    "$(jq '(.host | length > 0) and (.executionMode | length > 0) and (.capabilities | length >= 1)' "$RUN_DIR/doctor.json")" \
    "$(jq -c '{host, executionMode}' "$RUN_DIR/doctor.json")"
  chk "every entry has a valid state, a requires array, and a reasonCode exactly when not usable (supported or available)" \
    "$(jq 'all(.capabilities[]; (.state | IN("supported","available","degraded","unavailable")) and
            (.requires | type == "array") and
            (if .state | IN("available","supported") then (has("reasonCode") | not) else (.reasonCode | type == "string" and length > 0) end))' "$RUN_DIR/doctor.json")"
  # The native test's rule exactly: a reasonCode on every entry that is not
  # `available` (Computer-Use.md, Capability Discovery).
  chk "every entry that is not available carries a reasonCode, and no available one does" \
    "$(jq 'all(.capabilities[]; if .state == "available" then (has("reasonCode") | not) else (.reasonCode | type == "string" and length > 0) end)' "$RUN_DIR/doctor.json")" \
    "$(jq -c '[.capabilities[] | select((.state != "available") != has("reasonCode")) | .feature]' "$RUN_DIR/doctor.json")"
  chk "the session's tree reading is usable (the zero-touch doctor probe: tree.read available)" \
    "$(jq 'any(.capabilities[]; .feature == "tree.read" and .state == "available")' "$RUN_DIR/doctor.json")"
  chk "tree.read is derived from GuiAssert's tree-read" \
    "$(jq 'any(.capabilities[]; .feature == "tree.read" and any(.requires[]; startswith("guiassert:tree-read@")))' "$RUN_DIR/doctor.json")"
  local f
  for f in tree.read tree.write screenshot recording ocr screen_reader remote_view; do
    chk "doctor reports feature \"$f\" exactly once (Agent Harbor's stable feature keys)" \
      "$(jq --arg f "$f" '[.capabilities[] | select(.feature == $f)] | length == 1' "$RUN_DIR/doctor.json")" \
      "$(jq -c --arg f "$f" '[.capabilities[] | select(.feature == $f) | .state]' "$RUN_DIR/doctor.json")"
  done
  row "$SESSION_BACKEND" A4 e2e_linux_doctor_reports_capabilities "capability report"
}

CANVAS_SCRIPT='
import gi, sys
gi.require_version("Gtk", "3.0")
from gi.repository import Gtk, Pango, PangoCairo, GLib
class CanvasWindow(Gtk.Window):
    def __init__(self):
        super().__init__(title="OCR Test Canvas")
        self.set_default_size(800, 400)
        da = Gtk.DrawingArea()
        da.connect("draw", self.on_draw)
        self.add(da)
        self.show_all()
    def on_draw(self, widget, cr):
        cr.set_source_rgb(1, 1, 1); cr.paint(); cr.set_source_rgb(0, 0, 0)
        layout = PangoCairo.create_layout(cr)
        layout.set_font_description(Pango.FontDescription("Sans Bold 48"))
        layout.set_text("Hello OCR Test", -1); cr.move_to(50, 50); PangoCairo.show_layout(cr, layout)
        layout.set_font_description(Pango.FontDescription("Sans 32"))
        layout.set_text("Agent Harbor Canvas", -1); cr.move_to(50, 150); PangoCairo.show_layout(cr, layout)
win = CanvasWindow()
win.connect("destroy", Gtk.main_quit)
GLib.timeout_add_seconds(120, Gtk.main_quit)
Gtk.main()
'

ocr_words() { jq -r '[.words[]?.text] | join(" ")' "$1"; }

scenario_ocr() {
  # e2e_linux_ocr_extracts_text_from_canvas_fixture.
  # `ah desktop ocr` with no --region or --app reads the session's primary
  # display, as the native verb does (the binding resolves it through
  # `displays`, since guiassert's ocr needs a target).
  ah_g "$RUN_DIR/ocr-before.json" ocr --json || true
  chk "before the canvas, OCR does not read its words (negative control)" \
    "$(ocr_words "$RUN_DIR/ocr-before.json" | grep -qi "Hello" && echo false || echo true)"
  local pid
  if ! launch -- python3 -c "$CANVAS_SCRIPT"; then
    chk "the canvas fixture launches" false "$(tail -1 "$LAST_LAUNCH.err" 2>/dev/null)"
    row "$SESSION_BACKEND" A5 e2e_linux_ocr_extracts_text_from_canvas_fixture "OCR of a canvas-drawn fixture"
    return
  fi
  pid=$LAST_PID
  # `desktop launch` returns once the window is mapped; its first draw can
  # still be pending. One second covers it (a missed draw fails the word
  # check below, it cannot pass it).
  sleep 1
  expect "desktop ocr with no target (the native test's call) succeeds" \
    ah_g "$RUN_DIR/ocr.json" ocr --json
  local text found=0 word
  text=$(ocr_words "$RUN_DIR/ocr.json")
  for word in Hello OCR Test Agent Harbor; do
    grep -qi "$word" <<<"$text" && found=$((found + 1))
  done
  chk "at least 4 of the 5 painted words are read" "$(bool test "$found" -ge 4)" "$found/5"
  expect "desktop ocr --region (the display) succeeds" ah_g "$RUN_DIR/ocr-region.json" ocr --region 0,0,1280,800 --json
  chk "the region OCR of the whole display reads the same words" \
    "$(bool test "$(ocr_words "$RUN_DIR/ocr-region.json" | grep -ci hello)" -ge 1)"
  chk "boxes are in desktop coordinates inside the session display" \
    "$(jq '[.words[] | .bbox | .[0] >= 0 and .[1] >= 0 and .[0] + .[2] <= 1280 and .[1] + .[3] <= 800] | all' "$RUN_DIR/ocr.json")"
  quit_pid "$pid"
  row "$SESSION_BACKEND" A5 e2e_linux_ocr_extracts_text_from_canvas_fixture "OCR of a canvas-drawn fixture"
}

scenario_capture() {
  # e2e_linux_screenshot_recording_pipeline.
  local png="$RUN_DIR/shot.png" mp4="$RUN_DIR/rec.mp4" w h d
  expect "desktop screenshot --json succeeds" ah_g "$RUN_DIR/shot.json" screenshot --json --output "$png"
  w=$(ffprobe -v error -select_streams v:0 -show_entries stream=width -of csv=p=0 "$png" 2>/dev/null || echo 0)
  h=$(ffprobe -v error -select_streams v:0 -show_entries stream=height -of csv=p=0 "$png" 2>/dev/null || echo 0)
  chk "the PNG is the session's display, as the manifest reports" \
    "$(jq --argjson w "${w:-0}" --argjson h "${h:-0}" '$w == 1280 and $h == 800 and (.artifacts[0].dimensions == [$w, $h])' "$RUN_DIR/shot.json")" \
    "${w}x${h}"
  # Negative control: a region capture (x1,y1,x2,y2) is the region's size,
  # not the display's, so the size check above is not met by any PNG.
  local rpng="$RUN_DIR/shot-region.png" rw rh
  expect "desktop screenshot --region succeeds" ah_g "$RUN_DIR/shot-region.json" screenshot --json \
    --region 100,100,400,250 --output "$rpng"
  rw=$(ffprobe -v error -select_streams v:0 -show_entries stream=width -of csv=p=0 "$rpng" 2>/dev/null || echo 0)
  rh=$(ffprobe -v error -select_streams v:0 -show_entries stream=height -of csv=p=0 "$rpng" 2>/dev/null || echo 0)
  chk "a region capture is the region's size (300x150), not the display's (negative control)" \
    "$(bool test "${rw:-0}x${rh:-0}" = 300x150)" "${rw}x${rh}"
  expect "desktop record --duration 3 succeeds" ah_g "$RUN_DIR/rec.json" record --duration 3 --output "$mp4" --json
  d=$(ffprobe -v error -show_entries format=duration -of csv=p=0 "$mp4" 2>/dev/null || echo 0)
  w=$(ffprobe -v error -select_streams v:0 -show_entries stream=width -of csv=p=0 "$mp4" 2>/dev/null || echo 0)
  chk "the MP4 has the display's width and at least 2 s" \
    "$(jq -n --argjson d "${d:-0}" --argjson w "${w:-0}" '$w == 1280 and $d >= 2.0 and $d <= 4.5')" "${w} px, ${d} s"
  chk "the manifest's duration is the measured one" \
    "$(jq --argjson d "${d:-0}" '(.artifacts[0].durationSecs // .artifacts[0].duration_secs // 0) as $m | ($m - $d) | fabs < 0.3' "$RUN_DIR/rec.json")"
  row "$SESSION_BACKEND" A6 e2e_linux_screenshot_recording_pipeline "screenshot and recording pipeline"
}

scenario_fallback() {
  # e2e_linux_visual_fallback_trace_shows_tree_then_ocr: `get-text
  # --fallback --trace` does not exist on either substrate (the native test
  # skips on that). GuiAssert's two stages are checked in its own S9.
  if ah_g "$RUN_DIR/fallback.json" get-text --fallback --trace --json; then
    chk "get-text --fallback --trace exists" true
    row "$SESSION_BACKEND" A8 e2e_linux_visual_fallback_trace_shows_tree_then_ocr "tree-then-OCR fallback trace"
  else
    gap "ah desktop get-text --fallback --trace (no such verb on either substrate)" "$(tail -1 "$RUN_DIR/fallback.json.err")"
    row "$SESSION_BACKEND" A8 e2e_linux_visual_fallback_trace_shows_tree_then_ocr "tree-then-OCR fallback trace" n/a
  fi
}

# ah_s OUT ARGS...: `ah desktop ARGS` on the substrate with no session named.
ah_s() {
  local out=$1
  shift
  env "${AH_ENV[@]}" "$AH" desktop "$@" >"$out" 2>"$out.err"
}

# err_has FILE TEXT: "true" when FILE.err contains TEXT.
err_has() { grep -qF -- "$2" "$1.err" 2>/dev/null && echo true || echo false; }

ffdim() { ffprobe -v error -select_streams v:0 -show_entries "stream=$2" -of csv=p=0 "$1" 2>/dev/null || echo 0; }

# label_count: the fixture's sign-in count ("Status: Logged in <n>"), 0 when
# the status reads anything else.
label_count() {
  ah_g "$RUN_DIR/labels.json" find --role label --json || {
    echo 0
    return
  }
  jq -r 'first(.[] | .name // "" | capture("^Status: Logged in (?<n>[0-9]+)$").n) // "0"' "$RUN_DIR/labels.json"
}

scenario_session_rows() {
  # G1 (session new) and G2 (session list / info), right after `session new`.
  chk "session new reports the session ready on the GuiAssert substrate" \
    "$(jq --arg s "$SESSION" '.id == $s and .state == "ready" and .backend == "guiassert" and .guiassertSession == $s' "$SESSION_JSON")" \
    "$(jq -c '{state, backend, guiassertSession}' "$SESSION_JSON")"
  ga session-info "$SESSION" >"$RUN_DIR/g1-info.json" 2>/dev/null
  chk "GuiAssert runs it: running, on $SESSION_BACKEND, 1280x800" \
    "$(jq --arg b "$SESSION_BACKEND" '.data.session.state == "running" and .data.session.backend == $b and .data.session.displays[0].bounds == [0,0,1280,800]' "$RUN_DIR/g1-info.json")" \
    "$(jq -c '.data.session | {state, backend, d: .displays[0].bounds}' "$RUN_DIR/g1-info.json" 2>/dev/null)"
  chk "its lifecycle host (Agent Harbor's policy) runs" "$(bool still_running "$HOST_PID" "$HOST_START")" "pid $HOST_PID"
  chk "displayHandle comes from Session.env" \
    "$(jq '(.displayHandle | type == "string" and length > 0) and .displayHandle != "unknown-display"' "$SESSION_JSON")" \
    "$(jq -r '.displayHandle' "$SESSION_JSON" | sed 's|.*/||')"
  local n_before n_after
  n_before=$(ga session-list | jq '.data.sessions | length')
  ah_s "$RUN_DIR/g1-dup.json" session new --name "$SESSION_NAME" --json
  chk "the same name again is refused (negative control)" "$(err_has "$RUN_DIR/g1-dup.json" "already in use")" \
    "$(tail -1 "$RUN_DIR/g1-dup.json.err" | cut -c1-120)"
  n_after=$(ga session-list | jq '.data.sessions | length')
  chk "and starts no second GuiAssert session" "$(bool test "$n_before" -eq "$n_after")" "$n_before -> $n_after"
  row "$SESSION_BACKEND" G1 e2e_linux_zero_touch_session_bootstrap "session new"

  expect "session list --json succeeds" ah_s "$RUN_DIR/g2-list.json" session list --json
  chk "the list has the session, ready, joined with GuiAssert's record" \
    "$(jq --arg s "$SESSION" 'any(.sessions[]; .id == $s and .state == "ready" and .guiassert.id == $s)' "$RUN_DIR/g2-list.json")"
  expect "session info by friendly name succeeds" ah_s "$RUN_DIR/g2-info.json" session info "$SESSION_NAME" --json
  chk "the name resolves to the session" "$(jq --arg s "$SESSION" '.id == $s and .state == "ready"' "$RUN_DIR/g2-info.json")" \
    "$(jq -c '{id, state, degradedFeatures}' "$RUN_DIR/g2-info.json")"
  local status=0
  ah_s "$RUN_DIR/g2-none.json" session info "no-such-session-$$" || status=$?
  chk "an unknown session is not found, exit 69 (negative control)" "$(bool test "$status" -eq 69)" "exit $status"
  row "$SESSION_BACKEND" G2 - "session list and info"
}

scenario_record_async() {
  # G4 record-start and G5 record-stop: recording ids, GuiAssert's measured
  # duration.
  local mp4="$RUN_DIR/rec-async-$SESSION_BACKEND.mp4" rid="" d w
  ah_g "$RUN_DIR/g4-none.json" record-stop --json
  chk "record-stop with nothing recording is refused (negative control)" \
    "$(err_has "$RUN_DIR/g4-none.json" "no recording in progress")"
  if ah_g "$RUN_DIR/g4.json" record-start --output "$mp4" --json; then
    rid=$(jq -r '.recordingId' "$RUN_DIR/g4.json")
    chk "record-start reports a recording id in the session" \
      "$(jq --arg s "$SESSION" '.status == "recording" and .sessionId == $s and (.recordingId | length > 0)' "$RUN_DIR/g4.json")"
    chk "GuiAssert lists it as recording" \
      "$(ga --session "$SESSION" recordings | jq --arg r "$rid" 'any(.data.recordings[]; .id == $r and .state == "recording")')"
  else
    chk "record-start succeeds" false "$(tail -1 "$RUN_DIR/g4.json.err" | cut -c1-160)"
  fi
  row "$SESSION_BACKEND" G4 e2e_linux_screenshot_recording_pipeline "record-start"
  sleep 3
  expect "record-stop succeeds" ah_g "$RUN_DIR/g5.json" record-stop --json
  d=$(ffprobe -v error -show_entries format=duration -of csv=p=0 "$mp4" 2>/dev/null || echo 0)
  w=$(ffdim "$mp4" width)
  chk "the MP4 is finalized: the display's width and about 3 s" \
    "$(jq -n --argjson d "${d:-0}" --argjson w "${w:-0}" '$w == 1280 and $d >= 2.0 and $d <= 6.0')" "${w} px, ${d} s"
  chk "the manifest's duration is the measured one" \
    "$(jq --argjson d "${d:-0}" '(.artifacts[0].durationSecs // .artifacts[0].duration_secs // 0) as $m | ($m - $d) | fabs < 0.3' "$RUN_DIR/g5.json" 2>/dev/null || echo false)"
  chk "GuiAssert lists it stopped" \
    "$(ga --session "$SESSION" recordings | jq --arg r "$rid" 'any(.data.recordings[]; .id == $r and .state == "stopped")')"
  row "$SESSION_BACKEND" G5 e2e_linux_screenshot_recording_pipeline "record-stop"
}

SPACER_SCRIPT='
import gi
gi.require_version("Gtk", "3.0")
from gi.repository import Gtk, GLib
win = Gtk.Window(title="Parity Spacer")
win.set_default_size(320, 240)
# Something to see: capture-pass rejects a single-colour frame.
win.add(Gtk.Label(label="Parity spacer: the second tile"))
win.connect("destroy", Gtk.main_quit)
win.show_all()
GLib.timeout_add_seconds(120, Gtk.main_quit)
Gtk.main()
'

# focused_window OUT: the focused window (windows --focused) into OUT; prints
# its width and height.
focused_window() {
  ah_g "$1" windows --focused --json || return 1
  jq -r '"\(.[0].bounds[2] // 0) \(.[0].bounds[3] // 0)"' "$1"
}

scenario_capture_pass() {
  # G6: the plan, settling, frame validation and manifest are Agent
  # Harbor's; the probe (windows), the steps and the capture are GuiAssert's.
  # It runs last on the fixture: it may add a window, which moves the focus.
  local plan="$RUN_DIR/g6-plan.json" content="$RUN_DIR/g6-content" png ww wh spacer=""
  printf '%s' '{"settleMs":300,"routes":[{"name":"start","steps":[]}]}' >"$plan"
  read -r ww wh <<<"$(focused_window "$RUN_DIR/g6-win.json" || echo "0 0")"
  # The size check below tells a window capture from a display capture only
  # when the focused window is smaller than the display. A tiling compositor
  # (linux-sway) gives a single window the whole output, so a second window
  # is opened there: the two tiles are each smaller than the display.
  if [[ "$ww" -ge 1280 && "$wh" -ge 800 ]] && launch -- python3 -c "$SPACER_SCRIPT"; then
    spacer=$LAST_PID
    for _ in $(seq 1 50); do
      read -r ww wh <<<"$(focused_window "$RUN_DIR/g6-win.json" || echo "0 0")"
      [[ "$(jq -r '.[0].title // ""' "$RUN_DIR/g6-win.json")" == "Parity Spacer" && "$ww" -lt 1280 ]] && break
      sleep 0.1
    done
  fi
  chk "the focused window is smaller than the display, so a display capture fails the size check (precondition)" \
    "$(bool test "$ww" -gt 0 -a "$wh" -gt 0 -a "$((ww * wh))" -lt $((1280 * 800)))" \
    "${ww}x${wh}$([[ -n "$spacer" ]] && echo ", beside a second window")"
  expect "capture-pass succeeds" ah_g "$RUN_DIR/g6.json" capture-pass --plan "$plan" --content-dir "$content" --json
  chk "one screen, titled as the focused window" \
    "$(jq --slurpfile w "$RUN_DIR/g6-win.json" '(.screens | length) == 1 and .screens[0].title == $w[0][0].title' "$RUN_DIR/g6.json" 2>/dev/null || echo false)" \
    "$(jq -c '[.screens[]?.title]' "$RUN_DIR/g6.json" 2>/dev/null)"
  png="$content/$(jq -r '.screens[0].src // "none"' "$RUN_DIR/g6.json" 2>/dev/null)"
  chk "the capture is the focused window's size (ffprobe)" \
    "$(bool test "$(ffdim "$png" width)x$(ffdim "$png" height)" = "${ww}x${wh}")" "$(ffdim "$png" width)x$(ffdim "$png" height) vs ${ww}x${wh}"
  chk "the manifest names it" "$(bool test -s "$content/data/captures.json")"
  ah_g "$RUN_DIR/g6-none.json" capture-pass --plan "$plan" --content-dir "$RUN_DIR/g6-none" --session "d-nosuch$$" --json
  chk "a session that does not exist is refused as display-gone, storing nothing (negative control)" \
    "$(jq '.reason == "display-gone"' "$RUN_DIR/g6-none.json" 2>/dev/null || echo false)$(test -e "$RUN_DIR/g6-none/data/captures.json" && echo -stored)"
  [[ -n "$spacer" ]] && quit_pid "$spacer"
  row "$SESSION_BACKEND" G6 - "capture-pass"
}

scenario_run_script() {
  # G7: the script's desktop API reaches the routed verbs over serve.
  local script="$RUN_DIR/g7.js" out="$RUN_DIR/g7-artifacts" want
  cat >"$script" <<'JS'
const buttons = await desktop.findElements({ role: 'push button', name: 'login' });
const login = buttons.find((b) => b.name === 'Login' && (b.actions || []).length > 0) || buttons[0];
await desktop.doAction(login.path, 'click');
const shot = await desktop.screenshot('g7.png');
return { buttons: buttons.length, shot: shot.path };
JS
  want="Status: Logged in $(($(label_count) + 1))"
  chk "the status does not read \"$want\" before the script (negative control)" \
    "$(jq --arg w "$want" 'all(.[]; .name != $w)' "$RUN_DIR/labels.json")"
  expect "run-script succeeds" ah_g "$RUN_DIR/g7.json" run-script "$script" --output-dir "$out" --json
  chk "the script reports success" "$(jq '.success == true and .output.buttons >= 1' "$RUN_DIR/g7.json" 2>/dev/null || echo false)" \
    "$(jq -c '.output // .stderr' "$RUN_DIR/g7.json" 2>/dev/null | cut -c1-160)"
  expect "its click signed in once more" wait_tree "any(.. | objects; .name? == \"$want\")"
  chk "its screenshot is the display (ffprobe)" "$(bool test "$(ffdim "$out/g7.png" width)x$(ffdim "$out/g7.png" height)" = 1280x800)"
  printf '%s' "await desktop.findElements({ xpath: '//button' });" >"$RUN_DIR/g7-bad.js"
  ah_g "$RUN_DIR/g7-bad.json" run-script "$RUN_DIR/g7-bad.js" --output-dir "$out"
  chk "an XPath query is refused with a clear error (negative control)" "$(err_has "$RUN_DIR/g7-bad.json" "XPath is not supported")"
  row "$SESSION_BACKEND" G7 - "run-script"
}

scenario_cadence() {
  # G8: per-character `type` requests with Agent Harbor's timing and
  # corrected typos.
  local entry t0 t1 text=harborline
  ah_g "$RUN_DIR/g8-entries.json" find --role text --state editable --json
  entry=$(jq -er '.[0].path' "$RUN_DIR/g8-entries.json") || entry=""
  expect "clear the entry" ah_g "$RUN_DIR/g8-clear.json" action "$entry" clear --json
  ah_g "$RUN_DIR/g8-bad.json" type --cadence human "$text"
  chk "an invalid --cadence is refused (negative control)" "$(err_has "$RUN_DIR/g8-bad.json" "invalid --cadence")"
  chk "and typed nothing" "$(ah_g "$RUN_DIR/g8-e0.json" element "$entry" --json && jq '((.value // .text // "") | length) == 0' "$RUN_DIR/g8-e0.json")"
  ah_g "$RUN_DIR/g8-focus.json" focus "$entry" --json
  t0=$(date +%s%N)
  expect "type --cadence succeeds" ah_g "$RUN_DIR/g8.json" type --json \
    --cadence '{"target_wpm":120,"jitter":0,"typo_rate":0.3}' "$text"
  t1=$(date +%s%N)
  chk "every character was its own keystroke, typos corrected, text never echoed" \
    "$(jq --arg t "$text" '.data.cadence.length == ($t | length) and .data.cadence.keystrokes == (.data.cadence.length + .data.cadence.typos) and (tostring | contains($t) | not)' "$RUN_DIR/g8.json")" \
    "$(jq -c '.data.cadence' "$RUN_DIR/g8.json")"
  chk "at Agent Harbor's pace (9 gaps of 100 ms at least)" "$(bool test $(((t1 - t0) / 1000000)) -ge 900)" "$(((t1 - t0) / 1000000)) ms"
  expect "the entry holds exactly the text" wait_tree "any(.. | objects; .role? == \"text\" and ((.value? // .text? // \"\") == \"$text\"))"
  row "$SESSION_BACKEND" G8 - "type --cadence"
}

scenario_motion() {
  # G9 click --motion and G10 drag --motion.
  local b x y w h want
  want="Status: Logged in $(($(label_count) + 1))"
  chk "the status does not read \"$want\" before the click (negative control)" \
    "$(jq --arg w "$want" 'all(.[]; .name != $w)' "$RUN_DIR/labels.json")"
  b=$(node_bounds '.name? == "Login" and (.actions? // [] | length) > 0') || b=""
  if [[ -n "$b" ]]; then
    IFS=, read -r x y w h <<<"$b"
    expect "click --motion succeeds" ah_g "$RUN_DIR/g9.json" click --json --motion '{"preset":"quick"}' $((x + w / 2)) $((y + h / 2))
    expect "the curved approach ends in the click on Login" wait_tree "any(.. | objects; .name? == \"$want\")"
  else
    chk "the Login button has bounds" false
  fi
  row "$SESSION_BACKEND" G9 e2e_linux_click_scroll_drag_roundtrip "click --motion"

  ah_g "$RUN_DIR/nb.json" tree --json
  b=$(jq -er '[.. | objects | select(.role? == "slider" and .bounds != null)] | max_by(.bounds[2]) | .bounds | map(floor) | @csv' "$RUN_DIR/nb.json") || b=""
  if [[ -n "$b" ]]; then
    IFS=, read -r x y w h <<<"$b"
    local low='any(.. | objects; (.name? // "") | (capture("^Status: Slider (?<n>[0-9]+)$").n // "999" | tonumber) <= 40)'
    chk "no low slider status before the drag (negative control)" "$(jq "$low | not" "$RUN_DIR/nb.json")"
    expect "drag --motion succeeds" ah_g "$RUN_DIR/g10.json" drag --json --motion '{"preset":"quick","overshoot_rate":0}' \
      --from "$((x + w - 2)),$((y + h / 2))" --to "$((x + w / 5)),$((y + h / 2))"
    chk "it was one drag through a curved path" "$(jq '(.data.input.path | length) >= 3' "$RUN_DIR/g10.json")" \
      "$(jq -c '.data.input.path | length' "$RUN_DIR/g10.json")"
    expect "the drag moves the slider down" wait_tree "$low"
  else
    chk "the slider has bounds" false
  fi
  row "$SESSION_BACKEND" G10 e2e_linux_click_scroll_drag_roundtrip "drag --motion"
}

# --- the sessions --------------------------------------------------------------

IFS=, read -r -a SESSION_LIST <<<"$SESSIONS"
for SESSION_BACKEND in "${SESSION_LIST[@]}"; do
  SESSION_NAME="parity-${SESSION_BACKEND#linux-}-$$"
  SESSION_JSON="$RUN_DIR/session-$SESSION_BACKEND.json"
  say "==> $SESSION_BACKEND: ah desktop session new --name $SESSION_NAME"
  if ! (
    unset WAYLAND_DISPLAY DISPLAY DBUS_SESSION_BUS_ADDRESS AT_SPI_BUS_ADDRESS SWAYSOCK XDG_CURRENT_DESKTOP
    env "${AH_ENV[@]}" GUIASSERT_SESSION_BACKEND="$SESSION_BACKEND" "$AH" desktop session new \
      --name "$SESSION_NAME" --idle-timeout 0 --width 1280 --height 800 --json >"$SESSION_JSON" 2>"$SESSION_JSON.err"
  ); then
    chk "ah desktop session new" false "$(tail -1 "$SESSION_JSON.err" | cut -c1-160)"
    row "$SESSION_BACKEND" G1 e2e_linux_zero_touch_session_bootstrap "session new"
    continue
  fi
  SESSION=$(jq -r '.id' "$SESSION_JSON")
  STARTED_SESSIONS+=("$SESSION")
  HOST_PID=$(jq -r '.pid' "$SESSION_JSON")
  HOST_START=$(proc_start "$HOST_PID")
  (
    # A failing verb is a failed check, never the end of the run.
    set +e
    # The caller's own display must not leak into the verbs: each targets the
    # session through AH_DESKTOP_SESSION.
    unset WAYLAND_DISPLAY DISPLAY DBUS_SESSION_BUS_ADDRESS AT_SPI_BUS_ADDRESS SWAYSOCK XDG_CURRENT_DESKTOP
    scenario_session_rows
    scenario_wait
    if scenario_bootstrap; then
      scenario_pointer
      scenario_find
      scenario_form
      scenario_doctor
      scenario_ocr
      scenario_capture
      scenario_fallback
      scenario_record_async
      scenario_run_script
      scenario_cadence
      scenario_motion
      scenario_capture_pass
    fi
    quit_pid "${FIXTURE_PID:-0}"
  )
  # Teardown (G3, and the zero-touch scenario's A9): `session kill` stops
  # the desktop through GuiAssert and ends the lifecycle host; nothing of the
  # session, and nothing launched into it, is left behind.
  runtime_dir=$(jq -r '.guiassert.env.XDG_RUNTIME_DIR // empty' "$SESSION_JSON")
  ga session-info "$SESSION" >"$RUN_DIR/g3-before.json" 2>/dev/null
  chk "before the kill GuiAssert runs the session (negative control)" "$(jq '.data.session.state == "running"' "$RUN_DIR/g3-before.json")"
  expect "ah desktop session kill succeeds" ah_s "$RUN_DIR/g3.json" session kill "$SESSION_NAME"
  info_status=0
  ga session-info "$SESSION" >/dev/null 2>&1 || info_status=$?
  chk "GuiAssert no longer finds it (exit 3)" "$(bool test "$info_status" -eq 3)" "exit $info_status"
  ah_s "$RUN_DIR/g3-list.json" session list --json
  chk "Agent Harbor no longer lists it" "$(jq --arg s "$SESSION" 'all(.sessions[]; .id != $s)' "$RUN_DIR/g3-list.json")"
  left_host=1
  for _ in $(seq 1 100); do
    still_running "$HOST_PID" "$HOST_START" || {
      left_host=0
      break
    }
    sleep 0.1
  done
  chk "its lifecycle host has exited" "$(bool test "$left_host" -eq 0)"
  row "$SESSION_BACKEND" G3 e2e_linux_zero_touch_session_bootstrap "session kill"
  left=""
  for _ in $(seq 1 100); do
    left=""
    while read -r pid start; do
      still_running "$pid" "$start" && left+=" $pid"
    done < <(cat "$RUN_DIR/pids-$SESSION" 2>/dev/null)
    [[ -z "$left" ]] && break
    sleep 0.1
  done
  chk "every process launched into the session is gone" "$(bool test -z "$left")" "${left:+left:$left}"
  chk "the session's runtime directory is gone" \
    "$(bool test -n "$runtime_dir" -a ! -e "$runtime_dir")" "$(basename "${runtime_dir:-none}")"
  row "$SESSION_BACKEND" A9 e2e_linux_zero_touch_session_bootstrap "session teardown"
done

# --- the native suite, unchanged, for comparison ----------------------------------

# reap_runtime DIR: end every process of this user whose XDG_RUNTIME_DIR is
# DIR or below it (what a native script left running), lazily unmount any FUSE
# mount under DIR (a portal's gvfs), remove DIR, and print what was left.
reap_runtime() {
  local dir=$1 pid n=0 names="" sig found
  # Up to five passes, until one finds nothing: a process a script started in
  # the background can still be coming up when the script exits.
  for _ in 1 2 3 4 5; do
    found=0
    for sig in TERM KILL; do
      for pid in $(pgrep -u "$(id -u)"); do
        if tr '\0' '\n' 2>/dev/null <"/proc/$pid/environ" | grep -q "^XDG_RUNTIME_DIR=$dir"; then
          if [[ $sig == TERM ]]; then
            found=1
            n=$((n + 1))
            names+=" $(cat "/proc/$pid/comm" 2>/dev/null)"
          fi
          kill -"$sig" "$pid" 2>/dev/null
        fi
      done
      ((found)) && sleep 1
    done
    ((found)) || break
  done
  awk -v d="$dir" 'index($5, d) == 1 { print $5 }' /proc/self/mountinfo | sort -r |
    while read -r m; do fusermount -u -z "$m" 2>/dev/null || true; done
  rm -rf --one-file-system -- "$dir"
  ((n == 0)) || printf '%s process(es):%s' "$n" "$names"
}

if ((WITH_NATIVE)); then
  # PARITY_NATIVE_TESTS narrows the list (names without the e2e_linux_ prefix).
  for t in ${PARITY_NATIVE_TESTS:-doctor_reports_capabilities zero_touch_session_bootstrap     click_scroll_drag_roundtrip find_elements_filters_role_name_and_state     form_fill_submit_and_status_readback wait_observes_timer_driven_dialog     ocr_extracts_text_from_canvas_fixture screenshot_recording_pipeline     visual_fallback_trace_shows_tree_then_ocr}; do
    # A short private runtime directory: socket paths under it must fit
    # sun_path (108 bytes), so it cannot live under the run directory.
    xdg=$(mktemp -d /tmp/ahpx-XXXXXX)
    chmod 700 "$xdg"
    out="$RUN_DIR/native-$t.log"
    status=0
    # The native substrate, selected: GuiAssert is the Linux default.
    env -u WAYLAND_DISPLAY -u DISPLAY -u DBUS_SESSION_BUS_ADDRESS -u AT_SPI_BUS_ADDRESS -u SWAYSOCK \
      AH_DESKTOP_SUBSTRATE=native XDG_RUNTIME_DIR="$xdg" \
      timeout 300 "$SCRIPT_DIR/e2e_linux_$t.sh" >"$out" 2>&1 || status=$?
    leaked=$(reap_runtime "$xdg")
    if ((status != 0)); then
      result=fail
    elif grep -q '^SKIP' "$out"; then
      result=skip
    else
      result=pass
    fi
    jq -cn --arg c "e2e_linux_$t" --arg r "$result" --arg o "$(grep -E '^(PASS|FAIL|SKIP|error)' "$out" | tail -1 | cut -c1-200)${leaked:+; left behind after its own cleanup: $leaked}" \
      '{session: "native", id: "N", consumerScenario: $c, scenario: "native e2e script, unchanged",
        result: $r, checks: [], gaps: [], observed: $o}' >>"$ROWS"
    say "PARITY-AH native e2e_linux_$t $(tr '[:lower:]' '[:upper:]' <<<"$result") $(grep -E '^(PASS|FAIL|SKIP|error)' "$out" | tail -1 | cut -c1-120)"
  done
fi

# --- evidence ---------------------------------------------------------------------

GA_VERSION=$(ga version 2>/dev/null | jq -c '.data // null' 2>/dev/null || echo null)
AH_COMMIT=$(git -C "$REPO_ROOT" describe --always --dirty --abbrev=10 2>/dev/null || echo unknown)
mkdir -p "$(dirname "$EVIDENCE")"
jq -s --arg commit "$AH_COMMIT" --argjson ga "$GA_VERSION" --arg at "$(date -u +%Y-%m-%dT%H:%M:%SZ)" \
  --arg kernel "$(uname -r)" --arg arch "$(uname -m)" \
  '{schema: "ah-guiassert-parity/1", milestone: "GS13/GS15 (GuiAssert) / GA5a",
    platform: "linux", arch: $arch, kernel: $kernel, measuredAt: $at,
    agentHarbor: {commit: $commit}, guiassert: $ga, display: [1280, 800],
    rows: .}' "$ROWS" |
  sed -e "s|$REPO_ROOT|<repo>|g" -e "s|$HOME|~|g" >"$EVIDENCE"

FAILED=$(jq -s '[.[] | select(.result == "fail")] | length' "$ROWS")
TOTAL=$(jq -s 'length' "$ROWS")
say "PARITY-AH SUMMARY $((TOTAL - FAILED))/$TOTAL rows not failing; $(jq -s '[.[] | .gaps | length] | add' "$ROWS") gaps; evidence: ${EVIDENCE/#$REPO_ROOT/<repo>}"
say "log: ${LOG_FILE/#$REPO_ROOT/<repo>}"
((FAILED == 0))
