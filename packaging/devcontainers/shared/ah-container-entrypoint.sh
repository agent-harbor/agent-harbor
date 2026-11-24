#!/usr/bin/env bash
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# ah-container-entrypoint — the one entrypoint of every Agent Harbor
# devcontainer base image, run under `tini --` as the image's ENTRYPOINT:
#
#   - Family A (NixOS rootfs): nix/sc28-devcontainer-images.nix installs this
#     file through a wrapper that appends its tools to PATH;
#   - Family B (Ubuntu) and the nix-on-ubuntu hybrid: the Dockerfiles copy
#     packaging/devcontainers/{ubuntu-base,nix-on-ubuntu-base}/scripts/
#     ah-container-entrypoint.sh (nix-base is a symlink to nix-on-ubuntu-base),
#     which are byte-identical copies of this file
#     (packaging/devcontainers/tests/ah-container-entrypoint-test.sh checks).
#
# It implements specs/Nix-Devcontainer/Devcontainer-Design.md
# § Requirements on a devcontainer definition, items 4 and 5:
#
#   1. the SC10 carrier bootstrap, when AH_BOOTSTRAP_PAYLOAD_BASE64 is set;
#   2. the branch provider: `agentharborfs-daemon` on a Persistent store
#      (`--backstore-mode Persistent --backstore-root <state>/store`, no
#      `--branch-view`), run as the `agent` account and never as root, with
#      its state directory `2750`, its store `0700` and its socket `0660`,
#      all owned by `agent:ah-enroll-client`, and with no-new-privileges set
#      unless the sessions named `agentharborfs-fuse` (AH_FS_SNAPSHOTS);
#   3. dispatch: the given command; else the enrollment agent when a carrier
#      payload is set; else a login shell on a terminal; else a keep-alive
#      until signalled;
#   4. supervision: a daemon start failure is fatal; a death during the
#      workload is recorded and the daemon restarted on the same store; after
#      three restarts within 60 s it gives up, ending the container only when
#      the container's sessions requested an `agentharborfs*` provider
#      (AH_FS_SNAPSHOTS). The entrypoint exits with the workload's status.
#
# Files in the state directory (all owned by the daemon account):
#   agentharborfs.sock               the control socket (AGENTHARBORFS_INTERPOSE_SOCKET)
#   store/                           the persistent store
#   agentharborfs-daemon.log         the daemon's output, appended across restarts
#   agentharborfs-daemon.pid         the running daemon's PID
#   agentharborfs-daemon.unavailable the reason the daemon is not running, when
#                                    it is not; `ah branch create` and
#                                    `ah health` report it
#
# Environment:
#   AGENTHARBORFS_STATE_DIR              state directory (default /tmp/agentharborfs-daemon)
#   AGENTHARBORFS_READY_TIMEOUT_SECONDS  readiness timeout (default 10)
#   AH_FS_SNAPSHOTS                      the sessions' requested provider (item 3)
#   AH_CONTAINER_DAEMON_USER             the daemon account (default agent)
#   AH_CONTAINER_DAEMON_GROUP            the socket's group (default ah-enroll-client)
# The last two exist so that the Docker-free test can run this script as an
# unprivileged developer; an image never sets them.

set -euo pipefail

readonly restart_limit=3
readonly restart_window_seconds=60

state_dir="${AGENTHARBORFS_STATE_DIR:-/tmp/agentharborfs-daemon}"
daemon_user="${AH_CONTAINER_DAEMON_USER:-agent}"
daemon_group="${AH_CONTAINER_DAEMON_GROUP:-ah-enroll-client}"
socket_path="$state_dir/agentharborfs.sock"

daemon_pid=""
dispatch_pid=""
lock_fd=""
state_anchor=""
socket_identity=""
log_path=""
completed_pid=""
forwarded_signal=""
daemon_prefix=()
restart_times=()

report() {
  printf 'ah-container-entrypoint: %s\n' "$*" >&2
}

# The log is read as the daemon account: the state directory is writable by
# that account, so a root reader could be pointed at any file in its place.
daemon_log_tail() {
  if [ -n "$log_path" ]; then
    printf '%s\n' '--- agentharborfs-daemon log (last 50 lines) ---' >&2
    as_daemon_account tail -n 50 -- "$log_path" >&2 || true
  fi
}

