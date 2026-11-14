#!/usr/bin/env bash
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# gui_reports_missing_background_process, the packaged-build part
# (specs/Agent-Harbor-GUI.md § "Background Process Problems", Tests).
#
# Usage: scripts/check-gui-reports-missing-background-process.sh <Agent Harbor.app>
#
# Runs a real packaged macOS app whose Background Process binary was deleted
# and checks that it reports it:
#   1. copies the app to a temporary directory and deletes
#      Contents/Library/LoginItems/Agent Harbor Background Process.app/Contents/MacOS/ah-background
#      (this breaks the seal over the bundle's resources, not the main
#      executable's own signature, so the app still starts);
#   2. runs the copy's main executable directly, with AH_HOME set to a
#      temporary directory, so its userData is isolated (index.ts), and
#      captures stdout;
#   3. waits up to 30 s for $AH_HOME/.config/agent-harbor-gui/background-process-status.json;
#   4. asserts state "missing", the copy's LoginItems path as expectedPath, and
#      the stdout line "[notifications] Notification shown: Agent Harbor
#      Background Process is missing" (notifications.ts logs it on the OS's
#      `show` event);
#   5. quits the app and removes the copy.
#
# It never touches the user's own Agent Harbor:
# - a missing binary skips `ah-background install`, so the login registration
#   is not rewritten, and nothing is spawned in its place;
# - WEBUI_URL points the window at a loopback port nothing listens on, so the
#   copy starts no `ah webui` and asks no daemon for anything (the onboarding
#   check, which reads the same URL, then fails quietly);
# - PLAYWRIGHT_TEST=1 is the app's test mode: it skips registering the copy
#   as the agent-harbor:// handler with Launch Services;
# - the app is quit by its pid, never by bundle id, which would also quit the
#   user's running Agent Harbor;
# - every process left with the temporary directory in its command line
#   fails the check after the quit.
#
# NEEDS-LIVE (not checked here): a person seeing the banner in Notification
# Center and the Help → Background Process Status… dialog.

set -euo pipefail

TIMEOUT_SECONDS="${CHECK_TIMEOUT_SECONDS:-30}"
BUNDLE_RELATIVE="Contents/Library/LoginItems/Agent Harbor Background Process.app/Contents/MacOS/ah-background"
NOTIFICATION_LINE="[notifications] Notification shown: Agent Harbor Background Process is missing"

fail() {
  echo "FAIL: $*" >&2
  exit 1
}

if [[ "$(uname -s)" != "Darwin" ]]; then
  echo "check-gui-reports-missing-background-process runs on macOS only" >&2
  exit 2
