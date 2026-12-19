#!/usr/bin/env bash
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

# The agent-iteration sudoers drop-in lets any process running as the
# developer run the root-owned copies of start-ah-fs-snapshots-daemon.sh and
# stop-ah-fs-snapshots-daemon.sh as root, without a password. Root must then
# never read, write or signal anything a path in the developer's directories
# names (findings F1-F3 of review-ahsec-dev-sudoers-root-owned-scripts):
#
# A. (F1, F2) The developer plants records next to the socket: a
#    `.launched` naming one of its own processes, a `.children` that is a
#    symlink to a root-owned file, a `.unit` naming another service whose
#    MainPID is a root process. stop, as root, ignores all of them ("not
#    running", exit 0): the root-owned file keeps its content, the planted
#    symlink stays, both processes keep running.
#    Mutation: make ahfsd_record_base print the socket path for root too;
#    stop then takes the developer's `.launched`, refuses to signal it and
#    exits 1, and this case fails.
# B. (F1) The record helpers as root, on developer paths: a write through a
#    symlink to a root-owned file leaves that file alone, and a read of a FIFO
#    returns at once with nothing (root's old `cat` blocked, then took the
#    developer's bytes); in root's state directory a symlinked record is
#    refused too.
#    Mutation: restore `printf '%s\n' "$content" >"$file"` (or `cat --
#    "$file"`) as root's branch of ahfsd_write_file (ahfsd_read_file).
# C. (F2) A record in root's state directory that names a root process other
#    than the installed daemon binary: stop refuses to signal it (exit 1), and
#    it keeps running. Then a record naming a root process that does run the
#    installed daemon binary: stop stops it (the positive control).
#    Mutation: delete the ahfsd_process_runs_exe_as_root check from
#    stop-ah-fs-snapshots-daemon.sh; stop then kills the first process.
# D. (F2) A legacy `.unit` record (no `.launched`) naming sshd.service, whose
#    MainPID is a root process running the installed daemon binary: stop
#    ignores the name and the process keeps running.
#    Mutation: delete the unit_name_ok refusal in the legacy MainPID path.
# E. (F3) start, as root, with the developer's socket directory a symlink to
#    a root-owned directory and the log directory a symlink to a root-owned
#    directory of logs: no log is removed, the socket directory keeps its mode
#    and gains no file, and the launch and unit records land in root's state
#    directory, from where stop (as root) then stops the daemon.
#    Mutation: restore `sudo rm -f "$LOG_DIR"/*.log`, `chmod 700
#    "$SOCKET_DIR"` or `UNIT_TRACK_FILE="$SOCKET_PATH.unit"` with `sudo tee`.
# F. (delta review D2) ah_prepare_root_state_dir, and stop through it, refuse
#    a state directory whose pre-existing parent is owned by another user (as
#    /run/agent-harbor is, by the enrollment daemon's service user) or is a
#    symlink, and root writes nothing below it.
#    Mutation: drop the ah_root_owned_dir_chain_ok check (or the `cd -P`
#    comparison, for the symlink) from ah_prepare_root_state_dir.
#
# Needs root, setpriv and a copy of `sleep` that runs under another name (the
# installed daemon binary stand-in, so that /proc/<pid>/exe names it); skipped
# otherwise, which the log says. uid 65534 stands in for the developer.
# Everything happens in a temporary directory: the install prefix and root's
# state directory are redirected there (CARGO_TARGET_DIR,
# AH_ITERATION_STATE_DIR, as the generated wrapper pins them), systemd-run,
# systemctl, sudo and daemonctl are stand-ins, and every process the test
# starts is killed by its PID on exit. Linux only.

set -euo pipefail

