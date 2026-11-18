#!/usr/bin/env bash
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# Contract test: the AH filesystem snapshots daemon's dev scripts stop only the
# daemon they recorded, never one found by name or pattern.
#
#   scripts/lib/recorded-daemon-process.sh
#   scripts/stop-ah-fs-snapshots-daemon.sh
#   scripts/kill-worktree-ah-fs-snapshots-daemons.sh
#   scripts/start-ah-fs-snapshots-daemon.sh   (macOS --skip-mount path only)
#
# Cases: a recorded daemon is stopped (gracefully, and by SIGKILL when it
# ignores SIGINT) and its orphaned child is reaped by the sweep; a stale record
# whose PID now names an unrelated process leaves that process alone; an
# unrecorded daemon on the socket makes both scripts refuse, and survives; a
# process that merely mentions the socket path is not mistaken for a daemon.
#
# Why stand-ins: the real daemon runs as root, so exercising these paths
# against it needs sudo and a built daemon, and stopping one on a shared host
# could hit another session's. The stand-ins are what the scripts see of a
# daemon: a process with the daemon's argv[0] and `--socket-path <socket>`
# arguments, and a `daemonctl` stub whose `ping` succeeds while the process
# serving the socket is alive (no real socket is bound). The PID, start-time,
# signalling, descendant and record-file logic under test is the real code, run
# against real processes. Every process this test starts is its own child and
# is stopped by its recorded PID on exit. No sudo is used.

set -euo pipefail

# Select this checkout's test snapshots daemon (and the worktree-isolated state
# paths): a test selects it itself, the dev shell does not
# (specs/FS-Snapshots/FS-Snapshots-Overview.md § "Development Mode").
export AH_DEV_MODE=1

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd "$SCRIPT_DIR/.." && pwd)"

# shellcheck source=lib/recorded-daemon-process.sh
source "$SCRIPT_DIR/lib/recorded-daemon-process.sh"

T="$(mktemp -d "${TMPDIR:-/tmp}/ahfsd-records-test.XXXXXX")" || {
  echo "mktemp failed" >&2
  exit 1
}
[ -d "$T" ] || exit 1

STARTED_PIDS=()
failures=0

# Stop a process this test started, together with its descendants.
stop_tree() {
  local pid="$1" kid started
  while read -r kid started; do
    ahfsd_signal KILL "$kid" "$started" 2>/dev/null || true
  done < <(ahfsd_descendants "$pid")
  started="$(ahfsd_start_time "$pid")"
  [ -z "$started" ] || ahfsd_signal KILL "$pid" "$started" || true
}

cleanup() {
  local pid
  for pid in "${STARTED_PIDS[@]}"; do
    stop_tree "$pid"
  done
  rm -rf -- "${T:?}"
}
trap cleanup EXIT

pass() { echo "ok   - $*"; }
fail() {
  echo "FAIL - $*" >&2
  failures=$((failures + 1))
}

TARGET="$T/target"
mkdir -p "$TARGET/release" "$T/state/run" "$T/state/logs" "$T/home"
export CARGO_TARGET_DIR="$TARGET"
export AHFSD_TEST_STATE="$T/state"
unset AGENTHARBORFS_FUSE_RUNTIME_DIR AH_FS_SNAPSHOTS_DAEMON_SOCKET AH_FS_SNAPSHOTS_LOG_DIR
SOCK="$T/state/run/ah-fs-snapshots-daemon"
DAEMON_BIN="$TARGET/release/ah-fs-snapshots-daemon"
CTL_BIN="$TARGET/release/ah-fs-snapshots-daemonctl"

# daemonctl stub: the path queries the scripts make, and `ping`.
cat >"$CTL_BIN" <<'EOF'
#!/usr/bin/env bash
state="$AHFSD_TEST_STATE"
case "${1:-}" in
print-socket-path) echo "$state/run/ah-fs-snapshots-daemon" ;;
print-fuse-runtime-dir) echo "$state/run/fuse-runtime" ;;
print-log-dir) echo "$state/logs" ;;
--socket-path)
  sock="$2"
  [ "${3:-}" = ping ] || exit 2
  pid="$(cat "$sock.serving" 2>/dev/null || true)"
  if [ -n "$pid" ] && kill -0 "$pid" 2>/dev/null; then
    exit 0
  fi
  echo "connection refused" >&2
  exit 1
  ;;
