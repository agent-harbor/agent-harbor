#!/usr/bin/env bash
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

# Suite-level guard: no `ah` daemon started by this test run may outlive it.
#
#   check-test-daemons.sh            # report and stop survivors; exit 1 if any
#
# `scripts/run-test-suite.sh` runs it when the suite command has finished,
# before the existing process cleanup (scripts/cleanup-test-processes.sh).
#
# Why. A daemon an `ah` command auto-starts is detached (`setsid()`, no idle
# timeout), so it outlives the test that caused it unless something stops it.
# On 2026-11-05 a shared host had 133 such debug daemons, hours old, each
# polling the host's ZFS; 601 `zfs` processes piled up in uninterruptible
# sleep and the OOM killer took the user's session
# (issues/2026-11-05-leaked-test-daemons-poll-host-zfs-and-melt-the-host.org).
# A daemon now ends by itself when its test home is removed, or when the suite
# that owns it is gone (`specs/Auto-Daemonization.md` § "Test-run binding").
# While the suite still runs, though, a daemon whose test kept its home alive
# (a shared home, a leaked `TempDir`) is not caught by either; this guard is
# what finds it, and it fails the run so the test that left it gets fixed.
#
# Which processes. Only processes of this user whose argv[0] is an `ah`
# executable (`…/ah` or the Nix wrapper's `…/.ah-wrapped`), whose arguments
# run a daemon (`server start` or `daemon serve`), and whose environment
# carries THIS run's identity, `AH_TEST_SUITE_RUN_ID=<id>` exactly
# (/proc/<pid>/environ: the auto-daemonization spawner passes the variable
# on). Paths are never matched: a daemon of another run, another checkout, or
# the developer's own daemon never matches. A daemon a test scrubbed the
# variable from is invisible here; scripts/cleanup-test-processes.sh still
# reclaims those it can attribute by path.
#
# A daemon whose test ended moments ago may still be shutting down, so a
# survivor is reported only after AH_TEST_DAEMON_GRACE_SECONDS (default 35).
# The default covers a whole released shutdown: the binding's one-second poll,
# the graceful sequence's 15 s deadline, and the daemon's own `_exit` 30 s
# after the release (crates/ah-cli/src/daemon/test_run_binding.rs). A shorter
# grace failed a run whose last test removed its home a few seconds before the
# suite ended. The wait ends as soon as no survivor is left, so a clean run
# pays nothing for it.
# Each is printed (pid, start, elapsed, test, AH_HOME, command line), sent
# SIGTERM, and SIGKILL five seconds later if it is still there; a pid whose
# start time changed in the meantime (reused) is left alone.
#
# Linux only: other platforms do not expose another process's environment
# exactly, and the guard exits 0 there.

set -euo pipefail

run_id="${AH_TEST_SUITE_RUN_ID:-}"
grace="${AH_TEST_DAEMON_GRACE_SECONDS:-35}"
[[ "$grace" =~ ^[0-9]+$ ]] || {
  echo "ERROR: AH_TEST_DAEMON_GRACE_SECONDS must be a whole number of seconds" >&2
  exit 2
}
# The same shape scripts/cleanup-test-processes.sh accepts for a run id.
if [[ -z "$run_id" ]]; then
  exit 0
fi
[[ "$run_id" =~ ^[A-Za-z0-9][A-Za-z0-9._-]{0,127}$ ]] || {
  echo "ERROR: AH_TEST_SUITE_RUN_ID is malformed" >&2
  exit 2
}
[[ -d /proc/self ]] || exit 0

