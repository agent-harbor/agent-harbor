# shellcheck shell=bash
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# A bound on a whole run, and a record of who holds a run lock, for the two
# deleting cargo-target scripts (specs/Cargo-Target-Lifetime.md CTL-AREQ11):
#
#   * scripts/sweep-cargo-target-lru.sh   one sweep per root
#                                         (`<root>/.lru-sweep/lock`)
#   * scripts/prune-cargo-target-units.sh one prune per target dir
#                                         (`<target>/.unit-prune/lock`), and
#                                         while pruning a profile, that
#                                         profile's `.cargo-lock`, the lock
#                                         Cargo takes for a whole build
#
# Each takes its run lock with flock(1) and skips when it is taken. So a run
# that hangs must not keep its locks: on m3 a sweep held its lock from
# 2026-11-15 to 2026-11-21, and every sweep in between only logged that
# another one held it (the mechanism is at ah_split_lines in
# cargo-target-holders.sh). A pruner that hung the same way would also hold a
# `.cargo-lock`, and every build into that target dir would wait for it.
#
# Source after scripts/lib/cargo-target-holders.sh (ah_process_start_identity).
# Provides:
#
#   ah_run_bounded NAME MAX_SECONDS LOCK_FILE CMD...
#       Unless this process is already the bounded run of NAME, run CMD (the
#       script again, with the arguments the run needs) under timeout(1) and
#       exit with its status; return 0 when the caller is the run itself, or
#       when the run cannot or need not be bounded (said on stdout).
#   ah_run_lock_take NAME LOCK_FILE RECORD [NOUN]
#       Take the run lock on fd 9 and write RECORD, or report who holds it and
#       exit (0, or AH_EXIT_LOCK_STALE). NOUN names a run in the messages
#       ("another NOUN holds ..."; default "run"). The caller removes RECORD on exit
#       with ah_run_lock_drop_record.
#   ah_run_lock_drop_record
#   ah_test_self_deadlock FIFO
#       A test hook: hang the way the m3 sweep did.
#
# No here-string anywhere in here (see ah_split_lines).

# The status of a run cut off by its bound (timeout(1)'s own), and of one that
# found its lock held past its holder's bound (EX_TEMPFAIL, as when holders
# cannot be seen): nothing, or not everything, was done this time, and a
# scheduled run must not read that as "nothing to do".
AH_EXIT_RUN_TIMED_OUT=124
AH_EXIT_LOCK_STALE=75
# A run past its bound gets SIGTERM, and SIGKILL this much later if it is
# still there (timeout(1)'s --kill-after).
AH_RUN_KILL_GRACE_SECONDS=30
# How long a run may hold its lock before a later run reports it as stale:
# its own bound plus the grace and some slack when it is bounded, and this
# when it is not (no timeout(1), or a bound of 0).
AH_STALE_LOCK_SLACK_SECONDS=60
AH_STALE_LOCK_UNBOUNDED_SECONDS=21600

# Set by ah_run_bounded: 1 in the bounded run itself.
_ah_run_is_bounded=0
_ah_run_max_seconds=0

# The pids that have FILE open, for messages: lsof, bounded, or "?".
ah_run_lock_file_holders() {
  local pids="" bound=()
  command -v timeout >/dev/null 2>&1 && bound=(timeout 30)
  if command -v lsof >/dev/null 2>&1; then
    pids="$("${bound[@]}" lsof -t -- "$1" 2>/dev/null | tr '\n' ' ')" || true
  fi
  pids="${pids% }"
  printf '%s\n' "${pids:-?}"
}