# Select this checkout's test snapshots daemon (and the worktree-isolated state
# paths): a test selects it itself, the dev shell does not
# (specs/FS-Snapshots/FS-Snapshots-Overview.md § "Development Mode").
export AH_DEV_MODE=1

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd "$SCRIPT_DIR/../.." && pwd)"
LOG_DIR="$REPO_ROOT/target/test-logs"
LOG_FILE="$LOG_DIR/root-daemon-records-$$-$(date +%s%N).log"
mkdir -p "$LOG_DIR"
: >"$LOG_FILE"

fail() {
  echo "FAIL: $*" >>"$LOG_FILE"
  echo "FAIL: $* (log: $LOG_FILE, $(wc -c <"$LOG_FILE") bytes)" >&2
  exit 1
}
skip() {
  echo "skip: $*" >>"$LOG_FILE"
  exit 0
}

[ "$(uname -s)" = "Linux" ] || skip "Linux only"
[ "$(id -u)" = "0" ] || skip "needs root (root's side of the sudoers drop-in is what is tested)"
DEV=65534
if ! command -v setpriv >/dev/null 2>&1 || ! setpriv --reuid=$DEV --regid=$DEV --clear-groups true 2>/dev/null; then
  skip "needs a working setpriv to act as uid $DEV"
fi

# shellcheck source=../lib/root-owned-install.sh
source "$REPO_ROOT/scripts/lib/root-owned-install.sh"
# shellcheck source=../lib/recorded-daemon-process.sh
source "$REPO_ROOT/scripts/lib/recorded-daemon-process.sh"

TMP_ROOT="$(mktemp -d "${TMPDIR:-/tmp}/root-daemon-records.XXXXXX")"
chmod 0755 "$TMP_ROOT"
# Root's state directory must be reached without symlinks.
TMP_ROOT="$(cd -P "$TMP_ROOT" && pwd -P)"
PIDS_FILE="$TMP_ROOT/pids"
: >"$PIDS_FILE"
cleanup() {
  local pid kid started
  while read -r pid; do
    while read -r kid started; do
      ahfsd_signal KILL "$kid" "$started" 2>/dev/null || true
    done < <(ahfsd_descendants "$pid")
    kill -KILL "$pid" 2>/dev/null || true
  done <"$PIDS_FILE"
  for f in "$TMP_ROOT"/mainpid-*; do
    [ -f "$f" ] && kill -KILL "$(cat "$f")" 2>/dev/null || true
  done
  rm -rf "$TMP_ROOT"
}
trap cleanup EXIT

ah_root_owned_dir_chain_ok "$TMP_ROOT" || skip "the temporary directory $TMP_ROOT is not on a root-owned path"

# The root-owned install (CARGO_TARGET_DIR of the generated wrapper).
INSTALL="$TMP_ROOT/install"
DAEMON_BIN="$INSTALL/target/release/ah-fs-snapshots-daemon"
CTL_BIN="$INSTALL/target/release/ah-fs-snapshots-daemonctl"
mkdir -p "$INSTALL/target/release"
cp -L "$(command -v sleep)" "$DAEMON_BIN"
chmod 0755 "$DAEMON_BIN"
"$DAEMON_BIN" 0 2>/dev/null || skip "a copy of sleep does not run under another name here"
DAEMON_PHYSICAL="$(cd -P "$INSTALL/target/release" && pwd -P)/ah-fs-snapshots-daemon"

# daemonctl stand-in: `ping` succeeds while the process whose PID is in
# $AH_TEST_MAINPID_FILE runs; the path queries are pinned by the environment.
# A killed daemon that its parent has not reaped yet (state Z or X, the field
# after the parenthesised command name in /proc/<pid>/stat) answers on no
# socket, although `kill -0` still succeeds on it. The stand-in systemd-run
# leaves the daemon an orphan, and how soon an orphan is reaped depends on the
# host's PID 1, so the zombie must count as gone.
cat >"$CTL_BIN" <<'EOF'
#!/bin/sh
case "$1" in
--socket-path)
  [ "${3:-}" = ping ] || exit 2
  pid="$(cat "$AH_TEST_MAINPID_FILE" 2>/dev/null)" || { echo "connection refused" >&2; exit 1; }
  state="$(sed -n 's/^.*) \(.\) .*$/\1/p' "/proc/$pid/stat" 2>/dev/null)"
  case "$state" in
  "" | Z | X)
    echo "connection refused" >&2
    exit 1
    ;;
  esac
  exit 0
  ;;
