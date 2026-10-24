#!/usr/bin/env bash
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# run_linux_computer_use_suite
# ----------------------------
# Agent Harbor's Linux computer-use suite (tests/computer-use/e2e_linux_*),
# run as a user runs `ah desktop`: GuiAssert's verification
# e2e_ah_computer_use_suite_on_guiassert_backend (its ledger, GS15) and this
# repository's GA5a. Each in-scope script asserts Agent Harbor's documented
# desktop contract on whichever substrate `ah desktop` selects
# (support/linux_desktop_lib.sh).
#
#   --substrate default (the default): no --substrate flag and no
#       AH_DESKTOP_SUBSTRATE, so the platform default runs. The suite first
#       checks that the default IS GuiAssert on Linux (`ah desktop doctor
#       --json` reports `substrate: guiassert`), then runs every in-scope
#       script once per GuiAssert session backend in --sessions (each script
#       starts its own private GuiAssert session; GUIASSERT_SESSION_BACKEND
#       picks the backend, a GuiAssert variable only this harness sets).
#       Every in-scope script must PASS; a SKIP fails the run, except the one
#       listed in EXPECTED_SKIPS, whose verb Agent Harbor does not have yet.
#   --substrate native: the opt-out, AH_DESKTOP_SUBSTRATE=native, once. The
#       native scripts then keep their own preconditions and may SKIP (no
#       Appium); FAILs are reported and fail the run.
#
# Every script runs in a private XDG_RUNTIME_DIR; whatever a script leaves
# running there after its own cleanup is ended, and the script is marked
# FAIL ("left behind"), so a leak never passes.
#
# Out of scope (not run; each pins AH_DESKTOP_SUBSTRATE=native itself where
# it drives a routed verb), per GuiAssert GS13's classification:
#   remote_view_start_stop_preserves_session_identity   remote view is Agent
#     Harbor's own surface (wayvnc/noVNC/RustDesk providers), not delegated
#     to GuiAssert (GS13 X1).
#   isolated_session_rustdesk_click_roundtrip   the RustDesk stack; the script
#     skips unconditionally on every substrate (GS13 X1; GuiAssert GS10:
#     RustDesk BLOCKED).
#   orca_form_labels_required_state_and_alerts, orca_read_all_matches_golden_transcript,
#   speech_dispatcher_module_emits_ndjson, appium_and_orca_run_concurrently_without_loss
#     screen-reader speech capture is not in this initiative (GS13 X2).
#   appium_backend_attaches_to_gtk_fixture   tests the native Appium backend
#     itself; GuiAssert reads the same AT-SPI tree with no Appium, which the
#     in-scope find and zero-touch scripts cover (GS13 X5).
#   agent_owned_profile_persists_login_without_profile_transfer   browser
#     profiles are Agent Harbor policy with no desktop verb (GS13 X4).
# Back in scope since GS13 (their verbs are routed in GA5a): the MCP roundtrip
# (GS13 X3) and run-script (GS13 X4).
#
# Usage: tests/computer-use/run_linux_computer_use_suite.sh
#          [--substrate default|native] [--sessions linux-sway,linux-xvfb]
#          [--only name,name]   (names without the e2e_linux_ prefix)
#
# Needs no AgentHarborFS, snapshot, branch or database. Run it inside the Nix
# dev shell (guiassert, python3 with GTK, jq, ffprobe and node come from
# there).

set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd "$SCRIPT_DIR/../.." && pwd)"
# shellcheck source=support/linux_desktop_lib.sh
source "$SCRIPT_DIR/support/linux_desktop_lib.sh"

if [[ "$(uname -s)" != "Linux" ]]; then
  echo "FAIL: run_linux_computer_use_suite requires Linux" >&2
  exit 1
fi

IN_SCOPE=(
  doctor_reports_capabilities
  zero_touch_session_bootstrap
  click_scroll_drag_roundtrip
  find_elements_filters_role_name_and_state
  form_fill_submit_and_status_readback
  wait_observes_timer_driven_dialog
  ocr_extracts_text_from_canvas_fixture
  screenshot_recording_pipeline
  mcp_roundtrip_matches_cli_tree_output
  run_script_stdin_roundtrip_with_artifacts
  visual_fallback_trace_shows_tree_then_ocr
)
# `ah desktop get-text --fallback --trace` exists on neither substrate (GA5a,
# recorded open): its script skips until Agent Harbor has the verb.
EXPECTED_SKIPS=(visual_fallback_trace_shows_tree_then_ocr)

SUBSTRATE=default
SESSIONS="linux-sway,linux-xvfb"
ONLY=""
while [[ $# -gt 0 ]]; do
  case "$1" in
  --substrate)
    SUBSTRATE=$2
    shift 2
    ;;
  --sessions)
    SESSIONS=$2
    shift 2
    ;;
  --only)
    ONLY=$2
    shift 2
    ;;
  *)
    echo "unknown argument: $1" >&2
    exit 2
    ;;
  esac
done
case "$SUBSTRATE" in
default | native) ;;
*)
  echo "--substrate must be default or native" >&2
  exit 2
  ;;
