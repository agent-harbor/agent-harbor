#!/usr/bin/env bash
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# RA-M1b (milestones/2026-11-25-Single-Instance-Work.milestones.org), the check
# `a_session_holds_no_daemon_db_connection_while_the_daemon_runs`: with the
# daemon running, one `ah claude` session around the stand-in agent holds no
# descriptor on daemon.sqlite or its WAL in its wrapper processes (the outer
# `ah claude`, the inner `ah claude --no-record` and the command-tree
# supervisor), nor in the session proxy when the session starts one (the stand-in
# session starts the capture proxy on some hosts and not on others: the last line says
# which, and VERBOSE=1 lists every process checked; `llm-api-proxy`'s own `daemon_access`
# test holds the proxy to the same claim, a read-only connection it closes after 5 s
# idle). The daemon itself is excluded.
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
# Every process of the run is the binary under test: a login shell can export the
# installed pin's AH_BIN and AH_RUNTIME_ROOT (a Home Manager ~/.zshenv does), and `ah` hands
# the daemon, the inner launcher and the proxy to those. Both are set on the session's
# command line, as bench/idle-sessions/driver.sh does.
AH_ROOT=$(dirname "$(dirname "$(readlink -f "$AH")")")
SETTLE=${SETTLE:-45}
run=$(mktemp -d "${TMPDIR:-/tmp}/ah-descriptors.XXXXXX")
sock="ah-desc-$$"
mark="AH_DESCRIPTORS_CHECK=$$"
mkdir -p "$run/home/.claude/projects" "$run/ws" "$run/xdg-run"
chmod 700 "$run/xdg-run"
git -C "$run/ws" init -q
cleanup() {
  # Run once, whichever signal ends the script: a `timeout`, a closed terminal or a
  # monitor that gave up sends TERM or HUP, which does not run an EXIT trap by itself.
  trap - EXIT INT TERM HUP
  tmux -L "$sock" kill-server 2>/dev/null
  # Everything of this run, found two ways, and only this run's: a process that
  # carries the run's mark in its environment (the sessions and what they started),
  # and one whose command line names the run's own directory (the daemon: it is
  # started detached, and its environment is not the session's). The directory is
  # unique to this run (`mktemp -d`), so nothing else matches. Two daemons once
  # outlived their runs for ten hours on a host because the cleanup knew only the
  # daemon's pid file.
  # A wrapper that dies can start a daemon on demand a moment after the first one was
  # ended (one did, one second before the script exited, and outlived it), so end
  # them until two scans in a row, a second apart, find none.
  quiet=0
  for _ in $(seq 1 60); do
    found=0
    for p in $(ls /proc | grep -E '^[0-9]+$'); do
      [ "$p" = "$$" ] && continue
      if (tr '\0' '\n' <"/proc/$p/environ" 2>/dev/null | grep -qx "$mark") 2>/dev/null ||
        tr '\0' ' ' <"/proc/$p/cmdline" 2>/dev/null | grep -q -- "$run/"; then
        kill "$p" 2>/dev/null
        found=1
      fi
    done
    if [ "$found" = 0 ]; then quiet=$((quiet + 1)); else quiet=0; fi
    [ "$quiet" -ge 2 ] && break
    sleep 1
  done
  [ "${KEEP:-0}" = 1 ] || rm -rf "$run"
}
trap cleanup EXIT
trap 'exit 130' INT TERM HUP
# "With the daemon running": start it first, as every session after the first of
# a host finds it. The launch that starts the daemon itself registers before
# the daemon answers and writes the registry directly (the fallback), which
# is a different check.
# The proxy under test is the one built beside `ah`, not whichever the shell's environment names.
# The proxy under test is the one built beside `ah`, not whichever the shell's environment names.
proxy_env=""
[ -x "$(dirname "$AH")/llm-api-proxy" ] && proxy_env="AH_LLM_API_PROXY_BIN=$(dirname "$AH")/llm-api-proxy"
env_run="$proxy_env HOME=$run/home XDG_CONFIG_HOME=$run/home/.config XDG_DATA_HOME=$run/home/.local/share XDG_STATE_HOME=$run/home/.local/state XDG_CACHE_HOME=$run/home/.cache XDG_RUNTIME_DIR=$run/xdg-run AH_LOG_FILE=$run/ah.log AH_BIN=$AH AH_RUNTIME_ROOT=$AH_ROOT $mark"
env $env_run "$AH" session list >/dev/null 2>&1 || true
pf="$run/home/.local/state/agent-harbor/server.pid"
for _ in $(seq 1 60); do
  [ -r "$pf" ] && break
  sleep 0.5
done
sleep 3
tmux -L "$sock" new-session -d -s s1 -x 200 -y 50 -c "$run/ws" \
  "env $proxy_env HOME=$run/home XDG_CONFIG_HOME=$run/home/.config XDG_DATA_HOME=$run/home/.local/share XDG_STATE_HOME=$run/home/.local/state XDG_CACHE_HOME=$run/home/.cache XDG_RUNTIME_DIR=$run/xdg-run AH_LOG_FILE=$run/ah.log AH_BIN=$AH AH_RUNTIME_ROOT=$AH_ROOT $mark AH_CLAUDE_BINARY=$here/stand-in-agent $AH claude --no-sandbox --working-copy in-place --fs-snapshots disable --home-isolation host --description=descriptors-check 2>$run/s1.err; sleep infinity"
sleep "$SETTLE"
status=0
checked=0
proxy_checked=0
for p in $(ls /proc | grep -E '^[0-9]+$'); do
  (tr '\0' '\n' <"/proc/$p/environ" 2>/dev/null | grep -qx "$mark") 2>/dev/null || continue
  cmd=$(tr '\0' ' ' <"/proc/$p/cmdline" 2>/dev/null)
  case "$cmd" in
  *"daemon serve"* | *stand-in-agent* | "cat "*) continue ;;
  esac
  checked=$((checked + 1))
  case "$cmd" in *llm-api-proxy*) proxy_checked=$((proxy_checked + 1)) ;; esac
  [ "${VERBOSE:-0}" = 1 ] && echo "checked pid=$p: $(echo "$cmd" | cut -c1-110)"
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
if [ "$status" -eq 0 ]; then
  if [ "$proxy_checked" -gt 0 ]; then
    echo "ok: $checked process(es), the session proxy among them, hold no descriptor on daemon.sqlite"
  else
    echo "ok: $checked wrapper process(es) hold no descriptor on daemon.sqlite (proxy not started in this session)"
  fi
fi
exit "$status"