*) exit 2 ;;
esac
EOF

# Stand-in daemon: serves the socket (for the stub's ping) and has a child,
# as the real one has its FUSE host. Like the real daemon it keeps its own PID
# sidecar at `<socket>.pid` (a bare PID, written at startup and removed on
# exit), so a launch record kept at that path would be clobbered here too.
cat >"$DAEMON_BIN" <<'EOF'
#!/usr/bin/env bash
sock=""
while [ "$#" -gt 0 ]; do
  case "$1" in
  --socket-path) sock="$2"; shift 2 ;;
  *) shift ;;
  esac
done
echo "$$" >"$sock.pid"
echo "$$" >"$sock.serving"
if [ "${STANDIN_IGNORE_INT:-0}" = 1 ]; then
  trap '' INT
else
  trap 'rm -f "$sock.pid"; exit 0' INT
fi
sleep 600 &
while :; do wait; done
EOF
chmod +x "$CTL_BIN" "$DAEMON_BIN"

# Start a stand-in daemon for $SOCK whose argv[0] is the daemon binary, and set
# LAST_PID. With argument `ignore-int` it ignores SIGINT.
start_standin() {
  local ignore_int=0
  [ "${1:-}" != ignore-int ] || ignore_int=1
  (
    export STANDIN_IGNORE_INT="$ignore_int"
    exec -a "$DAEMON_BIN" bash "$DAEMON_BIN" --socket-path "$SOCK" --log-dir "$T/state/logs"
  ) >/dev/null 2>&1 </dev/null &
  local pid=$!
  disown "$pid" # no "Killed" job notices when it is stopped
  STARTED_PIDS+=("$pid")
  local n=0
  until [ "$(cat "$SOCK.serving" 2>/dev/null || true)" = "$pid" ]; do
    n=$((n + 1))
    [ "$n" -lt 100 ] || {
      echo "stand-in $pid never served" >&2
      return 1
    }
    sleep 0.05
  done
  # Its child must exist before anyone enumerates descendants.
  while [ -z "$(ahfsd_descendants "$pid")" ]; do sleep 0.05; done
  LAST_PID="$pid"
}

# Start an unrelated process (not a daemon) and set LAST_PID.
start_unrelated() {
  sleep 600 >/dev/null 2>&1 &
  LAST_PID=$!
  disown "$LAST_PID"
  STARTED_PIDS+=("$LAST_PID")
  until [ -n "$(ahfsd_start_time "$LAST_PID")" ]; do sleep 0.05; done
}

alive() { [ -n "$(ahfsd_start_time "$1")" ]; }

reset_state() {
  rm -f -- "$SOCK" "$SOCK.pid" "$SOCK.launched" "$SOCK.children" "$SOCK.serving" "$SOCK.unit" "$SOCK.launch-pid"
}

run_stop() { "$REPO_ROOT/scripts/stop-ah-fs-snapshots-daemon.sh" >"$T/out" 2>&1; }
run_sweep() { "$REPO_ROOT/scripts/kill-worktree-ah-fs-snapshots-daemons.sh" >"$T/out" 2>&1; }
show_out() { sed 's/^/       | /' "$T/out" >&2; }

# ── lib: a start-time mismatch is never signalled ───────────────────────────
start_unrelated
pid="$LAST_PID"
if ahfsd_signal KILL "$pid" "Thu Jan  1 00:00:00 1970" 2>/dev/null; then
  fail "ahfsd_signal signalled a PID whose start time does not match"
elif ! alive "$pid"; then
  fail "ahfsd_signal: unrelated PID $pid died"
else
  pass "ahfsd_signal refuses a start-time mismatch"
fi
printf '%s %s\n' "$pid" "Thu Jan  1 00:00:00 1970" >"$T/rec"
if [ -z "$(ahfsd_live_record "$T/rec")" ]; then
  pass "a stale record reads as no record"
else
  fail "ahfsd_live_record accepted a stale record"
fi
stop_tree "$pid"

# ── stop: a recorded daemon stops; the sweep reaps its orphaned child ───────
reset_state
start_standin
daemon="$LAST_PID"
child="$(ahfsd_descendants "$daemon" | awk '{print $1}')"
ahfsd_record_pid "$SOCK.launched" "$daemon"
if run_stop && ! alive "$daemon" && [ ! -e "$SOCK.launched" ]; then
  pass "stop: recorded daemon stopped gracefully, record removed"
