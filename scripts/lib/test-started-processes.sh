# shellcheck shell=bash
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# The processes a test script started, stopped later only while each is still
# the process it recorded.
#
# Fleet rule: a test kills only the PIDs it started, never by name, by
# command-line pattern or by parentage (`pkill -f`, `killall`, `pkill -P`). A
# PID alone is not enough either: once its process has exited (it ended, or an
# earlier step stopped it) the PID can name an unrelated process. So each
# record is `<pid> <start identity>`, the identity being what
# scripts/lib/cargo-target-holders.sh's ah_process_start_identity reports (the
# /proc start time, or `lstart` where there is no /proc), and a process is
# signalled only while both still match. A stopped process is forgotten, so a
# later stop-all never signals its PID again.
#
# A process started with `setsid` leads a process group of its own; stopping
# it signals that whole group, which is how a holder that forks (a shell that
# runs `cargo` and then sleeps) is stopped with its children, without
# selecting them by parentage. The group is the one the recorded process
# leads, checked just before it is signalled.
#
# Requires ah_process_start_identity: source cargo-target-holders.sh first.

# One `<pid> <start identity>` entry per recorded process.
ah_started=()

# Record PID $1, a process this script started. A process that is already
# gone is not recorded: there is nothing of it to stop later.
ah_started_record() {
  local pid="$1" identity
  identity="$(ah_process_start_identity "$pid")" || return 0
  ah_started+=("$pid $identity")
}

# Signal the recorded entry $1 (`<pid> <identity>`) with SIGTERM if its PID
# still names that process: its whole group when it leads one, else just it.
# Then reap it if it is this shell's child.
_ah_started_signal() {
  local pid="${1%% *}" identity="${1#* }" now pgid
  now="$(ah_process_start_identity "$pid")" || return 0
  [[ "$now" == "$identity" ]] || return 0
  pgid="$(ps -o pgid= -p "$pid" 2>/dev/null | tr -d '[:space:]')"
  if [[ "$pgid" == "$pid" ]]; then
    kill -TERM -- "-$pid" 2>/dev/null
  else
    kill -TERM "$pid" 2>/dev/null
  fi
  # Reaps a child of this shell; for any other process `wait` fails at once.
  wait "$pid" 2>/dev/null
  return 0
}

# Stop the recorded process with PID $1 and forget it.
ah_started_stop() {
  local pid="$1" entry kept=()
  for entry in "${ah_started[@]}"; do
    if [[ "${entry%% *}" == "$pid" ]]; then
      _ah_started_signal "$entry"
    else
      kept+=("$entry")
    fi
  done
  ah_started=("${kept[@]}")
}

# Stop every recorded process and forget them all.
ah_started_stop_all() {
  local entry
  for entry in "${ah_started[@]}"; do
    _ah_started_signal "$entry"
  done
  ah_started=()
}

# ── Leftovers ─────────────────────────────────────────────────────────────
# A stop reaches a recorded process and the group it leads, nothing else, so
# a child that escaped both (a holder that forks without leading a group)
# would outlive the test unnoticed. To catch that, a script marks its run:
# every process it starts inherits AH_TEST_STARTED_MARKER, a value no other
# run has, and once the script has stopped everything, a process that still
# holds that exact entry is one the run started and failed to stop. Selecting
# by a private environment entry the run set itself is the same check
# PrivateDaemon makes with AH_HOME; it reaches nothing the run did not start.
# (A process started with a cleared environment, `env -i`, would escape it.)
# Linux only: without /proc there is no environment to read, and nothing is
# reported.

# Export this run's marker. Call once, before the script starts anything.
ah_started_mark_run() {
  AH_TEST_STARTED_MARKER="$(basename "$0")-$$-$(date +%s%N)-$RANDOM"
  export AH_TEST_STARTED_MARKER
}

# Print `<pid> <comm>` for each process still holding this run's marker,
# other than this shell, the subshell running this check and its helpers. A
# process that is exiting gets two more passes to go.
ah_started_leftovers() {
  [[ -n "${AH_TEST_STARTED_MARKER:-}" && -r /proc/self/environ ]] || return 0
  local wanted="AH_TEST_STARTED_MARKER=$AH_TEST_STARTED_MARKER" self="$BASHPID" dir pid found attempt entry
  local -a environment
  for attempt in 1 2 3; do
    found=""
    # Bash builtins only inside the loop: a host runs thousands of
    # processes, and a fork per process makes one pass take seconds.
    for dir in /proc/[0-9]*; do
      pid="${dir#/proc/}"
      [[ "$pid" == "$$" || "$pid" == "$self" ]] && continue
      # Another user's environment is unreadable, which reads as no match.
      mapfile -d '' -t environment 2>/dev/null <"$dir/environ" || continue
      for entry in "${environment[@]}"; do
        [[ "$entry" == "$wanted" ]] || continue
        # This check's own helpers (`cat` below) are children of this subshell.
        [[ "$(_ah_started_ppid "$pid")" == "$self" ]] && break
        found+="$pid $(cat "$dir/comm" 2>/dev/null)"$'\n'
        break
      done
    done
    [[ -n "$found" ]] || return 0
    ((attempt < 3)) && sleep 0.5
  done
  printf '%s' "$found"
}

# The parent PID of $1, from /proc (empty if it is gone).
_ah_started_ppid() {
  local stat rest
  local -a fields
  read -r stat 2>/dev/null <"/proc/$1/stat" || return 0
  rest="${stat##*) }"
  read -r -a fields <<<"$rest"
  printf '%s\n' "${fields[1]:-}"
}

# The final case of a marked run: stop what is recorded, then report (through
# the script's `check NAME OK DETAIL`) whether anything the run started is
# still running, and stop those too, by the PIDs just found, so a failing run
# does not leak them either.
ah_started_check_no_leftovers() {
  local leftovers pid
  ah_started_stop_all
  leftovers="$(ah_started_leftovers)"
  if [[ -z "$leftovers" ]]; then
    check "the_test_leaves_none_of_its_processes_running" yes ""
    return 0
  fi
  check "the_test_leaves_none_of_its_processes_running" no \
    "still running after the last stop: $(tr '\n' ';' <<<"$leftovers")"
  while read -r pid _; do
    [[ -n "$pid" ]] && kill -TERM "$pid" 2>/dev/null
  done <<<"$leftovers"
  return 0
}
