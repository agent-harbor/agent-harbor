#!/usr/bin/env bash
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

# sweep-leaked-test-processes.sh - kill the test processes a SIGKILLed test
# left behind on a persistent self-hosted runner.
#
# `ah-test-process-tree` tears a test's process tree down when the tree is
# dropped and when the test process is sent SIGTERM/SIGINT/SIGHUP/SIGQUIT,
# which covers cargo-nextest's `slow-timeout` termination. Its own
# documentation names the one case it cannot cover:
#
#   "A test process killed with SIGKILL runs no teardown; whatever it started
#    still carries its marker, which every marker starts with MARKER_PREFIX,
#    so `ps -E -ww -A | grep AH_TEST_PROCESS_TREE_` (macOS; /proc/*/environ on
#    Linux) finds it."
#
# On an ephemeral runner that costs nothing: the machine goes away. On a
# persistent self-hosted runner it costs a core, for as long as the host
# stays up, and the next job's measurements with it. Measured on m3
# (16 CPUs) on 2026-11-24: two orphans of this kind, both
#
#   /bin/sh -c while :; do printf '%065536d' 0 > '.../busy.bin'; done
#
# the busy-loop fixture of `ah-agents`'
# `command_trace_bridge::live_anti_halting` tests, left by the aarch64-darwin
# shards of runs 44948279554 and 45064123773. They had been running 45 h and
# 22 h at 99.6% and 99.7% of a core -- 67 core-hours -- while the host's load
# average stood at 86.90 on 16 CPUs, and the same suite that had passed
# 21194/21194 in 1139 s on 2026-11-20 took 2724 s and lost 42 cells to
# wall-clock budgets.
#
# So the sweep belongs in the job, before it measures anything.
#
# Only processes of the invoking user are considered: both
# `KERN_PROCARGS2` (macOS) and `/proc/<pid>/environ` (Linux) answer for the
# caller's own uid only, which is every process a test of this runner starts.
# A process whose environment cannot be read is never signalled.
#
# AH_LEAKED_PROCESS_MIN_AGE_SECONDS (default 21600, six hours) is the age a
# process must reach before it is taken for a leak. No test in this workspace
# is given more than 900 s by `.config/nextest.toml`, so six hours is far
# outside any live test -- including one belonging to a *concurrent* job on
# the same host, which is why the guard is an age and not a sweep of
# everything marked.

set -uo pipefail

readonly PREFIX=AH_TEST_PROCESS_TREE_
# A marker is `AH_TEST_PROCESS_TREE_<name>_<pid>_<id>_<nanos>=<value>`, so the
# assignment's `=` is part of what is matched. Matching the bare prefix would
# also match any process whose *arguments* merely mention it -- a grep, an
# editor, this script's own shell -- and `ps -E` shows arguments and
# environment in one string.
readonly MARKER_RE='AH_TEST_PROCESS_TREE_[A-Za-z0-9_]+='
min_age=${AH_LEAKED_PROCESS_MIN_AGE_SECONDS:-21600}
dry_run=0

usage() {
  cat <<'USAGE'
usage: sweep-leaked-test-processes.sh [--dry-run] [--min-age-seconds N]

Kills processes of this user carrying an ah-test-process-tree marker that are
older than --min-age-seconds (default 21600). Reports and exits 0 even when it
kills nothing or cannot kill something: a sweep must never fail a job.
USAGE
}

while (($#)); do
  case "$1" in
  --dry-run)
    dry_run=1
    shift
    ;;
  --min-age-seconds)
    min_age=${2:?--min-age-seconds needs a value}
    shift 2
    ;;
  -h | --help)
    usage
    exit 0
    ;;
  *)
    echo "sweep-leaked-test-processes.sh: unknown argument $1" >&2
    usage >&2
    exit 2
    ;;
  esac
done

# `ps` reports elapsed time as [[dd-]hh:]mm:ss.
age_seconds() {
  local elapsed=$1 days=0 hours=0 minutes=0 seconds=0 first second third
  if [[ $elapsed == *-* ]]; then
    days=${elapsed%%-*}
    elapsed=${elapsed#*-}
  fi
  IFS=: read -r first second third <<<"$elapsed"
  if [[ -n ${third:-} ]]; then
    hours=$first minutes=$second seconds=$third
  else
    minutes=$first seconds=${second:-0}
  fi
  echo $((10#${days:-0} * 86400 + 10#${hours:-0} * 3600 + 10#${minutes:-0} * 60 + 10#${seconds:-0}))
}

# The pids of this user's processes that carry a marker.
marked_pids() {
  if [[ $(uname -s) == Darwin ]]; then
    # -E appends the environment KERN_PROCARGS2 returns, which is the same
    # data `ah_test_process_tree::scan` reads, and only for our own uid.
    ps -E -ww -A -o pid=,command= |
      awk -v re="$MARKER_RE" -v self="$$" '$1 != self && $0 ~ re { print $1 }'
  else
    local environ pid
    for environ in /proc/[0-9]*/environ; do
      pid=${environ#/proc/}
      pid=${pid%/environ}
      [[ $pid == "$$" ]] && continue
      grep -qaE "$MARKER_RE" "$environ" 2>/dev/null || continue
      echo "$pid"
    done
  fi
}

own_group=$(ps -o pgid= -p $$ 2>/dev/null | tr -d ' ')
leaked=()
kept=0

while read -r pid; do
  [[ -n $pid ]] || continue
  read -r elapsed group command <<<"$(ps -o etime=,pgid=,command= -p "$pid" 2>/dev/null)"
  [[ -n ${elapsed:-} ]] || continue
  # Never our own group: this script, the shell that runs it and the runner
  # that started that shell all share it.
  [[ $group == "$own_group" ]] && continue
  age=$(age_seconds "$elapsed")
  if ((age < min_age)); then
    kept=$((kept + 1))
    continue
  fi
  leaked+=("$pid")
  printf 'leaked after %ss (pid %s, group %s): %s\n' "$age" "$pid" "$group" "$command"
  # The roots `ah-test-process-tree` spawns lead their own process group, so
  # killing the group reaches what they started. Only a group this process
  # leads is signalled, and never our own.
  if [[ $group == "$pid" && $group != "$own_group" ]]; then
    leaked+=("-$group")
  fi
done < <(marked_pids | sort -u)

if ((kept)); then
  echo "sweep: $kept marked process(es) younger than ${min_age}s left alone"
fi

if ((${#leaked[@]} == 0)); then
  echo "sweep: no leaked test processes older than ${min_age}s"
  exit 0
fi

if ((dry_run)); then
  echo "sweep: --dry-run, nothing signalled"
  exit 0
fi

# Stop everything before killing anything, so nothing forks past the sweep --
# the order `ah_test_process_tree`'s own teardown uses.
for target in "${leaked[@]}"; do
  kill -STOP "$target" 2>/dev/null || true
done
for target in "${leaked[@]}"; do
  kill -KILL "$target" 2>/dev/null || true
done

sleep 1
survivors=0
while read -r pid; do
  [[ -n $pid ]] || continue
  read -r elapsed _ <<<"$(ps -o etime= -p "$pid" 2>/dev/null)"
  [[ -n ${elapsed:-} ]] || continue
  (($(age_seconds "$elapsed") < min_age)) && continue
  survivors=$((survivors + 1))
done < <(marked_pids | sort -u)

if ((survivors)); then
  echo "::warning::the leaked-process sweep could not kill $survivors marked process(es); they are listed above"
else
  echo "sweep: every leaked test process older than ${min_age}s is gone"
fi
exit 0