*) exit 2 ;;
esac
EOF
chmod 0755 "$CTL_BIN"

STUBS="$TMP_ROOT/stubs"
mkdir -p "$STUBS"
# We are root already: sudo just runs the command (and says so in the log).
cat >"$STUBS/sudo" <<'EOF'
#!/bin/sh
echo "sudo $*" >>"$AH_TEST_SUDO_LOG"
while [ $# -gt 0 ]; do
  case "$1" in
  -n | -v | --) shift ;;
  *) break ;;
  esac
done
[ $# -gt 0 ] || exit 0
exec "$@"
EOF
# systemd-run starts the installed daemon stand-in and remembers its PID.
cat >"$STUBS/systemd-run" <<'EOF'
#!/bin/sh
"$AH_TEST_DAEMON_BIN" 600 >/dev/null 2>&1 &
echo "$!" >"$AH_TEST_MAINPID_FILE"
EOF
# systemctl: the MainPID of a launched unit, or of sshd.service the PID in
# $AH_TEST_SSHD_PID; no unit is loaded otherwise.
cat >"$STUBS/systemctl" <<'EOF'
#!/bin/sh
case "$*" in
*MainPID*sshd.service*) echo "${AH_TEST_SSHD_PID:-0}" ;;
*MainPID*ah-fs-snapshots-daemon-*) cat "$AH_TEST_MAINPID_FILE" 2>/dev/null || echo 0 ;;
*MainPID*) echo 0 ;;
esac
exit 0
EOF
chmod 0755 "$STUBS/sudo" "$STUBS/systemd-run" "$STUBS/systemctl"
SAFE_PATH="$(ah_root_path)"
[ -n "$SAFE_PATH" ] || skip "no root-owned tool directory on this host"

# The developer's runtime directory and root's state directory.
DEVRUN="$TMP_ROOT/devrun"
SOCK="$DEVRUN/agentharborfsd/test-ws/ah-fs-snapshots-daemon"
STATE="$TMP_ROOT/root-state/iteration-test-ws"
mkdir -p "$(dirname "$SOCK")"
chown -R "$DEV:$DEV" "$DEVRUN"
VICTIM="$TMP_ROOT/victim"
printf 'original\n' >"$VICTIM"
chmod 0644 "$VICTIM"

as_dev() { setpriv --reuid=$DEV --regid=$DEV --clear-groups -- "$@"; }
remember() { echo "$1" >>"$PIDS_FILE"; }
alive() { [ -n "$(ahfsd_start_time "$1")" ]; }
victim_intact() { [ "$(cat "$VICTIM")" = original ] || fail "$1: root wrote into the root-owned $VICTIM: $(head -c 200 "$VICTIM")"; }
wait_started() {
  local n=0
  until alive "$1"; do
    n=$((n + 1))
    [ "$n" -lt 100 ] || fail "process $1 never started"
    sleep 0.05
  done
}