# A start failure: report it and end the container (item 5, "At start").
fail_start() {
  report "$1"
  daemon_log_tail
  exit 1
}

now_ms() {
  local ns
  ns="$(date +%s%N)"
  printf '%s' "$((ns / 1000000))"
}

# Write <state>/<name> as the daemon account, so that nothing under the state
# directory is owned by root and root never opens, chmods or chowns a path
# in a directory that account can rewrite (a symlink swapped in between a
# check and the write would otherwise redirect root's write). The file takes
# the directory's group through its setgid bit. The temporary file is
# created in the directory itself and renamed over the target, so readers
# never see a partial reason.
write_state_file() {
  [ -n "$state_anchor" ] || return 0
  as_daemon_account "$BASH" -c '
    set -eu
    tmp="$(mktemp "$1/.$2.XXXXXX")"
    printf "%s\n" "$3" >"$tmp"
    chmod 0640 "$tmp"
    mv -f -- "$tmp" "$1/$2"' write-state-file "$state_dir" "$1" "$2" || true
}

# unlink(2) removes a symlink itself, never its target, so root may remove.
remove_state_file() {
  [ -n "$state_anchor" ] || return 0
  rm -f -- "${state_anchor:?}/${1:?}"
}

child_is_reaped() {
  [ -n "${completed_pid:-}" ] && [ "$1" = "$completed_pid" ]
}

# Wait for one child, at most `timeout_seconds`. A timer child signals us
# with USR1, which interrupts `wait`.
wait_for_child_with_timeout() {
  local pid="$1" timeout_seconds="$2" reaped_pid="" timer_pid
  trap ':' USR1
  (
    # The timer must not extend ownership of the state-directory lock.
    if [ -n "$lock_fd" ]; then exec {lock_fd}<&-; fi
    sleep "$timeout_seconds"
    kill -USR1 "$$" 2>/dev/null || true
  ) &
  timer_pid=$!
  set +e
  wait -p reaped_pid "$pid"
  set -e
  if [ -n "${reaped_pid:-}" ]; then
    kill -TERM "$timer_pid" 2>/dev/null || true
    wait "$timer_pid" 2>/dev/null || true
    trap - USR1
    return 0
  fi
  wait "$timer_pid" 2>/dev/null || true
  trap - USR1
  return 1
}

# Signal a direct child and reap it, escalating to TERM and then KILL. A
# direct child's PID cannot be reused before we reap it.
stop_and_reap() {
  local pid="$1" signal="$2"
  if [ -z "$pid" ] || child_is_reaped "$pid"; then
    return 0
  fi
  kill -"$signal" "$pid" 2>/dev/null || true
  if wait_for_child_with_timeout "$pid" 5; then
    return 0
  fi
  if [ "$signal" != TERM ]; then
    kill -TERM "$pid" 2>/dev/null || true
    if wait_for_child_with_timeout "$pid" 5; then
      return 0
    fi
  fi
  kill -KILL "$pid" 2>/dev/null || true
  wait "$pid" 2>/dev/null || true
}

# Remove the socket only when it is still the one our daemon bound, so that a
# replacement listener someone else started is never unlinked. The path goes
# through the locked directory inode, so a renamed state directory cannot
# redirect the removal.
remove_our_socket() {
  local anchored current
  [ -n "$socket_identity" ] && [ -n "$state_anchor" ] || return 0
  anchored="$state_anchor/agentharborfs.sock"
  [ ! -L "$anchored" ] && [ -S "$anchored" ] || return 0
  current="$(stat -Lc '%d:%i' -- "$anchored" 2>/dev/null)" || return 0
  if [ "$current" = "$socket_identity" ]; then
    rm -f -- "${anchored:?}"
  fi
  socket_identity=""
}

cleanup() {
  local status=$?
  local signal="${forwarded_signal:-TERM}"
  trap - EXIT HUP INT TERM
  stop_and_reap "$dispatch_pid" "$signal"
  dispatch_pid=""
  # The daemon is always stopped with TERM: it commits its store on TERM.
  stop_and_reap "$daemon_pid" TERM
  daemon_pid=""
  remove_our_socket
  remove_state_file agentharborfs-daemon.pid
  exit "$status"
}

