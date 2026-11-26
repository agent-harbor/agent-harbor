#!/usr/bin/env bash
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# RA-M1b (milestones/2026-11-25-Single-Instance-Work.milestones.org), the check
# `a_session_holds_no_daemon_db_connection_while_the_daemon_runs`: with the
# daemon running, one `ah claude` session around the stand-in agent holds no
# descriptor on daemon.sqlite or its WAL in its wrapper processes (the outer
# `ah claude`, the inner `ah claude --no-record` and the command-tree
# supervisor). The daemon itself is excluded, and so is the session proxy
# (`llm-api-proxy`): it may hold the file read-only until RA-M7, which extends
# the check to it.
#
#   descriptors.sh            exit 0: no wrapper process holds the file
#                             exit 1: one does (each descriptor is printed)
#
# Environment: AH (the ah binary, default `command -v ah`), SETTLE (seconds the
# session runs before it is read, default 45), KEEP=1 (keep the run directory).
#
# The session runs in its own tmux server, in an isolated home, with its own
# daemon and log (AH_LOG_FILE); only processes of this run are signalled, the
# daemon through the pid file inside the run directory.
set -u
here=$(cd "$(dirname "$0")" && pwd)
AH=${AH:-$(command -v ah)}
SETTLE=${SETTLE:-45}
run=$(mktemp -d "${TMPDIR:-/tmp}/ah-descriptors.XXXXXX")
sock="ah-desc-$$"
mark="AH_DESCRIPTORS_CHECK=$$"
mkdir -p "$run/home/.claude/projects" "$run/ws" "$run/xdg-run"
chmod 700 "$run/xdg-run"
git -C "$run/ws" init -q
cleanup() {
  for p in $(ls /proc | grep -E '^[0-9]+$'); do
    (tr '\0' '\n' <"/proc/$p/environ" 2>/dev/null | grep -qx "$mark") 2>/dev/null && kill "$p" 2>/dev/null
  done
  tmux -L "$sock" kill-server 2>/dev/null
  # The daemon does not carry the mark: stop it through the pid file in this run.
  pf="$run/home/.local/state/agent-harbor/server.pid"
  if [ -r "$pf" ]; then
    dp=$(grep -o '[0-9]\+' "$pf" | head -1)
    [ -n "$dp" ] && tr '\0' ' ' <"/proc/$dp/cmdline" 2>/dev/null | grep -q -- "$run" && kill "$dp" 2>/dev/null
  fi
  [ "${KEEP:-0}" = 1 ] || rm -rf "$run"
}
trap cleanup EXIT
# "With the daemon running": start it first, as every session after the first of
# a host finds it. The launch that starts the daemon itself registers before
# the daemon answers and writes the registry directly (the fallback), which
# is a different check.
env_run="HOME=$run/home XDG_CONFIG_HOME=$run/home/.config XDG_DATA_HOME=$run/home/.local/share XDG_STATE_HOME=$run/home/.local/state XDG_CACHE_HOME=$run/home/.cache XDG_RUNTIME_DIR=$run/xdg-run AH_LOG_FILE=$run/ah.log AH_BIN=$AH $mark"
env $env_run "$AH" session list >/dev/null 2>&1 || true
pf="$run/home/.local/state/agent-harbor/server.pid"
for _ in $(seq 1 60); do
  [ -r "$pf" ] && break
  sleep 0.5
done
sleep 3
tmux -L "$sock" new-session -d -s s1 -x 200 -y 50 -c "$run/ws" \
  "env HOME=$run/home XDG_CONFIG_HOME=$run/home/.config XDG_DATA_HOME=$run/home/.local/share XDG_STATE_HOME=$run/home/.local/state XDG_CACHE_HOME=$run/home/.cache XDG_RUNTIME_DIR=$run/xdg-run AH_LOG_FILE=$run/ah.log AH_BIN=$AH $mark AH_CLAUDE_BINARY=$here/stand-in-agent $AH claude --no-sandbox --working-copy in-place --fs-snapshots disable --home-isolation host --description=descriptors-check 2>$run/s1.err; sleep infinity"
sleep "$SETTLE"
status=0
checked=0
for p in $(ls /proc | grep -E '^[0-9]+$'); do
  (tr '\0' '\n' <"/proc/$p/environ" 2>/dev/null | grep -qx "$mark") 2>/dev/null || continue
  cmd=$(tr '\0' ' ' <"/proc/$p/cmdline" 2>/dev/null)
  case "$cmd" in
  *"daemon serve"* | *llm-api-proxy* | *stand-in-agent* | "cat "*) continue ;;
  esac
  checked=$((checked + 1))
  for fd in /proc/$p/fd/*; do
    target=$(readlink "$fd" 2>/dev/null) || continue
    case "$target" in
    *daemon.sqlite | *daemon.sqlite-wal | *daemon.sqlite-shm)
      echo "FAIL pid=$p holds ${target##*/} (fd ${fd##*/}): $(echo "$cmd" | cut -c1-90)"
      status=1
      ;;
    esac
  done
done
if [ "$checked" -eq 0 ]; then
  echo "FAIL no wrapper process of the session was found (did it start? $(head -c 300 "$run/s1.err"))"
  status=1
fi
[ "$status" -eq 0 ] && echo "ok: $checked wrapper process(es) hold no descriptor on daemon.sqlite"
exit "$status"