# run_script SCRIPT SOCKET MAINPID_FILE [ARG...]: run a daemon script as root
# the way the generated wrapper does (the caller's environment dropped, the
# install and state paths pinned), for uid $DEV. Sets RC and OUT.
run_script() {
  local script="$1" socket="$2" mainpid="$3"
  shift 3
  OUT="$TMP_ROOT/out.$(date +%s%N)"
  set +e
  env -i PATH="$STUBS:$SAFE_PATH" HOME=/root \
    SUDO_UID=$DEV SUDO_GID=$DEV SUDO_USER=nobody \
    XDG_RUNTIME_DIR="$DEVRUN" \
    CARGO_TARGET_DIR="$INSTALL/target" \
    AH_ITERATION_SOCKET_PATH="$socket" \
    AH_ITERATION_STATE_DIR="$STATE" \
    AGENTHARBORFS_FUSE_RUNTIME_DIR="$DEVRUN/fuse" \
    AH_FS_SNAPSHOTS_LOG_DIR="${AH_TEST_LOG_DIR:-$DEVRUN/logs}" \
    AH_TEST_MAINPID_FILE="$mainpid" AH_TEST_DAEMON_BIN="$DAEMON_BIN" \
    AH_TEST_SSHD_PID="${AH_TEST_SSHD_PID:-0}" AH_TEST_SUDO_LOG="$TMP_ROOT/sudo.log" \
    timeout 120 bash "$REPO_ROOT/scripts/$script" "$@" >"$OUT" 2>&1
  RC=$?
  set -e
  {
    echo "--- $script $* (rc=$RC)"
    cat "$OUT"
  } >>"$LOG_FILE"
}

# A root process running the installed daemon binary stand-in.
start_root_daemon() {
  "$DAEMON_BIN" 600 >/dev/null 2>&1 &
  LAST_PID=$!
  remember "$LAST_PID"
  wait_started "$LAST_PID"
}

# ── A. records the developer planted next to the socket ──────────────────────
as_dev sh -c 'sleep 600 & wait' >/dev/null 2>&1 &
dev_pid=$!
remember "$dev_pid"
wait_started "$dev_pid"
while [ -z "$(ahfsd_descendants "$dev_pid")" ]; do sleep 0.05; done
start_root_daemon
sshd_stand_in="$LAST_PID"
# shellcheck disable=SC2016 # expanded by that shell
as_dev sh -c 'printf "%s\n" "$1" >"$2.launched"; ln -s "$3" "$2.children"; echo sshd.service >"$2.unit"' \
  sh "$dev_pid $(ahfsd_start_time "$dev_pid")" "$SOCK" "$VICTIM"
AH_TEST_SSHD_PID="$sshd_stand_in" run_script stop-ah-fs-snapshots-daemon.sh "$SOCK" "$TMP_ROOT/mainpid-a"
victim_intact "case A"
[ -L "$SOCK.children" ] || fail "case A: root replaced the developer's $SOCK.children"
alive "$dev_pid" || fail "case A: root signalled the developer's process $dev_pid, named by the developer's record"
alive "$sshd_stand_in" || fail "case A: root signalled the MainPID of the unit the developer's record named"
if [ "$RC" -ne 0 ] || ! grep -q "is not running" "$OUT"; then
  fail "case A: stop took the developer's records into account (rc=$RC): $(tail -3 "$OUT")"
fi
[ -d "$STATE" ] && [ ! -L "$STATE" ] && [ "$(stat -c '%u %a' "$STATE")" = "0 755" ] ||
  fail "case A: root's state directory $STATE is missing or not root:root 0755"
echo "case A ok" >>"$LOG_FILE"

# ── B. the record helpers as root on developer paths ─────────────────────────
DEVDIR="$DEVRUN/b"
as_dev mkdir -p "$DEVDIR"
as_dev ln -s "$VICTIM" "$DEVDIR/record"
as_dev mkfifo "$DEVDIR/fifo"
set +e
(
  # Read by ah_run_as_real_user, as the daemon scripts set them.
  # shellcheck disable=SC2034
  REAL_UID=$DEV REAL_GID=$DEV
  printf 'evil\n' | ahfsd_write_file "$DEVDIR/record"
) >>"$LOG_FILE" 2>&1
set -e
victim_intact "case B (write through a developer symlink)"
[ -L "$DEVDIR/record" ] || fail "case B: the developer's symlink was replaced"
set +e
# shellcheck disable=SC2016 # expanded by that bash
read_out="$(REAL_UID=$DEV REAL_GID=$DEV timeout 10 bash -c \
  'source "$1/recorded-daemon-process.sh"; ahfsd_read_file "$2"' bash "$REPO_ROOT/scripts/lib" "$DEVDIR/fifo" 2>>"$LOG_FILE")"