# The bound on the whole run. The run proper is the script again under
# timeout(1), which after MAX_SECONDS sends SIGTERM, and SIGKILL
# AH_RUN_KILL_GRACE_SECONDS later, to the run AND everything it started:
# timeout puts itself and its child in a process group of their own and
# signals the whole group. That matters, because a lock taken with flock is
# held by an open file description, which every subshell and child inherits
# -- on m3 the stuck process holding the lock was a command substitution of
# the sweep, not the sweep itself. Stopping either script at any point is
# safe: the sweep renames a dir out of the namespace before deleting it (the
# next sweep removes what a stopped one left, `.evicting-*`), and the pruner
# removes a unit's fingerprint before the rest of it, so Cargo trusts nothing
# a stopped prune half-removed.
#
# The calling process only waits, so it holds no lock, and reports a cut-off
# run. A signal it receives is passed on to timeout(1), which passes it to the
# run: in its own process group, the run would not see a Ctrl-C otherwise.
# The marker (AH_CARGO_TARGET_BOUNDED_RUN=NAME) is unset at once in the run,
# so a script it starts in turn is bounded again.
ah_run_bounded() {
  local name="$1" max_seconds="$2" lock_file="$3" started timed_pid run_status
  shift 3
  _ah_run_max_seconds="$max_seconds"
  if [[ "${AH_CARGO_TARGET_BOUNDED_RUN:-}" == "$name" ]]; then
    unset AH_CARGO_TARGET_BOUNDED_RUN
    _ah_run_is_bounded=1
    return 0
  fi
  ((max_seconds > 0)) || return 0
  if ! command -v timeout >/dev/null 2>&1; then
    echo "$name: timeout(1) not found, so this run is not time-bounded; a later run still reports it if it holds its lock past ${AH_STALE_LOCK_UNBOUNDED_SECONDS}s"
    return 0
  fi
  started=$SECONDS
  AH_CARGO_TARGET_BOUNDED_RUN="$name" timeout --kill-after="$AH_RUN_KILL_GRACE_SECONDS" \
    "$max_seconds" "$@" &
  timed_pid=$!
  # shellcheck disable=SC2064 # the pid is fixed now
  trap "kill -TERM $timed_pid 2>/dev/null || true" INT TERM HUP
  # `wait` returns early when a trapped signal arrives; wait again until the
  # run has gone, then read its status (bash keeps it for a reaped child).
  while kill -0 "$timed_pid" 2>/dev/null; do wait "$timed_pid" || true; done
  run_status=0
  wait "$timed_pid" || run_status=$?
  trap - INT TERM HUP
  if ((run_status == 124 || run_status == 137)) && ((SECONDS - started >= max_seconds)); then
    echo "$name: the run exceeded its bound of ${max_seconds}s; timeout(1) stopped it and everything it started"
    if [[ -n "$lock_file" && -e "$lock_file" ]] && ! flock -n "$lock_file" true 2>/dev/null; then
      # A process stuck in the kernel outlives even SIGKILL until its call
      # returns. Nothing more can be done from here; say so.
      echo "$name: WARNING: $lock_file is still held after that, by pid(s) $(ah_run_lock_file_holders "$lock_file"); the next run reports it as stale once it is past its bound" >&2
    elif [[ -n "$lock_file" ]]; then
      echo "$name: $lock_file released"
    fi
    exit "$AH_EXIT_RUN_TIMED_OUT"
  fi
  exit "$run_status"
}

# ── The run lock, and who holds it ────────────────────────────────────────
# The holder writes RECORD as soon as it has the lock: its pid, its start
# identity (ah_process_start_identity, so a reused pid is not taken for it),
# when it took the lock, and how long it may hold it (`bound`, in seconds). A
# run that finds the lock taken reads it, and when the holder is past its
# bound says so loudly and exits AH_EXIT_LOCK_STALE -- it never stops the
# holder: a run may be deleting tens of GB, and what a hung one needs is for
# someone to look at it. A holder that is gone has released the lock already
# (flock), so the record of a stopped run is history, and the next holder
# overwrites it.
_ah_rl_name=""
_ah_rl_lock=""
_ah_rl_record=""
_ah_rl_noun=run

# Read the record into _rec_pid, _rec_start, _rec_acquired and _rec_bound;
# false when there is none or it is malformed.
_ah_run_lock_read_record() {
  local line
  _rec_pid="" _rec_start="" _rec_acquired="" _rec_bound=""
  [[ -f "$_ah_rl_record" ]] || return 1
  while IFS= read -r line || [[ -n "$line" ]]; do
    case "$line" in
    pid=*) _rec_pid="${line#pid=}" ;;
    start=*) _rec_start="${line#start=}" ;;
    acquired=*) _rec_acquired="${line#acquired=}" ;;
    bound=*) _rec_bound="${line#bound=}" ;;
    esac
  done <"$_ah_rl_record" 2>/dev/null || return 1
  [[ "$_rec_pid" =~ ^[0-9]+$ && "$_rec_acquired" =~ ^[0-9]+$ && "$_rec_bound" =~ ^[0-9]+$ ]]
}

