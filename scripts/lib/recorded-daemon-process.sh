#!/usr/bin/env bash
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# Record the PID of a daemon a dev script launched, and stop it later only
# while it is still that very process. Sourced by the start/stop scripts of the
# AH filesystem snapshots daemon (scripts/ and legacy/scripts/) and by
# scripts/kill-worktree-ah-fs-snapshots-daemons.sh.
#
# Fleet rule: a script, and any helper's cleanup, kills only the PIDs it
# started itself, never by name or command-line pattern (`pkill -f`,
# `killall`). The snapshot daemon is per worktree and every sibling worktree
# runs its own, so a name match tears down daemons this checkout never
# started. A record is the only identity the stop side trusts.
#
# A record is one line, `<pid> <start time>`. The start time is spelled the way
# scripts/lib/cargo-target-holders.sh's ah_process_start_identity spells it:
# field 22 of /proc/<pid>/stat (clock ticks since boot) where there is a /proc,
# else `ps -o lstart=` in the C locale and in UTC, marked ` UTC` (see ps(1):
# `lstart` is the full date and time the process started). /proc is preferred
# because lstart on Linux is derived from the wall clock at boot, which moves
# when NTP steps the clock, and because lstart depends on the locale and TZ of
# whoever runs ps -- the start script may run under sudo and the stop script
# not. A PID is reused once its process is gone; the pair is not, so a record
# whose PID now names a different process is stale and is left alone. (That
# library is not sourced here: it declares associative arrays, which the
# macOS /bin/bash cannot parse, and carries a holder-scan backend these
# scripts do not need.)
#
# The daemon usually runs as root (it is launched through sudo or
# `systemd-run --system`). Reading its start time needs no privilege, because
# ps reports every user's processes. Signalling it does, so ahfsd_signal falls
# back to `sudo -n kill`: the callers obtain sudo credentials up front, the
# same way they do for every other privileged step. The record files may be
# root-owned when the start script itself ran under sudo, so reads, writes and
# removals fall back to `sudo -n` the same way.
#
# Root never trusts, reads or writes a record the developer could have
# written or redirected. When the scripts run as root (the root-owned copies
# the agent-iteration sudoers drop-in names run them without a password, for
# any process running as the developer), their records live in a root-owned
# state directory (ahfsd_record_base), and the record helpers below do any
# file operation in a directory that is not root-owned as the developer
# (ah_run_as_real_user), never as root: a FIFO or a symlink planted at a
# record's name then leads only where the developer could go anyway.
# (specs/Privileged-Session-Prerequisites.md: a caller-selected or
# developer-writable artifact never steers host root.)

# ah_run_as_real_user, ah_root_owned_dir_chain_ok, ah_prepare_root_state_dir.
if ! declare -F ah_prepare_root_state_dir >/dev/null 2>&1; then
  # shellcheck source=root-owned-install.sh
  source "$(dirname "${BASH_SOURCE[0]}")/root-owned-install.sh"
fi

# Succeed when FILE sits directly in a directory that only root can write:
# the directory's physical path is the one given (no symlink on the way that
# someone could repoint) and it passes ah_root_owned_dir_chain_ok.
ahfsd_in_root_owned_dir() {
  local dir="${1%/*}"
  [ -n "$dir" ] || dir="/"
  [ "$(cd -P -- "$dir" 2>/dev/null && pwd -P)" = "$dir" ] || return 1
  ah_root_owned_dir_chain_ok "$dir"
}

# ahfsd_record_base SOCKET_PATH [find]: print the prefix of this worktree's
# launch records (<prefix>.launched, .children, .unit, .launch-pid).
#
# As root: "<root state dir>/daemon", the directory created and checked
# (ah_prepare_root_state_dir). The directory is AH_ITERATION_STATE_DIR when
# the root-owned wrapper pinned it, else the workspace's
# (ah_root_state_dir_for_workspace, the workspace identifier being the
# directory the socket is in). Fails, with a message, when it cannot be
# prepared: root then has nowhere safe to keep a record.
#
# Otherwise SOCKET_PATH: the developer's own records, next to the socket.
# With `find`, the root state directory's prefix instead when that directory
# is root-owned and holds the live launch record, or, with no launch or
# children record next to the socket, a non-empty children record: so that an
# unprivileged stop or sweep (with sudo for the signals) still finds a daemon,
# or the children of one, that root launched through the root-owned copies.
ahfsd_record_base() {
  local socket_path="$1" mode="${2:-}" workspace state_dir
  workspace="$(basename "$(dirname "$socket_path")")"
  if [ "$(id -u)" = "0" ]; then
    state_dir="${AH_ITERATION_STATE_DIR:-}"
    if [ -z "$state_dir" ] && ! state_dir="$(ah_root_state_dir_for_workspace "$workspace")"; then
      echo "ERROR: cannot derive a root state directory from workspace identifier '$workspace'." >&2
      return 1
    fi
    ah_prepare_root_state_dir "$state_dir" || return 1
    printf '%s\n' "$state_dir/daemon"
    return 0
  fi
  if [ "$mode" = find ] && state_dir="$(ah_root_state_dir_for_workspace "$workspace" 2>/dev/null)" &&
    [ -d "$state_dir" ] && ahfsd_in_root_owned_dir "$state_dir/daemon"; then
    if [ -n "$(ahfsd_live_record "$state_dir/daemon.launched")" ] ||
      { [ -z "$(ahfsd_live_record "$socket_path.launched")" ] &&
        [ -z "$(ahfsd_read_file "$socket_path.children" | tr -d '[:space:]')" ] &&
        [ -n "$(ahfsd_read_file "$state_dir/daemon.children" | tr -d '[:space:]')" ]; }; then
      printf '%s\n' "$state_dir/daemon"
      return 0
    fi
  fi
  printf '%s\n' "$socket_path"
}