else
  fail "stop: recorded daemon"
  show_out
fi
if grep -q "^$child " "$SOCK.children" 2>/dev/null && alive "$child"; then
  pass "stop: the daemon's orphaned child is recorded, not killed by stop"
else
  fail "stop: child record"
fi
if run_sweep && ! alive "$child" && [ ! -e "$SOCK.children" ]; then
  pass "sweep: recorded child killed"
else
  fail "sweep: recorded child"
  show_out
fi

# ── stop: SIGKILL after the grace period when SIGINT is ignored ─────────────
reset_state
start_standin ignore-int
daemon="$LAST_PID"
ahfsd_record_pid "$SOCK.launched" "$daemon"
if run_stop && ! alive "$daemon" && grep -q "forcefully stopped" "$T/out"; then
  pass "stop: SIGINT-ignoring recorded daemon force-killed"
else
  fail "stop: force kill"
  show_out
fi
run_sweep || true

# ── stop: a stale record naming an unrelated process leaves it alone ────────
reset_state
start_unrelated
unrelated="$LAST_PID"
printf '%s %s\n' "$unrelated" "Thu Jan  1 00:00:00 1970" >"$SOCK.launched"
if run_stop && alive "$unrelated" && [ ! -e "$SOCK.launched" ]; then
  pass "stop: stale record (start-time mismatch) ignored, unrelated PID alive"
else
  fail "stop: stale record"
  show_out
fi

# ── stop and sweep: an unrecorded daemon is reported, not killed ────────────
reset_state
start_standin
unrecorded="$LAST_PID"
printf '%s %s\n' "$unrelated" "Thu Jan  1 00:00:00 1970" >"$SOCK.launched"
if ! run_stop && alive "$unrecorded" && alive "$unrelated" &&
  grep -q "Refusing to stop it" "$T/out"; then
  pass "stop: refuses an unrecorded daemon (exit 1), it and the stale record's PID survive"
else
  fail "stop: unrecorded daemon"
  show_out
fi
if ! run_sweep && alive "$unrecorded" && grep -q "pid $unrecorded " "$T/out"; then
  pass "sweep: reports an unrecorded daemon (exit 1) and leaves it running"
else
  fail "sweep: unrecorded daemon"
  show_out
fi
stop_tree "$unrecorded"
stop_tree "$unrelated"

# ── sweep: a process that merely mentions the socket path is not a daemon ───
reset_state
bash -c 'sleep 600; :' _ --socket-path "$SOCK" >/dev/null 2>&1 </dev/null &
mention="$!"
disown "$mention"
STARTED_PIDS+=("$mention")
if run_sweep && alive "$mention"; then
  pass "sweep: ignores a non-daemon whose command line mentions the socket"
else
  fail "sweep: false positive on a mention"
  show_out
fi
stop_tree "$mention"

# ── start (macOS --skip-mount, no sudo): records the PID it launched ────────
if [ "$(uname -s)" = "Darwin" ]; then
  reset_state
  if HOME="$T/home" "$REPO_ROOT/scripts/start-ah-fs-snapshots-daemon.sh" --no-build --skip-mount \
    >"$T/out" 2>&1; then
    read -r rec_pid rec_started <"$SOCK.launched" || true
    STARTED_PIDS+=("${rec_pid:-0}")
    if [ "$rec_pid" = "$(cat "$SOCK.serving")" ] && ahfsd_is_same_process "$rec_pid" "$rec_started"; then
      pass "start: recorded the launched daemon's PID and start time"
    else
      fail "start: record does not name the launched daemon"
      show_out
    fi
    if HOME="$T/home" "$REPO_ROOT/scripts/start-ah-fs-snapshots-daemon.sh" --no-build --skip-mount \
      >"$T/out" 2>&1; then
      fail "start: a second start succeeded while the first runs"
    else
      pass "start: refuses while the daemon it started runs"
    fi
    if run_stop && ! alive "$rec_pid"; then
      pass "stop: stops the daemon start recorded"
    else
      fail "stop after start"
      show_out
    fi
    run_sweep || true
  else
    fail "start --no-build --skip-mount failed"
    show_out
  fi
fi

if [ "$failures" -ne 0 ]; then
  echo "$failures failure(s)" >&2
  exit 1
fi
echo "All daemon record checks passed."