# The lock is taken. Say by whom, and exit: 0 for an ordinary overlap,
# AH_EXIT_LOCK_STALE when the holder is past its bound.
_ah_run_lock_report_held() {
  local age alive=0 first_record current _rec_pid _rec_start _rec_acquired _rec_bound
  # This run's own fd on the lock file goes first, or it, and every child
  # that inherits it, would be named among the holders below.
  exec 9>&-
  while :; do
    if ! _ah_run_lock_read_record; then
      echo "$_ah_rl_name: another $_ah_rl_noun holds $_ah_rl_lock (no holder record: one from before records were written?); skipping"
      exit 0
    fi
    alive=0
    current="$(ah_process_start_identity "$_rec_pid")" &&
      [[ -z "$_rec_start" || "$current" == "$_rec_start" ]] && alive=1
    ((alive)) && break
    # The recorded holder is gone. Either a new holder took the lock a moment
    # ago and has not written its record yet, or something the old holder
    # started still has the lock fd open. Give the first case a moment.
    first_record="$_rec_pid $_rec_acquired"
    sleep 2
    if flock -n "$_ah_rl_lock" true 2>/dev/null; then
      echo "$_ah_rl_name: another $_ah_rl_noun held $_ah_rl_lock a moment ago (pid $_rec_pid); skipping"
      exit 0
    fi
    _ah_run_lock_read_record || true
    [[ "$_rec_pid $_rec_acquired" == "$first_record" ]] && break
  done
  age=$(($(date +%s) - _rec_acquired))
  if ((age <= _rec_bound)); then
    echo "$_ah_rl_name: another $_ah_rl_noun holds $_ah_rl_lock (pid $_rec_pid, for ${age}s); skipping"
    exit 0
  fi
  {
    echo "$_ah_rl_name: STALE LOCK: $_ah_rl_lock has been held since $(date -d "@$_rec_acquired" '+%F %T %z') (${age}s, past the holder's ${_rec_bound}s bound)."
    if ((alive)); then
      echo "  The holder, pid $_rec_pid (started ${_rec_start:-?}), is still running: it is probably hung."
    else
      echo "  The recorded holder, pid $_rec_pid, has exited, but the lock is still held -- by a process that inherited it: pid(s) $(ah_run_lock_file_holders "$_ah_rl_lock")."
    fi
    echo "  Nothing was done, and no run can start until the lock is released. It is NOT stopped automatically:"
    echo "  inspect it (lsof -p PID; sample PID on macOS, /proc/PID/stack on Linux), then stop it and its children by PID."
  } >&2
  exit "$AH_EXIT_LOCK_STALE"
}

ah_run_lock_take() {
  local start bound tmp
  _ah_rl_name="$1" _ah_rl_lock="$2" _ah_rl_record="$3" _ah_rl_noun="${4:-run}"
  if ((_ah_run_is_bounded)); then
    bound=$((_ah_run_max_seconds + AH_RUN_KILL_GRACE_SECONDS + AH_STALE_LOCK_SLACK_SECONDS))
  else
    bound=$AH_STALE_LOCK_UNBOUNDED_SECONDS
  fi
  # Read before the lock is taken, so the record follows the lock at once:
  # with lsof as its backend, ah_process_start_identity runs ps(1).
  start="$(ah_process_start_identity "$$")" || start=""
  exec 9>>"$_ah_rl_lock"
  flock -n 9 || _ah_run_lock_report_held
  tmp="$_ah_rl_record.tmp.$$"
  if ! { printf 'pid=%s\nstart=%s\nacquired=%s\nbound=%s\n' "$$" "$start" "$(date +%s)" "$bound" >"$tmp" &&
    mv -f "$tmp" "$_ah_rl_record"; }; then
    echo "$_ah_rl_name: could not write $_ah_rl_record; a later run cannot tell how long this one has held the lock" >&2
  fi
  return 0
}

# Remove the record on the way out, if it is still this run's.
ah_run_lock_drop_record() {
  local line
  [[ -n "$_ah_rl_record" && -f "$_ah_rl_record" ]] || return 0
  IFS= read -r line <"$_ah_rl_record" || return 0
  [[ "$line" == "pid=$$" ]] && rm -f "$_ah_rl_record"
  return 0
}

# Test hook: hang the way the m3 sweep did. A command substitution's subshell
# -- which inherits every lock fd -- opens both ends of FIFO and writes more
# into it than it holds, with no children, while this shell waits to read its
# output. Callers allow it only under a throwaway root
# (ah_cargo_target_root_allowed_under_test_hooks).
ah_test_self_deadlock() {
  rm -f -- "$1"
  mkfifo -- "$1"
  : "$(exec 3<>"$1" && printf '%*s' 1048576 '' >&3)"
}