# The start time of PID $1, empty if no such process is running. A zombie
# counts as gone: it has exited and only waits to be reaped.
ahfsd_start_time() {
  local pid="$1" stat rest lstart
  local -a fields
  case "$pid" in
  '' | *[!0-9]*) return 0 ;;
  esac
  if [ -r /proc/self/stat ]; then
    # Fields after the `(comm)` one, which may itself contain spaces: state
    # is field 3 (index 0 here), starttime field 22 (index 19). See proc(5).
    read -r stat 2>/dev/null <"/proc/$pid/stat" || return 0
    rest="${stat##*) }"
    read -r -a fields <<<"$rest"
    case "${fields[0]:-}" in
    '' | Z | X) return 0 ;;
    esac
    [ -z "${fields[19]:-}" ] || printf '%s\n' "${fields[19]}"
    return 0
  fi
  # The system ps, where there is one: the adv_cmds ps that the Nix dev shell
  # puts first on macOS's PATH leaves the state letter out of `stat` (a
  # sleeping process reads as blank), so a blank state is not taken to mean
  # "gone" -- an empty lstart is what says the process does not exist.
  local ps_bin=ps
  [ ! -x /bin/ps ] || ps_bin=/bin/ps
  stat="$("$ps_bin" -o stat= -p "$pid" 2>/dev/null || true)"
  stat="${stat#"${stat%%[![:space:]]*}"}"
  case "$stat" in
  Z*) return 0 ;;
  esac
  lstart="$(LC_ALL=C TZ=UTC0 "$ps_bin" -o lstart= -p "$pid" 2>/dev/null | awk '{$1 = $1; print}' || true)"
  [ -z "$lstart" ] || printf '%s UTC\n' "$lstart"
}

# Succeed when PID $1 is running and started at $2.
ahfsd_is_same_process() {
  local now
  [ -n "${2:-}" ] || return 1
  now="$(ahfsd_start_time "$1")"
  [ -n "$now" ] && [ "$now" = "$2" ]
}

# Print file $1, reading it through `sudo -n` when it is not readable to us.
# Prints nothing when it does not exist or is not a regular file.
#
# As root: a file in a root-owned directory is read only when it is a regular
# file and not a symlink; any other file is read as the developer.
ahfsd_read_file() {
  local file="$1"
  if [ "$(id -u)" = "0" ]; then
    if ahfsd_in_root_owned_dir "$file"; then
      if [ -f "$file" ] && [ ! -L "$file" ]; then
        cat -- "$file" 2>/dev/null || true
      fi
    else
      # shellcheck disable=SC2016 # expanded by that shell
      ah_run_as_real_user /bin/sh -c '[ -f "$1" ] && [ ! -L "$1" ] && exec cat -- "$1"; exit 0' sh "$file" 2>/dev/null || true
    fi
    return 0
  fi
  if [ -r "$file" ]; then
    cat -- "$file" 2>/dev/null || true
  elif sudo -n test -e "$file" 2>/dev/null; then
    sudo -n cat -- "$file" 2>/dev/null || true
  fi
}

