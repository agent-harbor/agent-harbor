#!/usr/bin/env bash
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# Docker-free test of the shared devcontainer entrypoint
# (packaging/devcontainers/shared/ah-container-entrypoint.sh) against
# specs/Nix-Devcontainer/Devcontainer-Design.md § Requirements on a
# devcontainer definition, items 4 and 5 (plan: WA3f in
# milestones/2026-10-06-Workspace-and-Execution-Profiles.milestones.org).
#
# Usage: bash packaging/devcontainers/tests/ah-container-entrypoint-test.sh [ENTRYPOINT]
#
# ENTRYPOINT defaults to the shared script; pass an older copy to see the
# matrix fail (the negative control).
#
# Mocks (justified): `agentharborfs-daemon` is a fake script on PATH that
# binds the socket with socat and records its arguments, PID and signals,
# because this test checks the entrypoint's policy (arguments, ownership,
# readiness, restart, give-up, dispatch, shutdown) without building the
# daemon. The real daemon, as `agent` in a container with no /dev/fuse and no
# SYS_ADMIN, is covered by ah-container-entrypoint-docker-test.sh.
#
# Run as an unprivileged user, the daemon account is the current user
# (AH_CONTAINER_DAEMON_USER/GROUP); run as root (e.g. in a container with
# `agent` and `ah-enroll-client`), the test also checks the drop to `agent`.

set -euo pipefail

here="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
repo="$(cd "$here/../../.." && pwd)"
entrypoint="${1:-$repo/packaging/devcontainers/shared/ah-container-entrypoint.sh}"
entrypoint="$(cd "$(dirname "$entrypoint")" && pwd)/$(basename "$entrypoint")"

for tool in socat setpriv flock stat mktemp getent; do
  command -v "$tool" >/dev/null || {
    echo "SKIP: $tool is not on PATH" >&2
    exit 0
  }
done

scratch="$(mktemp -d "${TMPDIR:-/tmp}/ah-entrypoint-test.XXXXXX")"
started_pids=()
cleanup() {
  local pid
  for pid in "${started_pids[@]}"; do
    kill -TERM "$pid" 2>/dev/null || true
  done
  for pid in "${started_pids[@]}"; do
    wait "$pid" 2>/dev/null || true
  done
  rm -rf -- "${scratch:?}"
}
trap cleanup EXIT

failures=0
pass() { printf 'ok   %s\n' "$1"; }
fail() {
  printf 'FAIL %s\n' "$1"
  failures=$((failures + 1))
}
check() {
  local name="$1"
  shift
  if "$@"; then pass "$name"; else fail "$name"; fi
}

if [ "$(id -u)" -eq 0 ]; then
  as_root=1
  daemon_user=agent
  daemon_group=ah-enroll-client
  id -u agent >/dev/null 2>&1 && getent group ah-enroll-client >/dev/null || {
    echo "SKIP: run as root, the test needs the agent account and the ah-enroll-client group" >&2
    exit 0
  }
else
  as_root=0
  daemon_user="$(id -un)"
  daemon_group="$(id -gn)"
fi
daemon_uid="$(id -u "$daemon_user")"

# ── fakes ───────────────────────────────────────────────────────────────────
mkdir -p "$scratch/bin" "$scratch/nodaemon-bin"
cat >"$scratch/bin/agentharborfs-daemon" <<'FAKE'
#!/usr/bin/env bash
# Fake daemon: records its argv, PID, uid and no-new-privileges flag, then
# serves the socket.
set -u
socket="$1"
record="${FAKE_DAEMON_RECORD:?}"
nnp="$(sed -n 's/^NoNewPrivs:[[:space:]]*//p' /proc/self/status)"
printf 'start pid=%s uid=%s nnp=%s args=%s\n' "$$" "$(id -u)" "$nnp" "$*" >>"$record"
case "${FAKE_DAEMON_MODE:-serve}" in
exit-at-start) exit 42 ;;
never-bind) exec sleep 300 ;;
esac
child=""
on_signal() {
  printf 'signal %s pid=%s\n' "$1" "$$" >>"$record"
  [ -n "$child" ] && kill -TERM "$child" 2>/dev/null
  wait "$child" 2>/dev/null
  exit 0
}
trap 'on_signal TERM' TERM
trap 'on_signal INT' INT
trap 'on_signal HUP' HUP
# --pdeathsig: a SIGKILLed fake must not leave its listener behind.
setpriv --pdeathsig TERM socat "UNIX-LISTEN:$socket,fork,unlink-close=0" EXEC:cat &
child=$!
wait "$child"
FAKE
chmod +x "$scratch/bin/agentharborfs-daemon"

