#!/usr/bin/env bash
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# Docker test of the devcontainer entrypoint with the real AgentHarborFS
# daemon, against specs/Nix-Devcontainer/Devcontainer-Design.md
# § Requirements on a devcontainer definition, items 4 to 7 (plan: WA3f in
# milestones/2026-10-06-Workspace-and-Execution-Profiles.milestones.org).
#
# Usage:
#   bash packaging/devcontainers/tests/ah-container-entrypoint-docker-test.sh \
#     --image-tar <path from `nix build .#ah-devcontainer-entrypoint-test-image`> \
#     --bin-dir <cargo target dir holding ah, agentharborfs-daemon and
#                libagentharborfs_interpose_shim.so> \
#     [--entrypoint-script <older entrypoint, for the negative control>]
#
# The image is Family A's smallest variant (users, sudoers, entrypoint and
# environment; no `ah`). The test bind-mounts the `ah`, daemon and shim it is
# given at /usr/local/bin and /usr/local/lib, with the host's /nix/store
# read-only for their libraries (a dev build links against it). Containers
# are started as the Agent Harbor launcher starts them (`--user root`, no
# command, no terminal), with no /dev/fuse, no added capability and no
# relaxed confinement.
#
# It checks: the daemon runs as agent (uid 605) with no capability and with
# no-new-privileges, except when the sessions named agentharborfs-fuse; the
# state directory, store and socket ownership and modes; reachability from
# `docker exec` sessions (agent, ah-enroll, root) through the image ENV;
# `ah health`; `ah branch create` (no --exec) and `ah branch list` with the
# checkout unchanged; restart on the same store; give-up with and without a
# request; a fatal start; and it prints the cost record (the daemon's VmRSS
# after readiness and after 60 s idle, and the readiness time).
#
# A mutation through `ah branch create --exec` is not checked here: it does
# not keep the checkout unchanged yet (issues/2026-11-20-a-second-process-
# cannot-be-bound-to-an-existing-agentharborfs-interpose-branch.org, item 8;
# moved to WA3g).
#
# No mocks, except the fatal-start case, whose "daemon" is a script that
# exits 42, because a real daemon that fails at start on demand does not
# exist.
#
# Only containers this script creates are touched; they are removed by ID.

set -euo pipefail

image_tar=""
bin_dir=""
entrypoint_script=""
while [ $# -gt 0 ]; do
  case "$1" in
  --image-tar)
    image_tar="$2"
    shift 2
    ;;
  --bin-dir)
    bin_dir="$2"
    shift 2
    ;;
  --entrypoint-script)
    entrypoint_script="$2"
    shift 2
    ;;
  *)
    echo "unknown argument: $1" >&2
    exit 2
    ;;
  esac
done
[ -f "$image_tar" ] || {
  echo "--image-tar is required" >&2
  exit 2
}
for f in ah agentharborfs-daemon libagentharborfs_interpose_shim.so; do
  [ -e "$bin_dir/$f" ] || {
    echo "--bin-dir has no $f" >&2
    exit 2
  }
done

scratch="$(mktemp -d "${TMPDIR:-/tmp}/ah-entrypoint-docker-test.XXXXXX")"
containers=()
cleanup() {
  local id
  for id in "${containers[@]}"; do
    docker rm -f "$id" >/dev/null 2>&1 || true
  done
  rm -rf -- "${scratch:?}"
}
trap cleanup EXIT

image="$(docker load -i "$image_tar" | sed -n 's/^Loaded image: //p' | tail -n 1)"
[ -n "$image" ] || {
  echo "docker load reported no image" >&2
  exit 1
}

failures=0
pass() { printf 'ok   %s\n' "$1"; }
fail() {
  printf 'FAIL %s\n' "$1"
  failures=$((failures + 1))
}
check() {
  local name="$1"
  shift
  if "$@" >/dev/null 2>&1; then pass "$name"; else fail "$name"; fi
}

state=/tmp/agentharborfs-daemon

# start_container [docker run options...]: sets `cid`.
start_container() {
  local override=()
  if [ -n "$entrypoint_script" ]; then
    override=(--entrypoint /bin/tini -v "$entrypoint_script:/opt/ah-entrypoint-under-test.sh:ro")
  fi
  cid="$(docker run --detach --user root \
    -v /nix/store:/nix/store:ro \
    -v "$bin_dir/ah:/usr/local/bin/ah:ro" \
    -v "$bin_dir/agentharborfs-daemon:/usr/local/bin/agentharborfs-daemon:ro" \
    -v "$bin_dir/libagentharborfs_interpose_shim.so:/usr/local/lib/libagentharborfs_interpose_shim.so:ro" \
    "${override[@]}" "$@" "$image" \
    ${entrypoint_script:+-- bash /opt/ah-entrypoint-under-test.sh})"
  containers+=("$cid")
}

