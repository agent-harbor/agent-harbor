#!/usr/bin/env bash
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# Launch and stop a macOS app bundle by the PIDs this script recorded, never by
# process name or command-line pattern.
#
# Usage:
#   macos-app-instances.sh open <bundle.app>
#       `open` the bundle and record the PID of the instance that appears
#       (a process whose executable is inside <bundle.app>/Contents/MacOS/ and
#       that was not running before), with its start time.
#   macos-app-instances.sh stop <bundle.app>
#       Stop the instance `open` recorded for this bundle, if it is still that
#       process (same PID and start time): SIGTERM, then SIGKILL after 10 s.
#       Then refuse (exit 1) if any other process still runs an executable
#       from inside the bundle: this script did not start it, so it does not
#       kill it. The caller is about to replace or delete the bundle, and must
#       not do so under a running app.
#
# Why: the FSKit install and deploy recipes used to run
# `pkill -9 AgentHarborFSKitTestHost` and `pkill -9 -f "Agent Harbor.app/Contents/"`.
# The second pattern kills the user's installed Agent Harbor.app, and any
# process whose command line merely mentions that path (an agent session whose
# prompt quotes it, an editor, a `tail` of its log). A recipe kills only the
# PIDs it started itself.
#
# A process's executable path is read from `ps -o comm=`, which on macOS is the
# full path the process was executed from (see ps(1), `comm`).
#
# The records live under ${XDG_STATE_HOME:-$HOME/.local/state}/agent-harbor/
# launched-apps/, keyed by the bundle's absolute path, so a bundle installed in
# /Applications is tracked across worktrees.

set -euo pipefail

die() {
  echo "macos-app-instances: $*" >&2
  exit 1
}

usage() {
  die "usage: $0 open|stop <bundle.app>"
}

[ "$#" -eq 2 ] || usage
command="$1"
bundle="$2"
[ "$(uname -s)" = "Darwin" ] || die "macOS only"
case "$bundle" in
*.app) ;;
*) die "not an app bundle path: $bundle" ;;
esac
# Absolute, without a trailing slash, so it compares equal to `ps` output.
if [ -d "$bundle" ]; then
  bundle="$(cd "$bundle" && pwd -P)"
else
  case "$bundle" in
  /*) bundle="${bundle%/}" ;;
  *) bundle="$PWD/${bundle%/}" ;;
  esac
fi

state_dir="${XDG_STATE_HOME:-$HOME/.local/state}/agent-harbor/launched-apps"
key="$(printf '%s' "$bundle" | shasum -a 256 | cut -c1-32)"
record="$state_dir/$key.pid"

# The PIDs of the processes whose executable lies inside <bundle>/<subdir>/,
# one per line. A literal prefix comparison, not a pattern.
pids_running_from() {
  local prefix="$bundle/$1/"
  ps -axo pid=,comm= | while read -r pid exe; do
    case "$exe" in
    "$prefix"*) echo "$pid" ;;
    esac
  done
}

# The start time of PID $1 (`ps -o lstart=`), empty if it is not running.
start_time_of() {
  # `ps` pads the column; squeeze it so a value read back from a file (where
  # `read` trims it) compares equal.
  ps -o lstart= -p "$1" 2>/dev/null | awk '{$1 = $1; print}' || true
}

open_bundle() {
  [ -d "$bundle" ] || die "no such app bundle: $bundle"
  local before pid started deadline
  before="$(pids_running_from Contents/MacOS)"
  /usr/bin/open "$bundle"
  deadline=$((SECONDS + 15))
  while [ "$SECONDS" -lt "$deadline" ]; do
    for pid in $(pids_running_from Contents/MacOS); do
      if ! printf '%s\n' "$before" | grep -qxF "$pid"; then
        started="$(start_time_of "$pid")"
        [ -n "$started" ] || continue
        mkdir -p "$state_dir"
        printf '%s %s\n' "$pid" "$started" >"$record"
        echo "Launched $bundle as PID $pid (recorded in $record)"
        return 0
      fi
    done
    sleep 0.2
  done
  if [ -n "$before" ]; then
    echo "macos-app-instances: $bundle was already running (PID $(echo "$before" | tr '\n' ' ')); \`open\` activated that instance, which this script did not start and does not record." >&2
    return 0
  fi
  die "no new instance of $bundle appeared within 15 s of \`open\`"
}

stop_recorded() {
  [ -f "$record" ] || return 0
  local pid started now exe
  read -r pid started <"$record" || true
  rm -f -- "$record"
  case "$pid" in
  '' | *[!0-9]*) return 0 ;;
  esac
  now="$(start_time_of "$pid")"
  exe="$(ps -o comm= -p "$pid" 2>/dev/null || true)"
  # Only the very process `open` recorded: same PID, same start time, still
  # running from this bundle. Anything else is a PID reused since.
  if [ -z "$now" ] || [ "$now" != "$started" ]; then
    return 0
  fi
  case "$exe" in
  "$bundle/Contents/MacOS/"*) ;;
  *) return 0 ;;
  esac
  echo "Stopping $bundle (PID $pid, launched by this script)..."
  kill -TERM "$pid" 2>/dev/null || return 0
  local n=0
  while [ "$(start_time_of "$pid")" = "$started" ] && [ "$n" -lt 100 ]; do
    sleep 0.1
    n=$((n + 1))
  done
  if [ "$(start_time_of "$pid")" = "$started" ]; then
    kill -KILL "$pid" 2>/dev/null || true
  fi
}

stop_bundle() {
  stop_recorded
  # Helpers (Electron's under Contents/Frameworks, a login item under
  # Contents/Library or Contents/Resources) exit with their app; give them a
  # moment before looking.
  local remaining n=0
  remaining="$(pids_running_from Contents)"
  while [ -n "$remaining" ] && [ "$n" -lt 30 ]; do
    sleep 0.1
    n=$((n + 1))
    remaining="$(pids_running_from Contents)"
  done
  [ -z "$remaining" ] && return 0
  {
    echo "macos-app-instances: refusing to continue: processes this script did not start are running from $bundle:"
    for pid in $remaining; do
      echo "  $pid $(ps -o comm= -p "$pid" 2>/dev/null || true)"
    done
    echo "Quit the app (Cmd-Q, or stop its background agent with launchctl) and run the recipe again."
    echo "Nothing is killed by name or pattern: that would also hit unrelated processes."
  } >&2
  exit 1
}

case "$command" in
open) open_bundle ;;
stop) stop_bundle ;;
*) usage ;;
esac
