#!/usr/bin/env bash
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

# Suite-level guard: no `ah` daemon started by this test run may outlive it,
# and none may use the user's own daemon's state directory or log.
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
# carries THIS run's identity, `AH_TEST_SUITE_RUN_ID=<id>` exactly (the
# auto-daemonization spawner passes the variable on). Paths are never matched:
# a daemon of another run, another checkout, or the developer's own daemon
# never matches. A daemon a test scrubbed the variable from is invisible here;
# scripts/cleanup-test-processes.sh still reclaims those it can attribute by
# path.
#
# Reading another process's environment. On Linux, /proc/<pid>/environ, NUL
# separated and exact. Without /proc (macOS), BSD `ps -E -ww -o command=`
# prints the command line followed by the environment, space separated; a
# variable is found as a `NAME=value` token, and the run id must be a whole
# token (`AH_TEST_SUITE_RUN_ID=<id>` followed by a space or the end), so one
# run's id never matches another's that it prefixes. A value containing
# spaces is read up to the next `NAME=` token. procps on Linux prints the same
# with `ps eww -o command=`; AH_TEST_DAEMON_GUARD_FORCE_PS=1 selects this path
# on a host with /proc, which is how its tests exercise it there. procps cuts
# that line at 128 KiB, so there a variable past the cut reads as unset; the
# tests keep their stand-ins' environments small for that reason. Before
# 2026-11-05 the guard read /proc only and passed silently on macOS, where a
# test daemon whose suite owner had died ran on for two days.
#
# Primary state. A daemon of this run whose AH_HOME is the user's own state
# directory (or inside it, other than in a dev-mode worktree namespace
# `<name>-<8 hex>`), that has no AH_HOME outside dev mode and whose default
# (resolved from its own HOME, XDG_STATE_HOME, XDG_DATA_HOME and
# AH_DAEMON_DB_PATH, which run-test-suite.sh redirects on Linux) is the
# user's, or whose log file (`--log-file`, else AH_LOG_FILE) is
# directly in the user's own log directory fails the run even if it has
# ended: a daemon refuses to start that way (ah_server::primary_state_guard),
# and this is the check that the refusal held. The user's locations are taken
# from this script's HOME, as the daemon takes them from its own: Linux
# ~/.local/state/agent-harbor and ~/.local/share/agent-harbor (also the log
# directory), macOS ~/Library/Application Support/agent-harbor and
# ~/Library/Logs.
#
# The real user's locations. The same locations of the REAL user's home are
# refused whole, a dev-mode worktree namespace in them included: a test
# daemon there reads that user's configuration (Linux also
# ~/.config/agent-harbor) and connects to the servers it names
# (issues/2026-11-20-a-test-daemon-in-a-dev-namespace-of-the-users-home-uses-the-users-config-and-sync-servers.org;
# specs/Local-State-Channels.md § "Test processes": a test process gets no
# default state root at all). So a daemon of this run is also named when its
# AH_HOME or its log file lies in one of them, or when it has no AH_HOME (dev
# mode or not) and its default state, data or configuration directory does.
# The real homes are `_AH_TEST_HOME` when set (the test hook
# ah_core::resolve_real_user_home honours) and always the account's own home
# from the user database (`getent passwd`, macOS `dscl`), which no variable
# moves; HOME only when neither is found. A daemon's configuration directory
# is read from its XDG_CONFIG_HOME and HOME as the platform default resolves
# it; AH_USER_CONFIG_LOCATION is not followed.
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
# start time changed in the meantime (reused) is left alone. Without /proc the
# start time is `ps -o lstart`, whole seconds.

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

if [[ -d /proc/self && "${AH_TEST_DAEMON_GUARD_FORCE_PS:-}" != 1 ]]; then
  mode=procfs
  read_via=/proc
else
  mode=ps
  read_via=ps
  command -v ps >/dev/null 2>&1 || {
    echo "ERROR: check-test-daemons.sh: neither /proc nor ps is available" >&2
    exit 2
  }
fi

case "$(uname -s)" in
Darwin)
  primary_state_roots=("${HOME:-}/Library/Application Support/agent-harbor")
  primary_log_dir="${HOME:-}/Library/Logs"
  ;;
*)
  primary_state_roots=("${HOME:-}/.local/state/agent-harbor" "${HOME:-}/.local/share/agent-harbor")
  primary_log_dir="${HOME:-}/.local/share/agent-harbor"
  ;;
esac