esac

SCRIPTS=("${IN_SCOPE[@]}")
if [[ -n "$ONLY" ]]; then
  IFS=, read -r -a SCRIPTS <<<"$ONLY"
  for t in "${SCRIPTS[@]}"; do
    [[ " ${IN_SCOPE[*]} " == *" $t "* ]] || {
      echo "--only: $t is not an in-scope script" >&2
      exit 2
    }
  done
fi

for cmd in cargo jq; do
  command -v "$cmd" >/dev/null 2>&1 || {
    echo "FAIL: missing required Nix-managed command: $cmd" >&2
    exit 1
  }
done

cu_run_dir suite || {
  echo "FAIL: could not create the run directory" >&2
  exit 1
}
SUMMARY="$CU_RUN_DIR/summary.tsv"
: >"$SUMMARY"

echo "==> building ah-cli"
cu_build_ah || {
  echo "FAIL: failed to build ah-cli" >&2
  exit 1
}

# The selection the suite runs under: the default must be GuiAssert here.
unset AH_DESKTOP_SUBSTRATE
if [[ "$SUBSTRATE" == default ]]; then
  cu_detect_substrate || {
    echo "FAIL: could not read the default desktop substrate" >&2
    exit 1
  }
  if [[ "$CU_SUBSTRATE" != guiassert ]]; then
    echo "FAIL: the Linux default desktop substrate is $CU_SUBSTRATE, not guiassert" >&2
    exit 1
  fi
  IFS=, read -r -a SESSION_LIST <<<"$SESSIONS"
else
  export AH_DESKTOP_SUBSTRATE=native
  cu_detect_substrate && [[ "$CU_SUBSTRATE" == native ]] || {
    echo "FAIL: AH_DESKTOP_SUBSTRATE=native does not select the native substrate" >&2
    exit 1
  }
  SESSION_LIST=(native)
fi
unset CU_SUBSTRATE

# reap_runtime DIR: end every process of this user whose XDG_RUNTIME_DIR is
# DIR or below it (what a script left running), lazily unmount any FUSE
# mount under DIR (a portal's gvfs), remove DIR, and print what was left.
reap_runtime() {
  local dir=$1 pid n=0 names="" sig found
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

FAILED=0
for session in "${SESSION_LIST[@]}"; do
  for t in "${SCRIPTS[@]}"; do
    out="$CU_RUN_DIR/$session-$t.log"
    # A short private runtime directory: socket paths under it must fit
    # sun_path (108 bytes).
    xdg=$(mktemp -d /tmp/ahcu-XXXXXX)
    chmod 700 "$xdg"
    status=0
    started=$(date +%s)
    if [[ "$session" == native ]]; then
      env -u WAYLAND_DISPLAY -u DISPLAY -u DBUS_SESSION_BUS_ADDRESS -u AT_SPI_BUS_ADDRESS -u SWAYSOCK \
        -u GUIASSERT_SESSION_BACKEND AH_DESKTOP_SUBSTRATE=native XDG_RUNTIME_DIR="$xdg" \
        timeout 600 "$SCRIPT_DIR/e2e_linux_$t.sh" >"$out" 2>&1 || status=$?
    else
      env -u WAYLAND_DISPLAY -u DISPLAY -u DBUS_SESSION_BUS_ADDRESS -u AT_SPI_BUS_ADDRESS -u SWAYSOCK \
        -u AH_DESKTOP_SUBSTRATE GUIASSERT_SESSION_BACKEND="$session" XDG_RUNTIME_DIR="$xdg" \
        timeout 600 "$SCRIPT_DIR/e2e_linux_$t.sh" >"$out" 2>&1 || status=$?
    fi
    leaked=$(reap_runtime "$xdg")
    last=$(grep -E '^(PASS|FAIL|SKIP|error)' "$out" | tail -1 | cut -c1-200)
    if [[ -n "$leaked" ]]; then
      result=FAIL
      last="left behind after its own cleanup: $leaked; $last"
    elif ((status != 0)); then
      result=FAIL
    elif grep -q '^SKIP' "$out"; then
      result=SKIP
      if [[ "$session" != native && " ${EXPECTED_SKIPS[*]} " != *" $t "* ]]; then
        # On GuiAssert every in-scope script runs: a skip is a failure.
        result=FAIL
        last="unexpected skip: $last"
      fi
    else
      result=PASS
    fi
    [[ "$result" == FAIL ]] && FAILED=$((FAILED + 1))
    printf '%s\t%s\t%s\t%ss\t%s\n' "$session" "e2e_linux_$t" "$result" "$(($(date +%s) - started))" "$last" |
      tee -a "$SUMMARY"
  done
done

TOTAL=$(wc -l <"$SUMMARY")
echo "SUITE ($SUBSTRATE substrate, sessions: ${SESSION_LIST[*]}): $((TOTAL - FAILED))/$TOTAL not failing; logs: ${CU_RUN_DIR/#$REPO_ROOT/<repo>}"
((FAILED == 0))