read_rc=$?
set -e
[ "$read_rc" -ne 124 ] || fail "case B: root's read of a developer FIFO blocked (the developer could feed it)"
[ -z "$read_out" ] || fail "case B: root read something from a FIFO: $read_out"
ln -s "$VICTIM" "$STATE/planted.children"
set +e
printf 'evil\n' | ahfsd_write_file "$STATE/planted.children" >>"$LOG_FILE" 2>&1
set -e
victim_intact "case B (symlinked record in root's state directory)"
rm -f "$STATE/planted.children"
echo "case B ok" >>"$LOG_FILE"

# ── C. a root-owned record naming a process that is not the daemon ───────────
sleep 600 &
other_root=$!
remember "$other_root"
wait_started "$other_root"
printf '%s %s\n' "$other_root" "$(ahfsd_start_time "$other_root")" >"$STATE/daemon.launched"
run_script stop-ah-fs-snapshots-daemon.sh "$SOCK" "$TMP_ROOT/mainpid-c"
alive "$other_root" || fail "case C: stop signalled root process $other_root, which does not run $DAEMON_PHYSICAL"
[ "$RC" -ne 0 ] || fail "case C: stop reported success for a record naming another program"
rm -f "$STATE/daemon.launched"
start_root_daemon
daemon_pid="$LAST_PID"
printf '%s %s\n' "$daemon_pid" "$(ahfsd_start_time "$daemon_pid")" >"$STATE/daemon.launched"
run_script stop-ah-fs-snapshots-daemon.sh "$SOCK" "$TMP_ROOT/mainpid-c"
[ "$RC" -eq 0 ] || fail "case C: stop failed to stop the recorded daemon (rc=$RC): $(tail -3 "$OUT")"
! alive "$daemon_pid" || fail "case C: the recorded daemon $daemon_pid still runs"
[ ! -e "$STATE/daemon.launched" ] || fail "case C: the record of the stopped daemon was kept"
echo "case C ok" >>"$LOG_FILE"

# ── D. a legacy unit record naming another service ───────────────────────────
start_root_daemon
sshd_stand_in="$LAST_PID"
echo sshd.service >"$STATE/daemon.unit"
AH_TEST_SSHD_PID="$sshd_stand_in" run_script stop-ah-fs-snapshots-daemon.sh "$SOCK" "$TMP_ROOT/mainpid-d"
alive "$sshd_stand_in" || fail "case D: stop signalled the MainPID of sshd.service, named by a unit record"
grep -q "Ignoring unexpected unit name" "$OUT" || fail "case D: stop did not report the unexpected unit name"
rm -f "$STATE/daemon.unit"
echo "case D ok" >>"$LOG_FILE"

# ── E. start as root with the developer's directories redirected ─────────────
SOCKDIR_VICTIM="$TMP_ROOT/victim-socket-dir"
LOGS_VICTIM="$TMP_ROOT/victim-logs"
mkdir -p "$SOCKDIR_VICTIM" "$LOGS_VICTIM"
chmod 0755 "$SOCKDIR_VICTIM" "$LOGS_VICTIM"
echo keep >"$LOGS_VICTIM/keep.log"
E_SOCK="$DEVRUN/e/agentharborfsd/test-ws/ah-fs-snapshots-daemon"
as_dev mkdir -p "$DEVRUN/e/agentharborfsd"
as_dev ln -s "$SOCKDIR_VICTIM" "$DEVRUN/e/agentharborfsd/test-ws"
as_dev ln -s "$LOGS_VICTIM" "$DEVRUN/e-logs"
before="$(ls -A "$SOCKDIR_VICTIM")"
AH_TEST_LOG_DIR="$DEVRUN/e-logs" run_script start-ah-fs-snapshots-daemon.sh "$E_SOCK" "$TMP_ROOT/mainpid-e" --no-build --skip-mount
[ -f "$TMP_ROOT/mainpid-e" ] && remember "$(cat "$TMP_ROOT/mainpid-e")"
[ -f "$LOGS_VICTIM/keep.log" ] || fail "case E: root removed *.log in the directory the developer's log-directory symlink named"
[ "$(stat -c %a "$SOCKDIR_VICTIM")" = 755 ] ||
  fail "case E: root changed the mode of the directory the developer's socket-directory symlink named to $(stat -c %a "$SOCKDIR_VICTIM")"