forward_signal() {
  local interrupted_status=$?
  forwarded_signal="$1"
  if [ -n "$dispatch_pid" ] && ! child_is_reaped "$dispatch_pid"; then
    kill -"$1" "$dispatch_pid" 2>/dev/null || true
  fi
  if [ -n "$daemon_pid" ] && ! child_is_reaped "$daemon_pid"; then
    kill -TERM "$daemon_pid" 2>/dev/null || true
  fi
  return "$interrupted_status"
}

trap cleanup EXIT
trap 'forward_signal HUP' HUP
trap 'forward_signal INT' INT
trap 'forward_signal TERM' TERM

# ── 1. SC10 carrier bootstrap ───────────────────────────────────────────────
# A missing carrier is allowed for recipe sessions; a malformed one fails.
if [ -n "${AH_BOOTSTRAP_PAYLOAD_BASE64:-}" ] && command -v ah >/dev/null 2>&1; then
  ah server bootstrap-from-carrier --allow-missing-carrier
fi

# ── 2. The branch provider ──────────────────────────────────────────────────

# Accounts. The daemon runs as `daemon_user` with `daemon_group` among its
# groups. The entrypoint runs as root (the Agent Harbor launcher) or as that
# account (VS Code with the image's own user); any other user cannot meet
# the definition (item 5).
# A missing daemon is a start failure (item 5, "At start"). The deprecated
# nix-on-ubuntu hybrid base carries no daemon by design: only an image that
# adds it (the project's Layer 3) starts, so the bare hybrid refuses here
# (decision W2 (a), Zahary Karadjov, 2026-11-23).
command -v agentharborfs-daemon >/dev/null 2>&1 ||
  fail_start "agentharborfs-daemon is not on PATH; this container cannot branch (an image built on agent-harbor-nix-on-ubuntu-base must add the daemon in its own layer)"
daemon_uid="$(id -u "$daemon_user" 2>/dev/null)" ||
  fail_start "the AgentHarborFS daemon account '$daemon_user' does not exist"
daemon_primary_gid="$(id -g "$daemon_user")"
daemon_gid="$(getent group "$daemon_group" | cut -d: -f3)"
[ -n "$daemon_gid" ] || fail_start "the AgentHarborFS socket group '$daemon_group' does not exist"
current_uid="$(id -u)"
if [ "$current_uid" -eq 0 ]; then
  # Drop to the daemon account for the daemon alone; the entrypoint keeps
  # root for the rest of its work. Changing to a non-zero UID clears the
  # permitted and effective capabilities; the inheritable set is cleared
  # too, so the daemon holds no capability.
  daemon_prefix=(setpriv "--reuid=$daemon_uid" "--regid=$daemon_primary_gid" --init-groups --inh-caps=-all --)
elif [ "$current_uid" -ne "$daemon_uid" ]; then
  fail_start "the entrypoint runs as uid $current_uid, neither root nor the AgentHarborFS daemon account '$daemon_user' (uid $daemon_uid)"
fi

# Run a command as the daemon account (used for the reachability check).
as_daemon_account() {
  "${daemon_prefix[@]}" "$@"
}

# The daemon itself also runs with no-new-privileges (item 5; decision W3
# (a), Zahary Karadjov, 2026-11-23), so that neither it nor anything it
# starts can gain privileges through a setuid program: `agent` has
# passwordless `sudo` in the images, and a compromised daemon must not reach
# root through it. The one exception is a container whose sessions named
# `agentharborfs-fuse`: FUSE mounting needs the setuid `fusermount3`.
# The flag is set after the drop to the daemon account, which needs no
# privilege (prctl(2) PR_SET_NO_NEW_PRIVS;
# https://docs.kernel.org/userspace-api/no_new_privs.html).
daemon_launch_prefix=("${daemon_prefix[@]}")
if [ "${AH_FS_SNAPSHOTS:-}" != agentharborfs-fuse ]; then
  daemon_launch_prefix+=(setpriv --no-new-privs --)
fi

# The state directory: refuse links, foreign owners and writable-by-others
# modes; create it when missing.
if [ -L "$state_dir" ]; then
  fail_start "refusing symlinked AgentHarborFS state directory at $state_dir"