# The account's own home from the user database, whatever HOME says;
# nothing when it cannot be read.
account_home() {
  local user line
  user="$(id -un 2>/dev/null)" || return 0
  if [[ "$(uname -s)" == Darwin ]]; then
    line="$(dscl . -read "/Users/$user" NFSHomeDirectory 2>/dev/null | head -n 1)" || return 0
    line=${line#NFSHomeDirectory:}
    line=${line# }
  else
    line="$(getent passwd "$user" 2>/dev/null | cut -d: -f6)" || return 0
  fi
  [[ "$line" == /* ]] && printf '%s\n' "$line"
  return 0
}

# Every location of the real user's that no test daemon may use, namespaced
# or not (see "The real user's locations" above).
real_user_roots=()
add_real_user_home() {
  local home="${1%/}"
  [[ "$home" == /* ]] || return 0
  case "$(uname -s)" in
  Darwin)
    real_user_roots+=("$home/Library/Application Support/agent-harbor" "$home/Library/Logs")
    ;;
  *)
    real_user_roots+=(
      "$home/.local/state/agent-harbor"
      "$home/.local/share/agent-harbor"
      "$home/.config/agent-harbor"
    )
    ;;
  esac
}
real_homes_found=0
if [[ -n "${_AH_TEST_HOME:-}" ]]; then
  add_real_user_home "$_AH_TEST_HOME"
  real_homes_found=1
fi
account="$(account_home)"
if [[ -n "$account" ]]; then
  add_real_user_home "$account"
  real_homes_found=1
fi
if [[ $real_homes_found -eq 0 ]]; then
  add_real_user_home "${HOME:-}"
fi

# ── Reading a process: /proc ──────────────────────────────────────────────

# Field 22 (start time in clock ticks) of /proc/<pid>/stat, counted from the
# last `)` because the command name may contain spaces and parentheses.
procfs_start() {
  local stat rest
  stat="$(cat "/proc/$1/stat" 2>/dev/null)" || return 1
  rest=${stat##*) }
  [[ "$rest" != "$stat" ]] || return 1
  # shellcheck disable=SC2086 # word splitting is the point
  set -- $rest
  [[ $# -ge 20 ]] || return 1
  printf '%s\n' "${20}"
}

procfs_zombie() {
  local stat
  stat="$(cat "/proc/$1/stat" 2>/dev/null)" || return 1
  [[ "${stat##*) }" == Z* ]]
}

procfs_env_of() {
  grep -z -a -m1 "^$2=" "/proc/$1/environ" 2>/dev/null | tr -d '\000' | sed "s/^$2=//" || true
}

procfs_has_run_id() {
  grep -q -z -a -x -F "AH_TEST_SUITE_RUN_ID=$run_id" "/proc/$1/environ" 2>/dev/null
}

procfs_command() {
  tr '\000' ' ' <"/proc/$1/cmdline" 2>/dev/null || true
}

procfs_log_file() {
  local -a argv
  local i
  mapfile -d '' -t argv <"/proc/$1/cmdline" 2>/dev/null || return 0
  for ((i = 0; i + 1 < ${#argv[@]}; i++)); do
    if [[ "${argv[i]}" == --log-file ]]; then
      printf '%s\n' "${argv[i + 1]}"
      return 0
    fi
  done
}

# `<pid>` of every process of this user whose argv has the shape of an `ah`
# daemon. One `grep` over every command line narrows the candidates to
# processes whose argv mentions a daemon subcommand; each is then checked
# exactly. Reading every environment would be ~200 KB per process.
procfs_candidates() {
  local file pid argv0 args
  local -a argv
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
    printf '%s\n' "$pid"
  done < <(grep -l -s -a -z -E '^(server|daemon)$' /proc/[0-9]*/cmdline || true)
}

# ── Reading a process: ps (no /proc) ──────────────────────────────────────

# The start second, in a spelling that neither the locale nor the time zone
# changes.
ps_start() {
  local start
  start="$(LC_ALL=C TZ=UTC0 ps -o lstart= -p "$1" 2>/dev/null | awk '{$1 = $1; print}')"
  [[ -n "$start" ]] || return 1
  printf '%s\n' "$start"
}

ps_zombie() {
  [[ "$(ps -o stat= -p "$1" 2>/dev/null | tr -d ' ')" == Z* ]]
}

# The command line followed by the environment, on one line.
ps_command_and_env() {
  if [[ "$(uname -s)" == Darwin ]]; then
    ps -E -ww -o command= -p "$1" 2>/dev/null || true
  else
    ps eww -o command= -p "$1" 2>/dev/null || true
  fi
}

# The value of <name> in a `ps` command-and-environment line: the `<name>=`
# token, and the tokens after it up to the next `NAME=` token (a value with
# spaces; runs of spaces become one).
ps_value_in() {
  awk -v name="$2" '{
    n = split($0, token, " "); value = ""; on = 0
    for (i = 1; i <= n; i++) {
      if (token[i] ~ /^[A-Za-z_][A-Za-z0-9_]*=/) {
        if (on) break
        if (index(token[i], name "=") == 1) { on = 1; value = substr(token[i], length(name) + 2) }
      } else if (on) {
        value = value " " token[i]
      }
    }
    if (on) print value
  }' <<<"$1"
}

ps_env_of() {
  ps_value_in "$(ps_command_and_env "$1")" "$2"
}

ps_has_run_id() {
  [[ " $(ps_command_and_env "$1") " == *" AH_TEST_SUITE_RUN_ID=$run_id "* ]]
}

ps_command() {
  ps -ww -o command= -p "$1" 2>/dev/null || true
}

ps_log_file() {
  local -a words
  local i
  read -r -a words <<<"$(ps_command "$1")"
  for ((i = 0; i + 1 < ${#words[@]}; i++)); do
    if [[ "${words[i]}" == --log-file ]]; then
      printf '%s\n' "${words[i + 1]}"
      return 0
    fi
  done
}

ps_candidates() {
  local pid command argv0
  while read -r pid command; do
    [[ "$pid" =~ ^[0-9]+$ && "$pid" != "$$" ]] || continue
    argv0=${command%% *}
    argv0=${argv0##*/}
    [[ "$argv0" == ah || "$argv0" == .ah-wrapped ]] || continue
    [[ " $command " == *" server start "* || " $command " == *" daemon serve "* ]] || continue
    printf '%s\n' "$pid"
  done < <(ps -ww -U "$(id -u)" -o pid= -o command= 2>/dev/null || true)
}

# ── Either way ────────────────────────────────────────────────────────────

start_of() { "${mode}_start" "$1"; }
env_of() { "${mode}_env_of" "$1" "$2"; }
command_of() { "${mode}_command" "$1"; }

# Whether <pid> is still the running (not zombie) process that started at
# <start>.
running_same() {
  [[ "$(start_of "$1" 2>/dev/null || true)" == "$2" ]] || return 1
  ! "${mode}_zombie" "$1"
}

# Whether <dir> is one of the user's own state roots, or inside one other
# than in a worktree namespace.
in_primary_state() {
  local dir="${1%/}" root rest
  for root in "${primary_state_roots[@]}"; do
    [[ "$dir" == "$root" ]] && return 0
    if [[ "$dir" == "$root"/* ]]; then
      rest=${dir#"$root"/}
      [[ "${rest%%/*}" =~ ^.+-[0-9a-f]{8}$ ]] || return 0
    fi
  done
  return 1
}

# The real user's location <path> lies in (at it or anywhere below), if any.
real_user_root_of() {
  local path="${1%/}" root
  for root in "${real_user_roots[@]}"; do
    if [[ "$path" == "$root" || "$path" == "$root"/* ]]; then
      printf '%s\n' "$root"
      return 0
    fi
  done
  return 1
}

# The directories a daemon <pid> without AH_HOME takes by default for its
# state, data and configuration, before any dev-mode namespace (which lies
# inside them), from ITS OWN environment.
default_dirs_of() {
  local pid="$1" d_home d_state d_data d_db d_config
  d_home="$(env_of "$pid" HOME)"
  if [[ "$(uname -s)" == Darwin ]]; then
    [[ -n "$d_home" ]] && printf '%s\n' "$d_home/Library/Application Support/agent-harbor"
  else
    d_state="$(env_of "$pid" XDG_STATE_HOME)"
    d_data="$(env_of "$pid" XDG_DATA_HOME)"
    d_db="$(env_of "$pid" AH_DAEMON_DB_PATH)"
    d_config="$(env_of "$pid" XDG_CONFIG_HOME)"
    [[ -n "$d_state" || -z "$d_home" ]] || d_state="$d_home/.local/state"
    [[ "$d_data" == /* || -z "$d_home" ]] || d_data="$d_home/.local/share"
    [[ -n "$d_config" || -z "$d_home" ]] || d_config="$d_home/.config"
    [[ -n "$d_state" ]] && printf '%s\n' "$d_state/agent-harbor"
    if [[ -n "$d_db" ]]; then
      printf '%s\n' "${d_db%/*}"
    elif [[ "$d_data" == /* ]]; then
      printf '%s\n' "$d_data/agent-harbor"
    fi
    [[ -n "$d_config" ]] && printf '%s\n' "$d_config/agent-harbor"
  fi
  return 0
}

# Why the daemon <pid> uses the real user's own locations, namespaced or
# not; nothing if it does not.
real_user_violation() {
  local pid="$1" ah_home log root dir
  ah_home="$(env_of "$pid" AH_HOME)"
  if [[ -n "$ah_home" ]]; then
    if root="$(real_user_root_of "$ah_home")"; then
      echo "its AH_HOME $ah_home is under the real user's own $root"
      return 0
    fi
  else
    while IFS= read -r dir; do
      if root="$(real_user_root_of "$dir")"; then
        echo "it has no AH_HOME, so its state (a dev-mode namespace in it or not) $dir is the real user's own"
        return 0
      fi
    done < <(default_dirs_of "$pid")
  fi
  log="$("${mode}_log_file" "$pid")"
  [[ -n "$log" ]] || log="$(env_of "$pid" AH_LOG_FILE)"
  if [[ -n "$log" ]] && root="$(real_user_root_of "$log")"; then
    echo "its log file $log is under the real user's own $root"
  fi
}

# Why the daemon <pid> uses the user's own state or log; nothing if it does
# not.
primary_violation() {
  local pid="$1" ah_home dev log reason
  reason="$(real_user_violation "$pid")"
  if [[ -n "$reason" ]]; then
    echo "$reason"
    return 0
  fi
  ah_home="$(env_of "$pid" AH_HOME)"
  if [[ -n "$ah_home" ]]; then
    if in_primary_state "$ah_home"; then
      echo "its AH_HOME $ah_home is the user's own state directory"
      return 0
    fi
  else
    dev="$(env_of "$pid" AH_DEV_MODE)"
    if [[ "$dev" != 1 && "${dev,,}" != true ]]; then
      # No AH_HOME and no dev-mode namespace: the daemon resolves the
      # platform default from ITS OWN environment, which the suite redirects
      # on Linux (XDG_STATE_HOME, XDG_DATA_HOME). Flag it only when that
      # default is the user's own, as the daemon's refusal decides. (Its
      # configuration directory, on Linux, is never in these roots; it counts
      # only as the real user's, above.)
      local state_dir
      while IFS= read -r state_dir; do
        if in_primary_state "$state_dir"; then
          echo "it has no AH_HOME and no dev-mode namespace, so its state $state_dir is the user's own"
          return 0
        fi
      done < <(default_dirs_of "$pid")
    fi
  fi
  log="$("${mode}_log_file" "$pid")"
  [[ -n "$log" ]] || log="$(env_of "$pid" AH_LOG_FILE)"
  if [[ -n "$log" && "${log%/*}" == "${primary_log_dir%/}" ]]; then
    echo "its log file $log is in the user's own log directory"
  fi
}

# `<pid> <start>` for every daemon of this run that is still running.
survivors() {
  local pid start
  while IFS= read -r pid; do
    "${mode}_has_run_id" "$pid" || continue
    start="$(start_of "$pid")" || continue
    # A zombie has exited; its parent just has not reaped it yet.
    running_same "$pid" "$start" || continue
    printf '%s %s\n' "$pid" "$start"
  done < <("${mode}_candidates")
}

mapfile -t found < <(survivors)

# Daemons of this run on the user's own state or log, recorded now: they fail
# the run even if they end during the grace period.
violations=()
for row in "${found[@]}"; do
  pid=${row%% *}
  reason="$(primary_violation "$pid")"
  [[ -n "$reason" ]] || continue
  violations+=("$(
    echo ""
    echo "  pid:     $pid"
    echo "  why:     $reason"
    echo "  AH_HOME: $(env_of "$pid" AH_HOME)"
    echo "  command: $(command_of "$pid")"
  )")
done

waited=0
while [[ ${#found[@]} -gt 0 && $waited -lt $grace ]]; do
  sleep 1
  waited=$((waited + 1))
  mapfile -t found < <(survivors)
done
[[ ${#found[@]} -gt 0 || ${#violations[@]} -gt 0 ]] || exit 0

if [[ ${#violations[@]} -gt 0 ]]; then
  {
    echo ""
    echo "=========================================================================="
    echo "ERROR: ${#violations[@]} ah daemon(s) of this test run (AH_TEST_SUITE_RUN_ID=$run_id)"
    echo "used the user's own daemon state directory or log (read via: $read_via):"
    printf '%s\n' "${violations[@]}"
    echo ""
    echo "  A test daemon must never share the primary daemon's state or log"
    echo "  (specs/Auto-Daemonization.md § \"Test-run binding\"). Give the test an"
    echo "  AH_HOME of its own and a log file inside it."
    echo "=========================================================================="
  } >&2
fi

if [[ ${#found[@]} -gt 0 ]]; then
  {
    echo ""
    echo "=========================================================================="
    echo "ERROR: ${#found[@]} ah daemon(s) of this test run (AH_TEST_SUITE_RUN_ID=$run_id)"
    echo "outlived the tests that started them (read via: $read_via):"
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
      echo "  command: $(command_of "$pid")"
    done
    echo ""
    echo "  A test started a daemon (directly, or through an \`ah\` command that"
    echo "  auto-starts one) and did not stop it, while its home stayed in place."
    echo "  Stop it in the test (crates/ah-cli/tests/common/private_daemon.rs), or"
    echo "  give it a home of its own that the test removes. They are being"
    echo "  stopped now. See scripts/check-test-daemons.sh."
    echo "=========================================================================="
  } >&2
fi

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