in_c() { docker exec "$cid" "$@"; }
as_agent() { docker exec -u agent -w /home/agent "$cid" "$@"; }

wait_for() {
  local tries="$1"
  shift
  local i
  for ((i = 0; i < tries; i++)); do
    if "$@" >/dev/null 2>&1; then return 0; fi
    sleep 0.2
  done
  return 1
}
socket_ready() { in_c test -S "$state/agentharborfs.sock"; }
daemon_pid() { in_c cat "$state/agentharborfs-daemon.pid" 2>/dev/null || true; }
running() { [ "$(docker inspect -f '{{.State.Running}}' "$cid")" = true ]; }
not_running() { ! running; }

# ── 1. a container as the launcher starts it ───────────────────────────────
start_container
check "the daemon's socket appears" wait_for 150 socket_ready
pid="$(daemon_pid)"
check "the daemon's PID is recorded" test -n "$pid"
check "the container has no /dev/fuse" in_c test ! -e /dev/fuse
check "the container's bounding set lacks CAP_SYS_ADMIN" \
  bash -c '[ $(( 0x$(docker exec "$1" sed -n "s/^CapBnd:[[:space:]]*//p" /proc/1/status) >> 21 & 1 )) -eq 0 ]' _ "$cid"
check "the daemon runs as uid 605" \
  bash -c '[ "$(docker exec "$1" sed -n "s/^Uid:[[:space:]]*\([0-9]*\).*/\1/p" /proc/"$2"/status)" = 605 ]' _ "$cid" "$pid"
check "the daemon holds no capability" \
  bash -c 'docker exec "$1" grep -Eq "^CapEff:[[:space:]]+0+$" /proc/"$2"/status' _ "$cid" "$pid"
check "the daemon runs with no-new-privileges (W3)" \
  bash -c 'docker exec "$1" grep -Eq "^NoNewPrivs:[[:space:]]+1$" /proc/"$2"/status' _ "$cid" "$pid"
check "the daemon runs on the Persistent store with no branch view" \
  bash -c 'docker exec "$1" cat /proc/"$2"/cmdline | tr "\0" " " | grep -q -- "--backstore-mode Persistent --backstore-root '"$state"'/store" &&
           ! docker exec "$1" cat /proc/"$2"/cmdline | tr "\0" " " | grep -q -- --branch-view' _ "$cid" "$pid"
check "state directory is agent:ah-enroll-client 2750" \
  bash -c '[ "$(docker exec "$1" stat -c "%U:%G:%a" '"$state"')" = agent:ah-enroll-client:2750 ]' _ "$cid"
check "store is agent:ah-enroll-client 700 (W1)" \
  bash -c '[ "$(docker exec "$1" stat -c "%U:%G:%a" '"$state"'/store)" = agent:ah-enroll-client:700 ]' _ "$cid"
check "ah-enroll cannot list the store (W1)" \
  bash -c '! docker exec -u ah-enroll "$1" ls '"$state"'/store' _ "$cid"
check "socket is agent:ah-enroll-client 660" \
  bash -c '[ "$(docker exec "$1" stat -c "%U:%G:%a" '"$state"'/agentharborfs.sock)" = agent:ah-enroll-client:660 ]' _ "$cid"
check "nothing under the state directory is owned by root" \
  bash -c '[ -z "$(docker exec "$1" find '"$state"' -user 0)" ]' _ "$cid"
check "with no command and no terminal the container is still running after 5 s" \
  bash -c 'sleep 5; [ "$(docker inspect -f "{{.State.Running}}" "$1")" = true ]' _ "$cid"

# Cost record (milestone WA3f): readiness time from the entrypoint's report,
# VmRSS now and after 60 s idle.
ready_ms="$(docker logs "$cid" 2>&1 | sed -n 's/.*agentharborfs-daemon ready in \([0-9]*\) ms.*/\1/p' | head -n 1)"
rss_ready="$(in_c sed -n 's/^VmRSS:[[:space:]]*//p' "/proc/$pid/status" 2>/dev/null || true)"