[ "$(ls -A "$SOCKDIR_VICTIM")" = "$before" ] ||
  fail "case E: root wrote into the directory the developer's socket-directory symlink named: $(ls -A "$SOCKDIR_VICTIM")"
[ "$RC" -eq 0 ] || fail "case E: start failed (rc=$RC): $(tail -3 "$OUT")"
launched="$(cat "$TMP_ROOT/mainpid-e")"
read -r rec_pid _ <"$STATE/daemon.launched" || fail "case E: no launch record in $STATE"
[ "$rec_pid" = "$launched" ] || fail "case E: the launch record names $rec_pid, not the launched $launched"
grep -Eq '^ah-fs-snapshots-daemon-65534-[0-9]+-[0-9]+\.service$' "$STATE/daemon.unit" ||
  fail "case E: no unit record in $STATE"
run_script stop-ah-fs-snapshots-daemon.sh "$E_SOCK" "$TMP_ROOT/mainpid-e"
[ "$RC" -eq 0 ] || fail "case E: stop failed to stop the daemon start launched (rc=$RC): $(tail -3 "$OUT")"
! alive "$launched" || fail "case E: the launched daemon $launched still runs after stop"
echo "case E ok" >>"$LOG_FILE"

# ── F. a state directory whose parent root does not own ──────────────────────
# The prefix is a system directory only root can create, but a host component
# could own it (/run/agent-harbor is the enrollment daemon's RuntimeDirectory,
# owned by its service user). A parent owned by someone else, or a symlink,
# must be refused, and nothing written below it.
FOREIGN="$TMP_ROOT/foreign-prefix"
mkdir -p "$FOREIGN"
chown "$DEV:$DEV" "$FOREIGN"
if ah_prepare_root_state_dir "$FOREIGN/test-ws" >>"$LOG_FILE" 2>&1; then
  fail "case F: accepted a state directory under $FOREIGN, owned by uid $DEV"
fi
LINKED="$TMP_ROOT/linked-prefix"
mkdir -p "$TMP_ROOT/link-target"
ln -s "$TMP_ROOT/link-target" "$LINKED"
if ah_prepare_root_state_dir "$LINKED/test-ws" >>"$LOG_FILE" 2>&1; then
  fail "case F: accepted a state directory under the symlink $LINKED"
fi
[ -z "$(find "$TMP_ROOT/link-target" -mindepth 1 -print -quit)" ] ||
  fail "case F: root created its state directory through the symlink $LINKED"
STATE_SAVED="$STATE"
STATE="$FOREIGN/test-ws"
run_script stop-ah-fs-snapshots-daemon.sh "$SOCK" "$TMP_ROOT/mainpid-f"
STATE="$STATE_SAVED"
[ "$RC" -ne 0 ] || fail "case F: stop ran with its records under a parent owned by uid $DEV"
[ -z "$(find "$FOREIGN" -mindepth 1 -print -quit)" ] ||
  fail "case F: root wrote below $FOREIGN: $(find "$FOREIGN" -mindepth 1 | head -3)"
echo "case F ok" >>"$LOG_FILE"

echo PASS >>"$LOG_FILE"