fi
if [[ $# -ne 1 ]]; then
  echo "usage: $0 <Agent Harbor.app>" >&2
  exit 2
fi
source_app="${1%/}"
[[ -d "$source_app/Contents" ]] || fail "$source_app is not an app bundle"
[[ -e "$source_app/$BUNDLE_RELATIVE" ]] ||
  fail "$source_app has no $BUNDLE_RELATIVE to delete; the check needs an app that ships it"

work="$(mktemp -d "${TMPDIR:-/tmp}/check-gui-missing-bg.XXXXXX")"
work="$(cd "$work" && pwd -P)"
app_pid=""
app_group=""
# "<pid> <start time>" of every descendant of the app, as last seen.
app_tree=""

# The start time of PID $1 (empty once it has exited).
start_time_of() {
  # `ps` pads the column; squeeze it so a value read back from a file (where
  # `read` trims it) compares equal.
  ps -o lstart= -p "$1" 2>/dev/null | awk '{$1 = $1; print}' || true
}

# Every descendant of PID $1, as "<pid> <start time>" lines, found by walking
# parent links down from it (a PID this script started).
descendants_of() {
  local child
  for child in $(pgrep -P "$1" 2>/dev/null || true); do
    echo "$child $(start_time_of "$child")"
    descendants_of "$child"
  done
}

# Remember the app's descendants (Electron's helpers), so the cleanup can still
# reach one that outlives the app and is re-parented.
remember_app_tree() {
  [[ -n "$app_pid" ]] || return 0
  local seen
  seen="$(descendants_of "$app_pid")"
  [[ -z "$seen" ]] || app_tree="$(printf '%s\n%s\n' "$app_tree" "$seen" | sed '/^$/d' | sort -u)"
}

# Quit the copy and remove the temporary directory, whatever happened. Only
# the PIDs this script started are signalled: the app, the process group it
# leads, and the descendants walked from it (each only while its start time
# still matches, so a PID reused since is never hit). Never by name or
# command-line pattern: `pkill -f "$work/"` used to do this, and would also
# hit any unrelated process whose command line mentioned the path.
cleanup() {
  local status=$?
  remember_app_tree
  if [[ -n "$app_pid" ]] && kill -0 "$app_pid" 2>/dev/null; then
    kill -TERM "$app_pid" 2>/dev/null || true
    for _ in $(seq 1 50); do
      kill -0 "$app_pid" 2>/dev/null || break
      sleep 0.2
    done
    kill -KILL "$app_pid" 2>/dev/null || true
  fi
  # Electron's helpers exit with their parent; anything left in the app's
  # group, or among its recorded descendants, is killed. The group is
  # signalled only while it has members: a group ID is not reused while any
  # process is in the group.
  if [[ -n "$app_group" ]] && pgrep -g "$app_group" >/dev/null 2>&1; then
    kill -KILL -- "-$app_group" 2>/dev/null || true
  fi
  local pid started
  while read -r pid started; do
    [[ -n "$pid" && -n "$started" ]] || continue
    if [[ "$(start_time_of "$pid")" == "$started" ]]; then
      kill -KILL "$pid" 2>/dev/null || true
    fi
  done <<<"$app_tree"
  chmod -R u+w "$work" 2>/dev/null || true
  rm -rf "$work"
  exit "$status"
}
trap cleanup EXIT INT TERM

# 1. Copy the app and delete the binary. A copy from the Nix store is
#    read-only, so it is made writable first.
copy="$work/Agent Harbor.app"
cp -R "$source_app" "$copy"
chmod -R u+w "$copy"
expected_path="$copy/$BUNDLE_RELATIVE"
rm -f "$expected_path"
[[ ! -e "$expected_path" ]] || fail "could not delete $expected_path"

executable_name="$(/usr/libexec/PlistBuddy -c 'Print :CFBundleExecutable' "$copy/Contents/Info.plist")"
executable="$copy/Contents/MacOS/$executable_name"
[[ -x "$executable" ]] || fail "$executable is not executable"

# 2. Run it with an isolated AH_HOME, capturing its output.
ah_home="$work/ah-home"
mkdir -p "$ah_home"
stdout_log="$work/stdout.log"
stderr_log="$work/stderr.log"
record="$ah_home/.config/agent-harbor-gui/background-process-status.json"

# A loopback port that nothing listens on: bind it, read it, release it.
dead_port="$(/usr/bin/python3 -c 'import socket; s=socket.socket(); s.bind(("127.0.0.1", 0)); print(s.getsockname()[1])')"

echo "Running $executable (AH_HOME=$ah_home)"
# Job control: the app leads a process group of its own (PGID = its PID), so
# the cleanup can signal exactly what it started. Its stdin is /dev/null, as
# for a background job without job control: one in a background group that
# reads or configures the terminal would be stopped (SIGTTIN/SIGTTOU).
set -m
env AH_HOME="$ah_home" \
  WEBUI_URL="http://127.0.0.1:$dead_port/" \
  PLAYWRIGHT_TEST=1 \
  "$executable" </dev/null >"$stdout_log" 2>"$stderr_log" &
app_pid=$!
set +m
app_group="$app_pid"

# 3. Wait for the record and the notification line.
deadline=$((SECONDS + TIMEOUT_SECONDS))
while ((SECONDS < deadline)); do
  if [[ -s "$record" ]] && grep -qF "$NOTIFICATION_LINE" "$stdout_log"; then
    break
  fi
  kill -0 "$app_pid" 2>/dev/null || break
  remember_app_tree
  sleep 0.5
done

report() {
  echo "--- stdout ($stdout_log) ---" >&2
  tail -n 40 "$stdout_log" >&2 || true
  echo "--- stderr ($stderr_log) ---" >&2
  tail -n 40 "$stderr_log" >&2 || true
  if [[ -f "$record" ]]; then
    echo "--- record ($record) ---" >&2
    cat "$record" >&2
  fi
}

# 4. Assert the record and the notification.
if [[ ! -s "$record" ]]; then
  report
  fail "no $record within ${TIMEOUT_SECONDS}s"
fi
state="$(plutil -extract problem.state raw -o - "$record" 2>/dev/null || true)"
recorded_path="$(plutil -extract problem.expectedPath raw -o - "$record" 2>/dev/null || true)"
if [[ "$state" != "missing" ]]; then
  report
  fail "record state is '$state', expected 'missing'"
fi
if [[ "$recorded_path" != "$expected_path" ]]; then
  report
  fail "record expectedPath is '$recorded_path', expected '$expected_path'"
fi
echo "PASS: record state missing, expectedPath $recorded_path"
if ! grep -qF "$NOTIFICATION_LINE" "$stdout_log"; then
  report
  fail "stdout has no line '$NOTIFICATION_LINE'"
fi
echo "PASS: stdout: $(grep -F "$NOTIFICATION_LINE" "$stdout_log" | head -n 1)"

# 5. Quit the app (by pid) and check that nothing it started is left.
remember_app_tree
kill -TERM "$app_pid"
for _ in $(seq 1 50); do
  kill -0 "$app_pid" 2>/dev/null || break
  sleep 0.2
done
if kill -0 "$app_pid" 2>/dev/null; then
  fail "the app (pid $app_pid) did not quit within 10 s of SIGTERM"
fi
app_pid=""
sleep 1
if leftovers="$(pgrep -fl "$work/")"; then
  fail "processes from the copy are still running: $leftovers"
fi
echo "PASS: the app quit and left no process behind"