# ── 2. docker exec sessions find and reach the socket ──────────────────────
check "docker exec sessions get the socket from the image ENV" \
  bash -c '[ "$(docker exec -u agent "$1" printenv AGENTHARBORFS_INTERPOSE_SOCKET)" = '"$state"'/agentharborfs.sock ]' _ "$cid"
for user in agent ah-enroll root; do
  check "ah health in a docker exec session as $user reports the daemon running" \
    bash -c 'docker exec -u "$2" -e HOME=/tmp/ah-health-$2 "$1" ah health --json 2>&1 | grep -q "AgentHarborFS daemon: running"' _ "$cid" "$user"
done
check "ah health reports the environment and its source" \
  bash -c 'docker exec -u agent "$1" ah health --json 2>&1 | grep -q "execution environment: devcontainer (source: AH_EXECUTION_ENVIRONMENT)"' _ "$cid"

# ── 3. the branch commands that work today, with the checkout unchanged ────
as_agent bash -c 'mkdir -p work && cd work && git init -q && echo base > f.txt &&
  git -c user.email=t@example.com -c user.name=t add -A &&
  git -c user.email=t@example.com -c user.name=t commit -qm base' >/dev/null
tree_before="$(as_agent bash -c 'cd work && git rev-parse HEAD^{tree} && git status --porcelain')"
create_out="$(docker exec -u agent -w /home/agent/work "$cid" ah branch create --fs-snapshots agentharborfs-interpose --name wa3f-probe 2>&1)" &&
  create_ok=1 || create_ok=0
check "ah branch create --fs-snapshots agentharborfs-interpose (no --exec) succeeds" test "$create_ok" = 1
[ "$create_ok" = 1 ] || printf '%s\n' "$create_out" >&2
check "ah branch list shows the branch" \
  bash -c 'docker exec -u agent -w /home/agent/work "$1" ah branch list 2>&1 | grep -q wa3f-probe' _ "$cid"
check "the checkout is unchanged" \
  bash -c '[ "$(docker exec -u agent -w /home/agent "$1" bash -c "cd work && git rev-parse HEAD^{tree} && git status --porcelain")" = "$2" ]' _ "$cid" "$tree_before"

sleep 60
rss_idle="$(in_c sed -n 's/^VmRSS:[[:space:]]*//p' "/proc/$pid/status" 2>/dev/null || echo "(daemon gone)")"

# ── 4. a death during the workload restarts the daemon on the same store ───
in_c kill -KILL "$pid" 2>/dev/null || true
check "a killed daemon is restarted" \
  wait_for 150 bash -c 'p="$(docker exec "$1" cat '"$state"'/agentharborfs-daemon.pid 2>/dev/null)"; [ -n "$p" ] && [ "$p" != "$2" ]' _ "$cid" "$pid"
pid2="$(daemon_pid)"
check "the restarted daemon runs as uid 605" \
  bash -c '[ "$(docker exec "$1" sed -n "s/^Uid:[[:space:]]*\([0-9]*\).*/\1/p" /proc/"$2"/status)" = 605 ]' _ "$cid" "$pid2"
check "the restarted daemon runs with no-new-privileges (W3)" \
  bash -c 'docker exec "$1" grep -Eq "^NoNewPrivs:[[:space:]]+1$" /proc/"$2"/status' _ "$cid" "$pid2"
check "the restarted daemon uses the same store" \
  bash -c 'docker exec "$1" cat /proc/"$2"/cmdline | tr "\0" " " | grep -q -- "--backstore-root '"$state"'/store"' _ "$cid" "$pid2"
check "the branch created before the restart is still listed" \
  bash -c 'docker exec -u agent -w /home/agent/work "$1" ah branch list 2>&1 | grep -q wa3f-probe' _ "$cid"
check "the container keeps running" running

# ── 5. give up without a request: the container stays, branching reports why
for _ in 1 2 3 4; do
  p="$(daemon_pid)"
  [ -n "$p" ] || break
  in_c kill -KILL "$p" || true
  wait_for 100 bash -c 'p="$(docker exec "$1" cat '"$state"'/agentharborfs-daemon.pid 2>/dev/null || true)"; [ "$p" != "$2" ]' _ "$cid" "$p" || true
done
check "after the give-up the reason is recorded" \
  wait_for 50 docker exec "$cid" grep -q "gave up after 3 restarts within 60s" "$state/agentharborfs-daemon.unavailable"