# Field 22 (start time in clock ticks) of /proc/<pid>/stat, counted from the
# last `)` because the command name may contain spaces and parentheses.
start_ticks() {
  local stat rest
  stat="$(cat "/proc/$1/stat" 2>/dev/null)" || return 1
  rest=${stat##*) }
  [[ "$rest" != "$stat" ]] || return 1
  # shellcheck disable=SC2086 # word splitting is the point
  set -- $rest
  [[ $# -ge 20 ]] || return 1
  printf '%s\n' "${20}"
}

# Whether <pid> is still the running (not zombie) process that started at
# <ticks>.
running_same() {
  local stat
  [[ "$(start_ticks "$1" 2>/dev/null || true)" == "$2" ]] || return 1
  stat="$(cat "/proc/$1/stat" 2>/dev/null)" || return 1
  [[ "${stat##*) }" != Z* ]]
}

# One environment entry of <pid>, or nothing.
env_of() {
  grep -z -a -m1 "^$2=" "/proc/$1/environ" 2>/dev/null | tr -d '\000' | sed "s/^$2=//" || true
}

# `<pid> <start ticks>` for every daemon of this run that is still running.
survivors() {
  local file pid argv0 args ticks
  # One `grep` over every command line narrows the candidates to processes
  # whose argv mentions an `ah` daemon subcommand; each is then checked
  # exactly. Reading every environment would be ~200 KB per process.
  while IFS= read -r file; do
    pid=${file#/proc/}
    pid=${pid%%/*}
    [[ "$pid" =~ ^[0-9]+$ && "$pid" != "$$" ]] || continue
    [[ -O "/proc/$pid" ]] || continue
    mapfile -d '' -t argv <"/proc/$pid/cmdline" 2>/dev/null || continue
    [[ ${#argv[@]} -ge 3 ]] || continue
    argv0=${argv[0]##*/}
    [[ "$argv0" == ah || "$argv0" == .ah-wrapped ]] || continue
    args=" ${argv[*]:1} "
    [[ "$args" == *" server start "* || "$args" == *" daemon serve "* ]] || continue
    grep -q -z -a -x -F "AH_TEST_SUITE_RUN_ID=$run_id" "/proc/$pid/environ" 2>/dev/null || continue
    ticks="$(start_ticks "$pid")" || continue
    # A zombie has exited; its parent just has not reaped it yet.
    running_same "$pid" "$ticks" || continue
    printf '%s %s\n' "$pid" "$ticks"
  done < <(grep -l -s -a -z -E '^(server|daemon)$' /proc/[0-9]*/cmdline || true)
}

mapfile -t found < <(survivors)
waited=0
while [[ ${#found[@]} -gt 0 && $waited -lt $grace ]]; do
  sleep 1
  waited=$((waited + 1))
  mapfile -t found < <(survivors)
done
[[ ${#found[@]} -gt 0 ]] || exit 0

{
  echo ""
  echo "=========================================================================="
  echo "ERROR: ${#found[@]} ah daemon(s) of this test run (AH_TEST_SUITE_RUN_ID=$run_id)"
  echo "outlived the tests that started them:"
  for row in "${found[@]}"; do
    pid=${row%% *}
    echo ""
    echo "  pid:     $pid"
    echo "  started: $(ps -o lstart= -p "$pid" 2>/dev/null | sed 's/^ *//') (elapsed $(ps -o etime= -p "$pid" 2>/dev/null | tr -d ' '))"
    test_name="$(env_of "$pid" NEXTEST_TEST_NAME)"
    binary_id="$(env_of "$pid" NEXTEST_BINARY_ID)"
    if [[ -n "$test_name$binary_id" ]]; then
      echo "  test:    ${binary_id:-?} ${test_name:-?}"
    fi
    echo "  AH_HOME: $(env_of "$pid" AH_HOME)"
    echo "  command: $(tr '\000' ' ' <"/proc/$pid/cmdline" 2>/dev/null)"
  done
  echo ""
  echo "  A test started a daemon (directly, or through an \`ah\` command that"
  echo "  auto-starts one) and did not stop it, while its home stayed in place."
  echo "  Stop it in the test (crates/ah-cli/tests/common/private_daemon.rs), or"
  echo "  give it a home of its own that the test removes. They are being"
  echo "  stopped now. See scripts/check-test-daemons.sh."
  echo "=========================================================================="
} >&2

# Signal a pid only while it is still the process found above.
signal_if_same() {
  running_same "$2" "$3" || return 0
  kill "-$1" "$2" 2>/dev/null || true
}
for row in "${found[@]}"; do
  signal_if_same TERM "${row%% *}" "${row#* }"
done
for _ in $(seq 1 50); do
  remaining=0
  for row in "${found[@]}"; do
    if running_same "${row%% *}" "${row#* }"; then remaining=1; fi
  done
  [[ $remaining -eq 1 ]] || break
  sleep 0.1
done
for row in "${found[@]}"; do
  signal_if_same KILL "${row%% *}" "${row#* }"
done
exit 1
