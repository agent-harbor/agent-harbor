#!/usr/bin/env bash
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

# Suite-level guard and sweep: no test may leave a private tmux server running
# after the test process that started it is gone.
#
#   check-test-tmux-servers.sh startup   # reclaim leftovers, never fail
#   check-test-tmux-servers.sh exit      # reclaim leftovers, fail if any
#
# `scripts/run-test-suite.sh` runs `startup` before the suite and `exit` when
# it ends, next to the HL14/HL16 guards.
#
# Why. Real-TUI tests drive agents in a private tmux server
# (`crates/ah-cli/tests/common/private_tmux.rs`). A tmux server daemonizes:
# it forks, calls `setsid` and is reparented to init, so it is neither a
# child nor in the process group of the test that started it. A test killed
# by a nextest timeout (SIGTERM, then SIGKILL, to its process group) runs no
# `Drop`, and its server, with the agent in its pane, used to outlive it
# indefinitely. The helper now gives every server an owner watchdog (a job of
# the server that runs `kill-server` within about a second of the test
# process's death); this guard is the check that the watchdog did its work,
# and the sweep that reclaims a server it did not.
#
# Which servers. Only tmux processes owned by this user whose command line
# names a test socket: `-L ahtt-<owner pid>-…`, or a `-S` path whose file name
# is `ahtt-<owner pid>-…` (`test_socket_name` in `private_tmux.rs`; the two
# must change together), and only when no process `<owner pid>` exists any
# more. The operator's default server and every other socket never match, and
# a live test's server never matches, whichever run or checkout it belongs
# to. A reused owner PID makes a leftover look live: it is then missed, never
# wrongly killed.
#
# The servers of other test runs on this host qualify too (they cannot be
# attributed to a run, and a server whose test is dead belongs to no one).
# A test killed just now is still being reclaimed by its own watchdog, so a
# leftover is reported only after it has outlived its owner for
# AH_TEST_TMUX_GRACE_SECONDS (default 5), several watchdog periods.
#
# AH_TEST_TMUX_SOCKET_PREFIX (default `ahtt-`) exists for this script's own
# test, so the stand-in leftovers it creates are invisible to the guards of
# concurrent real runs.

set -euo pipefail

usage() {
  echo "usage: $0 startup|exit" >&2
  exit 2
}

[[ $# -eq 1 ]] || usage
phase="$1"
case "$phase" in
startup | exit) ;;
*) usage ;;
esac

prefix="${AH_TEST_TMUX_SOCKET_PREFIX:-ahtt-}"
grace="${AH_TEST_TMUX_GRACE_SECONDS:-5}"
[[ "$prefix" =~ ^[A-Za-z0-9_-]+$ ]] || {
  echo "ERROR: AH_TEST_TMUX_SOCKET_PREFIX must be a plain socket-name prefix" >&2
  exit 2
}
[[ "$grace" =~ ^[0-9]+$ ]] || {
  echo "ERROR: AH_TEST_TMUX_GRACE_SECONDS must be a whole number of seconds" >&2
  exit 2
}

if ! command -v ps >/dev/null 2>&1; then
  exit 0
fi

# `<pid> <command line>` for every leftover: a tmux process of this user that
# names a test socket whose owner PID is gone.
leftovers() {
  local pid args program owner
  while read -r pid args; do
    [[ "$pid" =~ ^[0-9]+$ && "$pid" != "$$" ]] || continue
    program="${args%% *}"
    # The server keeps the argv of the client that started it (only its
    # `comm` becomes `tmux: server`); clients are `tmux` too.
    [[ "${program##*/}" == "tmux" ]] || continue
    if [[ " $args" =~ (\ -L\ |/)${prefix}([0-9]+)- ]]; then
      owner="${BASH_REMATCH[2]}"
    else
      continue
    fi
    kill -0 "$owner" 2>/dev/null && continue
    printf '%s %s\n' "$pid" "$args"
  done < <(tmux_rows)
}

# `<pid> <command line>` for this user's processes whose program may be tmux.
# Only those reach the loop above. On Linux the candidates come from
# `/proc/<pid>/comm` (`tmux`, or `tmux: server`), read by one `grep`, so only
# their argv is read; `ps` read the argv of all ~2 000 processes (~10 MB) on
# every call, 1.2-1.7s at load ~180 on hms (2026-11-04), twice per wrapper run.
tmux_rows() {
  if [[ -d /proc/self ]]; then
    local match pid args
    while IFS= read -r match; do
      pid=${match#/proc/}
      pid=${pid%%/comm:*}
      # `-O`: owned by this user, as `ps -U` selected.
      [[ -O "/proc/$pid" ]] || continue
      args=$(tr '\000' ' ' <"/proc/$pid/cmdline" 2>/dev/null) || continue
      args=${args% }
      [[ -n "$args" ]] && printf '%s %s\n' "$pid" "$args"
    done < <(grep -s -H -E '^tmux' /proc/[0-9]*/comm)
    return 0
  fi
  ps -o pid=,args= -U "$(id -u)" 2>/dev/null |
    grep -E '^ *[0-9]+ ([^ ]*/)?tmux( |$)' || true
}

mapfile -t found < <(leftovers)
[[ ${#found[@]} -gt 0 ]] || exit 0

# Give the watchdogs of tests killed moments ago their chance first.
waited=0
while [[ ${#found[@]} -gt 0 && $waited -lt $grace ]]; do
  sleep 1
  waited=$((waited + 1))
  mapfile -t found < <(leftovers)
done
[[ ${#found[@]} -gt 0 ]] || exit 0

pids=()
for row in "${found[@]}"; do
  pids+=("${row%% *}")
done

if [[ "$phase" == "startup" ]]; then
  echo "Cleaning stale Agent Harbor test tmux servers: ${pids[*]}" >&2
else
  echo "" >&2
  echo "==========================================================================" >&2
  echo "ERROR: test tmux servers outlived the tests that started them:" >&2
  printf '  %s\n' "${found[@]}" >&2
  echo "" >&2
  echo "  A test started a private tmux server without the owner watchdog of" >&2
  echo "  crates/ah-cli/tests/common/private_tmux.rs (owner_watchdog_args), or" >&2
  echo "  the watchdog failed. They are being stopped now. See" >&2
  echo "  scripts/check-test-tmux-servers.sh." >&2
  echo "==========================================================================" >&2
fi

# SIGTERM makes a tmux server exit and hang up its panes. Re-check each PID
# just before signalling it, so a PID reused meanwhile is left alone.
mapfile -t current < <(leftovers)
for row in "${current[@]+"${current[@]}"}"; do
  pid="${row%% *}"
  for wanted in "${pids[@]}"; do
    if [[ "$pid" == "$wanted" ]]; then
      kill -TERM "$pid" 2>/dev/null || true
      break
    fi
  done
done

[[ "$phase" == "startup" ]] || exit 1