check "without a request the container keeps running" bash -c 'sleep 2; [ "$(docker inspect -f "{{.State.Running}}" "$1")" = true ]' _ "$cid"
branch_down="$(docker exec -u agent -w /home/agent/work "$cid" ah branch create --fs-snapshots agentharborfs-interpose 2>&1 || true)"
check "ah branch create reports the recorded reason" \
  bash -c 'grep -q "the container.s AgentHarborFS daemon is not running" <<<"$1" && grep -q "gave up after 3 restarts within 60s" <<<"$1"' _ "$branch_down"
check "ah health reports the daemon not running, with the reason" \
  bash -c 'docker exec -u agent "$1" ah health --json 2>&1 | grep -q "AgentHarborFS daemon: not running.*gave up after 3 restarts"' _ "$cid"
docker stop -t 10 "$cid" >/dev/null
check "docker stop ends the keep-alive with status 0" \
  bash -c '[ "$(docker inspect -f "{{.State.ExitCode}}" "$1")" = 0 ]' _ "$cid"

# ── 6. give up with a request ends the container ───────────────────────────
start_container -e AH_FS_SNAPSHOTS=agentharborfs-interpose
wait_for 150 socket_ready || true
for _ in 1 2 3 4; do
  p="$(daemon_pid)"
  [ -n "$p" ] || break
  in_c kill -KILL "$p" 2>/dev/null || true
  wait_for 100 bash -c 'p="$(docker exec "$1" cat '"$state"'/agentharborfs-daemon.pid 2>/dev/null || true)"; [ "$p" != "$2" ]' _ "$cid" "$p" || true
done
check "with a request the container ends" wait_for 100 not_running
check "with a request the exit status is non-zero" \
  bash -c '[ "$(docker inspect -f "{{.State.ExitCode}}" "$1")" != 0 ]' _ "$cid"

# ── 6b. a named agentharborfs-fuse keeps setuid helpers usable (W3) ───────
# FUSE mounting needs the setuid fusermount3, so the daemon runs without
# no-new-privileges. The daemon itself is started the same way, so the
# container needs no /dev/fuse for this check.
start_container -e AH_FS_SNAPSHOTS=agentharborfs-fuse
check "with agentharborfs-fuse named the daemon's socket appears" wait_for 150 socket_ready
fuse_pid="$(daemon_pid)"
check "with agentharborfs-fuse named the daemon runs without no-new-privileges (W3)" \
  bash -c 'docker exec "$1" grep -Eq "^NoNewPrivs:[[:space:]]+0$" /proc/"$2"/status' _ "$cid" "$fuse_pid"
docker stop -t 10 "$cid" >/dev/null

# ── 7. a start failure is fatal ────────────────────────────────────────────
printf '#!/bin/sh\nexit 42\n' >"$scratch/failing-daemon"
chmod 0755 "$scratch/failing-daemon"
# The image's daemon is replaced by the failing script.
cid="$(docker run --detach --user root \
  -v /nix/store:/nix/store:ro \
  -v "$bin_dir/ah:/usr/local/bin/ah:ro" \
  -v "$scratch/failing-daemon:/usr/local/bin/agentharborfs-daemon:ro" \
  ${entrypoint_script:+--entrypoint /bin/tini -v "$entrypoint_script:/opt/ah-entrypoint-under-test.sh:ro"} \
  "$image" ${entrypoint_script:+-- bash /opt/ah-entrypoint-under-test.sh})"
containers+=("$cid")
check "a daemon that exits at start ends the container" wait_for 100 not_running
check "the fatal start's status is non-zero" \
  bash -c '[ "$(docker inspect -f "{{.State.ExitCode}}" "$1")" != 0 ]' _ "$cid"
check "the fatal start names the daemon's status" \
  bash -c 'docker logs "$1" 2>&1 | grep -q "exited with status 42 before its control socket became usable"' _ "$cid"

echo
echo "cost record (real agentharborfs-daemon, debug build, Persistent store, idle):"
echo "  readiness: ${ready_ms:-?} ms (entrypoint start of the daemon to a usable socket)"
echo "  VmRSS after readiness: ${rss_ready:-?}"
echo "  VmRSS after 60 s idle: ${rss_idle:-?}"
image_size="$(docker image inspect -f '{{.Size}}' "$image" 2>/dev/null || echo '?')"
echo "  test image $image: $image_size bytes"

if [ "$failures" -gt 0 ]; then
  echo "$failures check(s) failed" >&2
  exit 1
fi
echo "all checks passed"
