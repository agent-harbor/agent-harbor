#!/usr/bin/env bash
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# The brain's ACP agent on the --ah-acp-server route (run.sh):
#
#   ah-acp-agent.sh <ah> <adapter command>
#
# starts Agent Harbor's access point (`<ah> agent access-point`) on a private
# socket, then relays this process's stdio to it through
# `<ah> acp server --endpoint <socket> --daemonize disabled` (no daemon), and
# stops the access point when the relay ends, when it is told to stop, or when
# the brain that started it is gone.
#
# brain.py starts this script as its --agent-command, so the access point is
# started with the environment brain.py gives its agent. With --trace that
# holds Claude Code's OpenTelemetry export, pointed at the brain's own
# receiver (telemetry.claude_code_env). The access point passes its own
# environment on to the adapter it spawns, and so to Claude Code; it removes
# only Agent Harbor's control-plane variables and, when it injects the selected
# account's token, the other spellings of the Anthropic credential
# (crates/ah-agents/src/agent_init.rs, spawn_and_initialize;
# crates/ah-cli/src/agent/launch_credentials.rs, adapter_environment).
# `ah acp server` is only a client of the access point: nothing in its
# environment reaches the adapter. That is why the access point cannot be
# started before brain.py, as run.sh did until 2026-11-14: Claude Code then
# exported nothing and the brain bench rejected every run (milestones/
# 2026-11-02-Voice-Mode-Prototypes.milestones.org, VMP-M5 Implementation
# Details, Q11).
#
# Each brain gets its own access point on its own socket, ended with it, so
# no access point is shared between brains, and one brain's Claude Code
# reports only to that brain's receiver.
#
# AH_ACP_ACCOUNT, when set and not empty, pins the access point to that stored
# account: it is passed as `--account "$AH_ACP_ACCOUNT"`, and every session
# then runs on that account or fails, never on another (agent-harbor
# specs/ACP.md, "An operator's account pin"; ah after 2026-11-17). Unset, ah
# selects the account per session.
#
# Standard output is the ACP channel: the access point writes to standard
# error and reads nothing. Bash 3.2 compatible (macOS /bin/bash): no `wait -n`.
set -euo pipefail
if [[ $# -ne 2 ]]; then
  echo "usage: ah-acp-agent.sh <ah> <adapter command>" >&2
  exit 2
fi
ah_bin=$1
adapter=$2
brain=$PPID
self=$$

sock_dir=$(mktemp -d "${TMPDIR:-/tmp}/brain-ah-acp.XXXXXX")
sock="$sock_dir/acp.sock"
server=""
client=""
watchdog=""
# Only the processes this script started are signalled (never by pattern).
# The pin, when one is given. Expanded with ${pin[@]+...} below: bash 3.2
# with `set -u` treats an empty array as unset.
pin=()
if [[ -n "${AH_ACP_ACCOUNT:-}" ]]; then
  pin=(--account "$AH_ACP_ACCOUNT")
fi
stop() {
  local pid
  # A second TERM (the watchdog, or the bench's signal to the whole process
  # group arriving with it) must not cut this short before the socket
  # directory is removed.
  trap '' TERM INT
  for pid in "$client" "$watchdog" "$server"; do
    if [[ -n "$pid" ]]; then kill "$pid" 2>/dev/null || true; fi
  done
  # On SIGTERM the access point retires its adapters' process groups before
  # it exits, and if it is killed their group watchdogs retire them within
  # 4 s (agent-harbor specs/ACP.md, "Adapter Process Lifetime"). A released
  # ah up to 0.6.17 does neither: SIGTERM ends it at once, and the adapter
  # ends itself when the access point's end of its standard input closes,
  # which happens however the access point ends: claude-agent-acp's
  # connection.closed then runs its shutdown, which disposes of its Claude
  # Code sessions and exits (dist/index.js, 0.52.0; checked on m3 on
  # 2026-11-14 with ah 0.6.17: the adapter and its Claude Code were gone
  # within a second of the access point's SIGTERM or SIGKILL). Either way the
  # `wait` below returns within a few seconds.
  wait 2>/dev/null || true
  rm -rf "$sock_dir"
}
trap stop EXIT
trap 'exit 143' TERM
trap 'exit 130' INT

"$ah_bin" agent access-point --acp-uds "$sock" --acp-standard-agents false \
  --fs-snapshots disable --acp-agent-cmd "$adapter" ${pin[@]+"${pin[@]}"} </dev/null >&2 &
server=$!

# The brain may end without telling its agent (SIGKILL, or SIGTERM, which
# brain.py does not handle), and the relay does not end on its own when its
# input closes: it waits for the access point to close the connection. So
# this script also ends when the brain that started it is gone. `kill -0` is
# a builtin, so each check costs no process; the bench measures latency on
# the operator's desktop, where a `ps` every half second would cost about
# 1% of a core. A brain that was already gone when this script started has
# left it to launchd or init (PPID 1), which `kill -0` from an unprivileged
# user fails on (EPERM), so the script stops at once then too.
(
  while kill -0 "$brain" 2>/dev/null; do
    sleep 0.5
  done
  kill -TERM "$self" 2>/dev/null || true
) </dev/null >/dev/null 2>&1 &
watchdog=$!

for _ in $(seq 1 600); do
  [[ -S "$sock" ]] && break
  kill -0 "$server" 2>/dev/null || {
    echo "ah-acp-agent.sh: the Agent Harbor ACP server exited before listening" >&2
    exit 1
  }
  sleep 0.1
done
[[ -S "$sock" ]] || {
  echo "ah-acp-agent.sh: no Agent Harbor ACP server socket at $sock after 60s" >&2
  exit 1
}

# A background command's standard input is /dev/null unless it is redirected
# explicitly (bash manual, "Lists of Commands"), so the relay is given this
# script's own through fd 3.
exec 3<&0
"$ah_bin" acp server --endpoint "$sock" --daemonize disabled <&3 3<&- &
client=$!
exec 3<&-
status=0
wait "$client" || status=$?
client=""
exit "$status"