# Write stdin to file $1, through `sudo -n tee` when we cannot write it.
#
# As root: in a root-owned directory, the content goes to a new file there
# that is then renamed over $1 (refused when $1 is a symlink or anything but a
# regular file); anywhere else it is written as the developer, never as root.
ahfsd_write_file() {
  local file="$1" content tmp
  content="$(cat)"
  if [ "$(id -u)" = "0" ]; then
    if ahfsd_in_root_owned_dir "$file"; then
      if [ -L "$file" ] || { [ -e "$file" ] && [ ! -f "$file" ]; }; then
        echo "recorded-daemon-process: $file is not a regular file; not writing it" >&2
        return 1
      fi
      tmp="$(umask 077 && mktemp "${file%/*}/.record.XXXXXX")" || return 1
      if printf '%s\n' "$content" >"$tmp" && chmod 0644 "$tmp" && mv -f -- "$tmp" "$file"; then
        return 0
      fi
      rm -f -- "$tmp"
      return 1
    fi
    # shellcheck disable=SC2016 # expanded by that shell
    printf '%s\n' "$content" | ah_run_as_real_user /bin/sh -c \
      '{ [ ! -L "$1" ] && { [ ! -e "$1" ] || [ -f "$1" ]; }; } || exit 1; exec cat >"$1"' sh "$file"
    return
  fi
  if (printf '%s\n' "$content" >"$file") 2>/dev/null; then
    return 0
  fi
  printf '%s\n' "$content" | sudo -n tee -- "$file" >/dev/null
}

# Remove file $1. As root, only in a root-owned directory; anywhere else as
# the developer (`rm` never follows a symlink it is handed, but the directory
# above it could be one by the time root's rm runs).
ahfsd_remove_file() {
  if [ "$(id -u)" = "0" ]; then
    if ahfsd_in_root_owned_dir "$1"; then
      rm -f -- "$1" 2>/dev/null || true
    else
      ah_run_as_real_user rm -f -- "$1" 2>/dev/null || true
    fi
    return 0
  fi
  rm -f -- "$1" 2>/dev/null && return 0
  sudo -n rm -f -- "$1" 2>/dev/null || true
}

# Succeed when PID $1 runs with effective uid 0 from one of the executables
# given after it (absolute physical paths). The executable is the image the
# process was started from: /proc/<pid>/exe on Linux (which a reinstall that
# replaced or removed the file marks " (deleted)"), else `ps -o comm=`, which
# is the executable's full path on macOS. Before root signals a recorded
# process, this ties the record to the daemon root itself launched: a process
# of the developer's, or any other root process, never passes.
ahfsd_process_runs_exe_as_root() {
  local pid="$1" uid exe want
  shift
  case "$pid" in
  '' | *[!0-9]*) return 1 ;;
  esac
  if [ -r /proc/self/status ]; then
    # `Uid:` real, effective, saved, filesystem (proc(5)).
    uid="$(awk '$1 == "Uid:" { print $3; exit }' "/proc/$pid/status" 2>/dev/null || true)"
    exe="$(readlink -- "/proc/$pid/exe" 2>/dev/null || true)"
    exe="${exe% (deleted)}"
  else
    uid="$(ps -o uid= -p "$pid" 2>/dev/null | tr -d ' ' || true)"
    exe="$(ps -o comm= -p "$pid" 2>/dev/null || true)"
  fi
  [ "$uid" = "0" ] && [ -n "$exe" ] || return 1
  for want in "$@"; do
    [ "$exe" != "$want" ] || return 0
  done
  return 1
}

# Record PID $2 in file $1 together with its current start time. Fails, and
# records nothing, when the process is not running.
ahfsd_record_pid() {
  local file="$1" pid="$2" started
  started="$(ahfsd_start_time "$pid")"
  if [ -z "$started" ]; then
    echo "recorded-daemon-process: PID $pid is not running; nothing recorded in $file" >&2
    return 1
  fi
  printf '%s %s\n' "$pid" "$started" | ahfsd_write_file "$file"
}

# Print the `<pid> <start time>` line of record $1 when that process is still
# running, and nothing otherwise (no record, unreadable, or stale: the PID has
# exited or now names a different process).
ahfsd_live_record() {
  local pid started
  read -r pid started < <(ahfsd_read_file "$1" | head -1) || true
  case "$pid" in
  '' | *[!0-9]*) return 0 ;;
  esac
  if ahfsd_is_same_process "$pid" "$started"; then
    printf '%s %s\n' "$pid" "$started"
  fi
}

# Print a `<pid> <start time>` line for every descendant of PID $1 (children,
# grandchildren, ...), parents before children. The daemon spawns the FUSE host
# and the interpose daemon; these are the processes it started on our behalf,
# and they can outlive it when it is killed before it can reap them.
ahfsd_descendants() {
  local table queue next pid kid started
  table="$(ps -A -o pid= -o ppid= 2>/dev/null || true)"
  queue="$1"
  while [ -n "$queue" ]; do
    next=""
    for pid in $queue; do
      for kid in $(printf '%s\n' "$table" | awk -v p="$pid" '$2 == p && $1 != p { print $1 }'); do
        started="$(ahfsd_start_time "$kid")"
        [ -n "$started" ] || continue
        printf '%s %s\n' "$kid" "$started"
        next="${next:+$next }$kid"
      done
    done
    queue="$next"
  done
}

# Send signal $1 to PID $2, but only while it is still the process that
# started at $3. Uses `sudo -n kill` when the process belongs to another user
# (root). Fails when the signal could not be delivered.
ahfsd_signal() {
  local sig="$1" pid="$2" started="$3"
  ahfsd_is_same_process "$pid" "$started" || return 1
  # Never PID 1 or another low system PID: that is not a daemon we launched,
  # whatever a corrupted record says. SIGINT to PID 1 reboots the machine.
  [ "$pid" -ge 100 ] || return 1
  kill "-$sig" "$pid" 2>/dev/null && return 0
  [ "$(id -u)" != "0" ] || return 1
  sudo -n kill "-$sig" "$pid" 2>/dev/null
}

# Make sure ahfsd_signal can reach PID $1: when it belongs to another user
# (the daemon and its children run as root) and sudo has no cached
# credentials, ask for them once with `sudo -v`, the prompt the
# `sudo pkill`/`sudo killall` these helpers replaced used to raise. Nothing is
# asked for a process of our own, or when the process is gone. Fails when sudo
# authentication fails.
ahfsd_ensure_sudo_for() {
  local owner
  [ "$(id -u)" != "0" ] || return 0
  owner="$(ps -o uid= -p "$1" 2>/dev/null | tr -d ' ' || true)"
  [ -n "$owner" ] && [ "$owner" != "$(id -u)" ] || return 0
  sudo -n true >/dev/null 2>&1 && return 0
  echo "sudo authentication required to stop PID $1, which runs as uid $owner..." >&2
  sudo -v
}

# Wait up to $3 tenths of a second for PID $1 (started at $2) to exit.
ahfsd_wait_gone() {
  local pid="$1" started="$2" tenths="$3" n=0
  while ahfsd_is_same_process "$pid" "$started"; do
    [ "$n" -lt "$tenths" ] || return 1
    sleep 0.1
    n=$((n + 1))
  done
  return 0
}

# Stop PID $1 (started at $2): SIGINT so the daemon can unmount and clean up,
# SIGKILL if it is still running after $3 tenths of a second (default 50).
# A process that is no longer the recorded one is not touched.
ahfsd_stop_process() {
  local pid="$1" started="$2" tenths="${3:-50}"
  ahfsd_is_same_process "$pid" "$started" || return 0
  ahfsd_signal INT "$pid" "$started" || true
  ahfsd_wait_gone "$pid" "$started" "$tenths" && return 0
  echo "PID $pid did not exit after SIGINT; sending SIGKILL" >&2
  ahfsd_signal KILL "$pid" "$started" || true
  ahfsd_wait_gone "$pid" "$started" 20
}

# SIGKILL every still-matching process listed in record file $1 (lines of
# `<pid> <start time>`). Prints what it killed. Returns 0 when it killed at
# least one, 1 when none was still running, and 2 when one survived; the
# record then keeps exactly the survivors, so a rerun (with sudo, say) can
# still reach them, and is removed otherwise.
ahfsd_kill_recorded_list() {
  local file="$1" pid started killed=0 survivors=""
  while read -r pid started; do
    case "$pid" in
    '' | *[!0-9]*) continue ;;
    esac
    if ahfsd_is_same_process "$pid" "$started"; then
      echo "  killing recorded PID $pid (started $started)"
      ahfsd_ensure_sudo_for "$pid" || true
      ahfsd_signal KILL "$pid" "$started" || true
      if ahfsd_wait_gone "$pid" "$started" 20; then
        killed=1
      else
        echo "  PID $pid is still running" >&2
        survivors="$survivors$pid $started"$'\n'
      fi
    fi
  done < <(ahfsd_read_file "$file")
  if [ -n "$survivors" ]; then
    printf '%s' "$survivors" | ahfsd_write_file "$file" || true
    return 2
  fi
  ahfsd_remove_file "$file"
  [ "$killed" -eq 1 ]
}

# Print `<pid> <args>` for every running process whose argv[0] basename is one
# of the names in $2 (space-separated) and whose command line contains the
# literal string $1 (end it with a space to require a whole word). Read-only:
# this is for *reporting* processes no record accounts for, never for choosing
# what to kill. Confirming argv[0] keeps a
# shell or an editor whose command line merely mentions the path out of it.
ahfsd_find_unrecorded() {
  local needle="$1" names="$2" pid args argv0 name
  ps -A -o pid= -o args= 2>/dev/null | while read -r pid args; do
    [ "$pid" = "$$" ] && continue
    # A trailing space lets a needle that ends in a space match a final arg.
    case "$args " in
    *"$needle"*) ;;
    *) continue ;;
    esac
    argv0="${args%% *}"
    argv0="${argv0##*/}"
    for name in $names; do
      if [ "$argv0" = "$name" ]; then
        printf '%s %s\n' "$pid" "$args"
        break
      fi
    done
  done
}