fi
if [ -e "$state_dir" ]; then
  [ -d "$state_dir" ] || fail_start "refusing non-directory AgentHarborFS state path at $state_dir"
  state_owner="$(stat -Lc '%u' -- "$state_dir")"
  [ "$state_owner" -eq "$daemon_uid" ] ||
    fail_start "refusing AgentHarborFS state directory owned by uid $state_owner at $state_dir"
  state_mode="$(stat -Lc '%a' -- "$state_dir")"
  if (((8#$state_mode & 0002) != 0)); then
    fail_start "refusing writable-by-others AgentHarborFS state directory mode $state_mode at $state_dir"
  fi
else
  mkdir -m 0700 -- "$state_dir" || fail_start "cannot create the AgentHarborFS state directory $state_dir"
fi

# Lock the directory inode itself: opening a lock file inside it would follow
# a hostile symlink before flock(1) saw the descriptor. Every later path goes
# through /proc/$$/fd/<lock>, which keeps naming this inode if the directory
# is renamed.
state_identity="$(stat -Lc '%d:%i' -- "$state_dir")"
exec {lock_fd}<"$state_dir"
flock --exclusive --nonblock "$lock_fd" ||
  fail_start "another entrypoint owns AgentHarborFS state directory $state_dir"
state_anchor="/proc/$$/fd/$lock_fd"
if [ "$(stat -Lc '%d:%i' -- "$state_anchor")" != "$state_identity" ] ||
  [ "$(stat -Lc '%d:%i' -- "$state_dir" 2>/dev/null || true)" != "$state_identity" ] ||
  [ -L "$state_dir" ]; then
  fail_start "AgentHarborFS state directory changed while acquiring its lock at $state_dir"
fi
if [ "$current_uid" -eq 0 ]; then
  chown "$daemon_uid:$daemon_gid" "$state_anchor"
else
  chgrp "$daemon_gid" "$state_anchor" ||
    fail_start "cannot give the AgentHarborFS state directory to group $daemon_group"
fi
chmod 2750 "$state_anchor"

# Ensure a state-directory entry is a real directory or file owned by the
# daemon account, creating it when missing.
ensure_owned_entry() {
  local name="$1" kind="$2" mode="$3" path="$state_anchor/$1" owner
  if [ -L "$path" ]; then
    fail_start "refusing symlinked AgentHarborFS $name at $state_dir/$name"
  fi
  if [ -e "$path" ]; then
    if [ "$kind" = dir ] && [ ! -d "$path" ]; then
      fail_start "refusing non-directory AgentHarborFS $name at $state_dir/$name"
    fi
    if [ "$kind" = file ] && [ ! -f "$path" ]; then
      fail_start "refusing non-file AgentHarborFS $name at $state_dir/$name"
    fi
    owner="$(stat -Lc '%u' -- "$path")"
    [ "$owner" -eq "$daemon_uid" ] ||
      fail_start "refusing AgentHarborFS $name owned by uid $owner at $state_dir/$name"
  fi
  # Create and set the entry as the daemon account (see write_state_file):
  # it owns the directory, and it is a member of the socket group.
  as_daemon_account "$BASH" -c '
    set -eu
    if [ ! -e "$1" ]; then
      if [ "$2" = dir ]; then mkdir -m 0700 -- "$1"; else : >"$1"; fi
    fi
    chgrp "$3" -- "$1"
    chmod "$4" -- "$1"' ensure-owned-entry "$state_dir/$name" "$kind" "$daemon_gid" "$mode" ||
    fail_start "cannot set up AgentHarborFS $name at $state_dir/$name as $daemon_user:$daemon_group mode $mode"
}

# The store is the daemon account's alone (decision W1, Zahary Karadjov,
# 2026-11-23): everyone else reaches branches through the socket, which
# applies the branch rules. The leading zeros clear the setgid bit the
# directory inherits from the state directory; GNU chmod keeps a directory's
# setgid bit for a shorter numeric mode
# (https://www.gnu.org/software/coreutils/manual/html_node/Directory-Setuid-and-Setgid.html).
ensure_owned_entry store dir 00700
ensure_owned_entry agentharborfs-daemon.log file 0640
log_path="$state_dir/agentharborfs-daemon.log"
store_path="$state_dir/store"
remove_state_file agentharborfs-daemon.unavailable

# Remove a socket left by an earlier daemon: only a socket, only one the
# daemon account owns, and never one something still listens on.
remove_stale_socket() {
  local anchored="$state_anchor/agentharborfs.sock" owner
  if [ -L "$anchored" ]; then
    report "refusing symlinked AgentHarborFS socket at $socket_path"
    return 1
  fi
  [ -e "$anchored" ] || return 0
  if [ ! -S "$anchored" ]; then
    report "refusing to remove non-socket path at $socket_path"
    return 1
  fi
  owner="$(stat -Lc '%u' -- "$anchored")"
  if [ "$owner" -ne "$daemon_uid" ]; then
    report "refusing to remove AgentHarborFS socket owned by uid $owner at $socket_path"
    return 1
  fi
  if socat -u /dev/null "UNIX-CONNECT:$anchored" >/dev/null 2>&1; then
    report "AgentHarborFS socket is already active at $socket_path"
    return 1
  fi
  rm -f -- "${anchored:?}"
}

# The socket is usable when it is a socket the daemon account owns, in the
# locked directory, mode 0660 with our group, and both the daemon account
# and (under root) the in-container executor `ah-enroll` can connect.
socket_usable() {
  local anchored="$state_anchor/agentharborfs.sock" owner
  [ ! -L "$anchored" ] && [ -S "$anchored" ] || return 1
  [ "$(stat -Lc '%d:%i' -- "$state_dir" 2>/dev/null || true)" = "$state_identity" ] || return 1
  owner="$(stat -Lc '%u' -- "$anchored")" || return 1
  [ "$owner" -eq "$daemon_uid" ] || return 1
  # The daemon binds under umask 0027; the socket alone is opened to the
  # group, by its owner (see
  # write_state_file for why root does not chmod here).
  as_daemon_account chmod 0660 -- "$socket_path" 2>/dev/null || return 1
  [ "$(stat -Lc '%g' -- "$anchored")" -eq "$daemon_gid" ] || return 1
  as_daemon_account socat -u /dev/null "UNIX-CONNECT:$socket_path" >/dev/null 2>&1 || return 1
  if [ "$current_uid" -eq 0 ] && id -u ah-enroll >/dev/null 2>&1; then
    setpriv --reuid="$(id -u ah-enroll)" --regid="$(id -g ah-enroll)" --init-groups \
      socat -u /dev/null "UNIX-CONNECT:$socket_path" >/dev/null 2>&1 || return 1
  fi
}

ready_timeout="${AGENTHARBORFS_READY_TIMEOUT_SECONDS:-10}"
case "$ready_timeout" in
"" | *[!0-9]* | 0)
  fail_start "AGENTHARBORFS_READY_TIMEOUT_SECONDS must be a positive integer, got '$ready_timeout'"
  ;;
esac

# Start the daemon and wait until its socket is usable. On failure, sets
# `start_failure` and returns 1 with the daemon stopped and reaped.
start_failure=""
start_daemon() {
  local started_ms status
  start_failure=""
  if ! remove_stale_socket; then
    start_failure="the AgentHarborFS socket path $socket_path is not ours to replace"
    return 1
  fi
  started_ms="$(now_ms)"
  (
    # Only the entrypoint holds the state-directory lock.
    exec {lock_fd}<&-
    umask 0027
    # A non-interactive bash starts asynchronous children with SIGINT and
    # SIGQUIT ignored, and a `trap` in the subshell cannot undo that (bash
    # 5.3); env(1) restores the default dispositions before the exec.
    # The log is opened by the daemon account, never by root: a root open
    # of a path in the account's own directory could be redirected by a
    # symlink to any file, and the descriptor handed to the daemon.
    exec env --default-signal=HUP,INT,QUIT,TERM \
      "${daemon_launch_prefix[@]}" "$BASH" -c 'exec "$@" >>"$0" 2>&1' "$log_path" \
      agentharborfs-daemon "$socket_path" \
      --backstore-mode Persistent \
      --backstore-root "$store_path"
  ) &
  daemon_pid=$!
  while ! socket_usable; do
    if [ -n "$forwarded_signal" ]; then
      # Stopped while starting: the EXIT trap stops the daemon.
      exit 1
    fi
    if ! kill -0 "$daemon_pid" 2>/dev/null; then
      set +e
      wait "$daemon_pid"
      status=$?
      set -e
      daemon_pid=""
      start_failure="agentharborfs-daemon exited with status $status before its control socket became usable"
      return 1
    fi
    if (($(now_ms) - started_ms >= ready_timeout * 1000)); then
      stop_and_reap "$daemon_pid" TERM
      daemon_pid=""
      start_failure="timed out after ${ready_timeout}s waiting for an accessible Unix socket at $socket_path"
      return 1
    fi
    sleep 0.05
  done
  socket_identity="$(stat -Lc '%d:%i' -- "$state_anchor/agentharborfs.sock")"
  write_state_file agentharborfs-daemon.pid "$daemon_pid"
  remove_state_file agentharborfs-daemon.unavailable
  report "agentharborfs-daemon ready in $(($(now_ms) - started_ms)) ms (pid $daemon_pid, uid $daemon_uid, store $store_path, socket $socket_path)"
}

if ! start_daemon; then
  fail_start "$start_failure"
fi
export AGENTHARBORFS_INTERPOSE_SOCKET="$socket_path"

# ── 3. Dispatch ─────────────────────────────────────────────────────────────
keep_alive=0
if [ $# -gt 0 ]; then
  dispatch_command=("$@")
elif [ -n "${AH_BOOTSTRAP_PAYLOAD_BASE64:-}" ]; then
  dispatch_command=(ah server enrollment-agent --idle-shutdown never)
elif [ -t 0 ]; then
  if command -v bash >/dev/null 2>&1; then
    dispatch_command=(bash -l)
  else
    dispatch_command=(sh -l)
  fi
else
  # Nothing to run: stay up until signalled, so that a tool which attaches
  # later (VS Code, `docker exec`) finds the container running.
  keep_alive=1
  dispatch_command=(sleep infinity)
fi

(
  exec {lock_fd}<&-
  # Default signal dispositions for the workload (see start_daemon).
  exec env --default-signal=HUP,INT,QUIT,TERM "${dispatch_command[@]}"
) &
dispatch_pid=$!

# ── 4. Supervision ──────────────────────────────────────────────────────────
case "${AH_FS_SNAPSHOTS:-}" in
agentharborfs*) sessions_requested_agentharborfs=1 ;;
*) sessions_requested_agentharborfs=0 ;;
esac

# The daemon died during the workload: restart it on the same store, unless
# it has already been restarted `restart_limit` times within the window.
# Returns 1 when the entrypoint has given up on the daemon.
handle_daemon_death() {
  local status="$1" now kept=() t reason
  now="$SECONDS"
  for t in "${restart_times[@]}"; do
    if ((now - t < restart_window_seconds)); then kept+=("$t"); fi
  done
  restart_times=("${kept[@]}")
  reason="agentharborfs-daemon exited with status $status while the container workload was running"
  while :; do
    remove_our_socket
    remove_state_file agentharborfs-daemon.pid
    if ((${#restart_times[@]} >= restart_limit)); then
      reason="$reason; gave up after $restart_limit restarts within ${restart_window_seconds}s"
      report "$reason"
      daemon_log_tail
      write_state_file agentharborfs-daemon.unavailable "$reason"
      return 1
    fi
    restart_times+=("$SECONDS")
    report "$reason; restarting it on $store_path (restart ${#restart_times[@]} of $restart_limit within ${restart_window_seconds}s)"
    write_state_file agentharborfs-daemon.unavailable "$reason; restarting"
    if start_daemon; then
      return 0
    fi
    reason="$start_failure"
  done
}

while :; do
  completed_pid=""
  set +e
  if [ -n "$daemon_pid" ]; then
    wait -n -p completed_pid "$dispatch_pid" "$daemon_pid"
  else
    wait -n -p completed_pid "$dispatch_pid"
  fi
  completed_status=$?
  set -e

  if [ -z "${completed_pid:-}" ]; then
    # A trapped signal interrupted wait; it was forwarded. Keep waiting for
    # the workload to exit.
    continue
  fi
  if [ "$completed_pid" = "$dispatch_pid" ]; then
    dispatch_pid=""
    if [ "$keep_alive" -eq 1 ] && [ -n "$forwarded_signal" ]; then
      completed_status=0
    fi
    exit "$completed_status"
  fi
  # The daemon exited.
  daemon_pid=""
  if [ -n "$forwarded_signal" ]; then
    # Stopping: the signal reached the daemon too. Wait for the workload.
    continue
  fi
  if ! handle_daemon_death "$completed_status"; then
    if [ "$sessions_requested_agentharborfs" -eq 1 ]; then
      report "the container's sessions requested ${AH_FS_SNAPSHOTS}, which cannot run without the daemon; ending the container"
      exit 1
    fi
    report "the workload keeps running; ah branch create reports the reason above"
  fi
done