# The workload records its PID and environment, then runs until the file
# named by WORKLOAD_STOP exists and exits with the status written in it.
cat >"$scratch/bin/test-workload" <<'WORKLOAD'
#!/usr/bin/env bash
set -u
printf '%s\n' "$$" >"$WORKLOAD_MARKER"
printf '%s\n' "${AGENTHARBORFS_INTERPOSE_SOCKET:-}" >"$WORKLOAD_MARKER.socket"
trap 'exit 0' TERM INT HUP
while [ ! -e "$WORKLOAD_STOP" ]; do sleep 0.05; done
exit "$(cat "$WORKLOAD_STOP")"
WORKLOAD
chmod +x "$scratch/bin/test-workload"
base_path="$PATH"
# The "no daemon" case needs a PATH without any agentharborfs-daemon (a
# developer machine may have one installed).
nodaemon_path=""
IFS=: read -r -a path_dirs <<<"$base_path"
for dir in "${path_dirs[@]}"; do
  [ -n "$dir" ] && [ ! -e "$dir/agentharborfs-daemon" ] || continue
  nodaemon_path="${nodaemon_path:+$nodaemon_path:}$dir"
done

# ── helpers ─────────────────────────────────────────────────────────────────
# start_entrypoint NAME [ENV...] -- [COMMAND...]: runs the entrypoint in the
# background with its state in $scratch/NAME; sets ep_pid.
start_entrypoint() {
  local name="$1" dir="$scratch/$1"
  shift
  local env_args=()
  while [ $# -gt 0 ] && [ "$1" != -- ]; do
    env_args+=("$1")
    shift
  done
  [ "${1:-}" = -- ] && shift
  mkdir -p "$dir"
  env PATH="$scratch/bin:$base_path" \
    AGENTHARBORFS_STATE_DIR="$dir/state" \
    AH_CONTAINER_DAEMON_USER="$daemon_user" \
    AH_CONTAINER_DAEMON_GROUP="$daemon_group" \
    FAKE_DAEMON_RECORD="$dir/daemon.record" \
    WORKLOAD_MARKER="$dir/workload.pid" \
    WORKLOAD_STOP="$dir/stop" \
    "${env_args[@]}" \
    bash "$entrypoint" "$@" </dev/null >"$dir/out.log" 2>&1 &
  ep_pid=$!
  started_pids+=("$ep_pid")
}

wait_for() {
  local tries="$1"
  shift
  local i
  for ((i = 0; i < tries; i++)); do
    if "$@"; then return 0; fi
    sleep 0.1
  done
  return 1
}

alive() { kill -0 "$1" 2>/dev/null; }
exited() { ! kill -0 "$1" 2>/dev/null; }
daemon_starts() {
  local n
  n="$(grep -c '^start ' "$scratch/$1/daemon.record" 2>/dev/null)" || true
  echo "${n:-0}"
}
current_daemon_pid() { cat "$scratch/$1/state/agentharborfs-daemon.pid" 2>/dev/null || true; }
has_daemon_pid() { [ -n "$(current_daemon_pid "$1")" ]; }
has_starts() { [ "$(daemon_starts "$1")" -ge "$2" ]; }
pid_file_changed() {
  local now
  now="$(current_daemon_pid "$1")"
  [ -n "$now" ] && [ "$now" != "$2" ]
}
# Reap an entrypoint and set last_status (a command substitution would run
# `wait` in a subshell, which cannot reap the test's children).
# An entrypoint still running after 30 s is a failure: it is stopped with
# TERM (it is this test's own child) so that the matrix goes on.
last_status=""
status_of() {
  local i
  for ((i = 0; i < 300; i++)); do
    kill -0 "$1" 2>/dev/null || break
    sleep 0.1
  done
  kill -TERM "$1" 2>/dev/null || true
  set +e
  wait "$1"
  last_status=$?
  set -e
}
mode_owner() { stat -c '%a %u' -- "$1"; }

# ── 1. a normal start: Persistent store, ownership, modes, the socket ──────
start_entrypoint start -- test-workload
check "the workload starts" wait_for 100 test -s "$scratch/start/workload.pid"
record="$(cat "$scratch/start/daemon.record" 2>/dev/null || true)"
check "the daemon runs on a Persistent store under the state directory" \
  grep -q -- "--backstore-mode Persistent --backstore-root $scratch/start/state/store" <<<"$record"
check "the daemon has no branch view" bash -c '! grep -q -- --branch-view <<<"$1"' _ "$record"
check "the daemon runs as uid $daemon_uid" grep -q "uid=$daemon_uid " <<<"$record"
check "state directory is 2750 and owned by the daemon account" \
  test "$(mode_owner "$scratch/start/state")" = "2750 $daemon_uid"
check "store is 700 and owned by the daemon account (W1)" \
  test "$(mode_owner "$scratch/start/state/store" 2>/dev/null)" = "700 $daemon_uid"
check "socket is 660 and owned by the daemon account" \
  test "$(mode_owner "$scratch/start/state/agentharborfs.sock" 2>/dev/null)" = "660 $daemon_uid"
check "socket group is $daemon_group" \
  test "$(stat -c '%G' -- "$scratch/start/state/agentharborfs.sock" 2>/dev/null)" = "$daemon_group"
check "nothing under the state directory is owned by root" \
  test -z "$(find "$scratch/start/state" -user 0 2>/dev/null)"
check "the workload is given the socket" \
  test "$(cat "$scratch/start/workload.pid.socket")" = "$scratch/start/state/agentharborfs.sock"
check "the daemon's PID is recorded" test -n "$(current_daemon_pid start)"
check "the daemon runs with no-new-privileges (W3)" grep -q '^start .* nnp=1 ' <<<"$record"
check "readiness time is reported" grep -q 'agentharborfs-daemon ready in [0-9]* ms' "$scratch/start/out.log"

# ── 2. a death during the workload restarts the daemon on the same store ───
first_daemon="$(current_daemon_pid start)"
if [ -n "$first_daemon" ]; then kill -KILL "$first_daemon"; fi
check "a killed daemon is restarted" wait_for 100 pid_file_changed start "$first_daemon"
check "the restart uses the same store" \
  test "$(grep -c -- "--backstore-root $scratch/start/state/store" "$scratch/start/daemon.record" 2>/dev/null || true)" -ge 2
check "the workload keeps running across the restart" alive "$(cat "$scratch/start/workload.pid")"
check "the restarted daemon also runs with no-new-privileges (W3)" \
  bash -c '[ "$(grep -c "^start " "$1")" -ge 2 ] && ! grep -q "^start .* nnp=0 " "$1"' _ "$scratch/start/daemon.record"
check "the restart is recorded" grep -q 'exited with status .* while the container workload was running; restarting' "$scratch/start/out.log"

# ── 3. the workload's status is the container's; TERM stops the daemon ────
echo 7 >"$scratch/start/stop"
status_of "$ep_pid"
check "the entrypoint exits with the workload's status" test "$last_status" = 7
check "the daemon was stopped with TERM" grep -q '^signal TERM' "$scratch/start/daemon.record"
check "the socket is removed on exit" test ! -e "$scratch/start/state/agentharborfs.sock"

# ── 4. give up after three restarts within 60 s, without a request ─────────
kill_daemon_times() {
  local name="$1" times="$2" i pid
  for ((i = 0; i < times; i++)); do
    # Polled through functions, so each try re-reads the files (a
    # "$(...)" argument would be evaluated once). Generous bounds: on a
    # loaded host a restart can take seconds.
    wait_for 300 has_starts "$name" "$((i + 1))" || return 1
    wait_for 300 has_daemon_pid "$name" || return 1
    pid="$(current_daemon_pid "$name")"
    kill -KILL "$pid" 2>/dev/null || true
    wait_for 300 bash -c '[ "$(cat "$1" 2>/dev/null)" != "$2" ]' _ "$scratch/$name/state/agentharborfs-daemon.pid" "$pid" || true
  done
}
start_entrypoint giveup -- test-workload
wait_for 100 test -s "$scratch/giveup/workload.pid" || true
kill_daemon_times giveup 4 || true
check "after four deaths the daemon is not started a fifth time" \
  bash -c 'sleep 1; [ "$(grep -c "^start " "$1")" -eq 4 ]' _ "$scratch/giveup/daemon.record"
check "without a request the workload keeps running" \
  alive "$(cat "$scratch/giveup/workload.pid" 2>/dev/null || echo 0)"
check "the reason is recorded for ah branch create" \
  grep -q 'gave up after 3 restarts within 60s' "$scratch/giveup/state/agentharborfs-daemon.unavailable"
echo 0 >"$scratch/giveup/stop"
status_of "$ep_pid"
check "the container then ends with the workload's status" test "$last_status" = 0

# ── 5. give up with an agentharborfs request ends the container ────────────
start_entrypoint requested AH_FS_SNAPSHOTS=agentharborfs-interpose -- test-workload
wait_for 100 test -s "$scratch/requested/workload.pid" || true
kill_daemon_times requested 4 || true
check "with a request the container ends" wait_for 100 exited "$ep_pid"
status_of "$ep_pid"
check "with a request the status is non-zero" test "$last_status" -ne 0

# ── 5b. a named agentharborfs-fuse keeps setuid helpers usable (W3) ───────
# FUSE mounting needs the setuid fusermount3, so the flag is not set. When
# the test itself already runs with no-new-privileges (some sandboxes set
# it), every child inherits it and the exception cannot be observed.
start_entrypoint fuse AH_FS_SNAPSHOTS=agentharborfs-fuse -- test-workload
wait_for 100 test -s "$scratch/fuse/workload.pid" || true
if [ "$(sed -n 's/^NoNewPrivs:[[:space:]]*//p' /proc/self/status)" = 0 ]; then
  check "with agentharborfs-fuse named the daemon runs without no-new-privileges (W3)" \
    grep -q '^start .* nnp=0 ' "$scratch/fuse/daemon.record"
else
  echo "note: the test runs with no-new-privileges; the agentharborfs-fuse exception is checked by the Docker and NixOS tests"
fi
echo 0 >"$scratch/fuse/stop"
status_of "$ep_pid"

# ── 6. a start failure is fatal ────────────────────────────────────────────
start_entrypoint early FAKE_DAEMON_MODE=exit-at-start -- test-workload
status_of "$ep_pid"
check "a daemon exiting at start ends the container non-zero" test "$last_status" -ne 0
check "the start failure names the status" grep -q 'exited with status 42 before its control socket became usable' "$scratch/early/out.log"
check "the workload never ran" test ! -e "$scratch/early/workload.pid"

start_entrypoint timeout FAKE_DAEMON_MODE=never-bind AGENTHARBORFS_READY_TIMEOUT_SECONDS=1 -- test-workload
status_of "$ep_pid"
check "a daemon that never binds ends the container non-zero" test "$last_status" -ne 0
check "the timeout is reported" grep -q 'timed out after 1s' "$scratch/timeout/out.log"

mkdir -p "$scratch/nodaemon"
set +e
timeout 60 env PATH="$scratch/nodaemon-bin:$nodaemon_path" AGENTHARBORFS_STATE_DIR="$scratch/nodaemon/state" \
  AH_CONTAINER_DAEMON_USER="$daemon_user" AH_CONTAINER_DAEMON_GROUP="$daemon_group" \
  WORKLOAD_MARKER="$scratch/nodaemon/workload.pid" WORKLOAD_STOP="$scratch/nodaemon/stop" \
  bash "$entrypoint" "$scratch/bin/test-workload" </dev/null >"$scratch/nodaemon/out.log" 2>&1
nodaemon_status=$?
set -e
check "an image without the daemon fails at start" test "$nodaemon_status" -ne 0
check "and runs no workload" test ! -e "$scratch/nodaemon/workload.pid"
check "the missing daemon is named" grep -q 'agentharborfs-daemon is not on PATH' "$scratch/nodaemon/out.log"
check "the refusal says a hybrid-based image must add the daemon (W2)" \
  grep -q 'an image built on agent-harbor-nix-on-ubuntu-base must add the daemon in its own layer' "$scratch/nodaemon/out.log"

# ── 7. no command and no terminal: keep-alive until signalled ──────────────
start_entrypoint keepalive --
check "with no command and no tty the container is still running after 5 s" \
  bash -c 'sleep 5; kill -0 "$1"' _ "$ep_pid"
kill -TERM "$ep_pid" 2>/dev/null || true
status_of "$ep_pid"
check "TERM ends the keep-alive with status 0" test "$last_status" = 0
check "TERM reached the daemon" grep -q '^signal TERM' "$scratch/keepalive/daemon.record"

# ── 8. the copies installed by Family B and the hybrid are this script ─────
if [ "$entrypoint" = "$repo/packaging/devcontainers/shared/ah-container-entrypoint.sh" ]; then
  for copy in ubuntu-base nix-on-ubuntu-base; do
    check "packaging/devcontainers/$copy/scripts/ah-container-entrypoint.sh is the shared script" \
      cmp -s "$entrypoint" "$repo/packaging/devcontainers/$copy/scripts/ah-container-entrypoint.sh"
  done
fi

if [ "$as_root" -eq 0 ]; then
  echo "note: not root; the drop from root to agent is checked by the Docker test and the NixOS test"
fi

if [ "$failures" -gt 0 ]; then
  echo "$failures check(s) failed" >&2
  exit 1
fi
echo "all checks passed"
