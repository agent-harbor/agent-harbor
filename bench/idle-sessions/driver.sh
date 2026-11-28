#!/usr/bin/env bash
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# Idle-session bench (specs/Auto-Daemonization.md § Work that runs once per
# host). Starts N real `ah claude` sessions around a stand-in agent in an
# isolated home, lets them settle, and samples every process of the run.
#
#   driver.sh [N...]        default: 1 10 50
#
# Environment: AH (the ah binary, default `command -v ah`), OUT (results,
# default ./results), SETTLE (seconds after the burst sample before the idle
# sample, default 540; the first ten minutes of a session are its start-up
# burst), WINDOW (sample length, default 120), LOAD=1 (after the largest N,
# also sample under the transcript writer at 20 and 100 appends/s).
#
# Everything runs in one tmux server of its own (a socket named after this
# run); the server is killed at the end, which ends every session it started.
# Nothing outside the run is touched.
set -u
here=$(cd "$(dirname "$0")" && pwd)
AH=${AH:-$(command -v ah)}
# Every process of the run must be the binary under test. tmux starts each
# session through the login shell, and a zsh login reads ~/.zshenv, which on a
# Home Manager host exports the installed pin's AH_BIN and AH_RUNTIME_ROOT; an
# `ah` then hands the daemon, the inner launcher and the proxy to that binary.
# So both are set on each session's command line, and check_binary refuses a
# run in which any Agent Harbor process comes from another store path.
AH_REAL=$(readlink -f "$AH")
AH_ROOT=$(dirname "$(dirname "$AH_REAL")")
AH=$AH_ROOT/bin/$(basename "$AH")
OUT=${OUT:-$PWD/results}
SETTLE=${SETTLE:-540}
WINDOW=${WINDOW:-120}
run=$(mktemp -d "${TMPDIR:-/tmp}/ah-idle-sessions.XXXXXX")
sock="ah-idle-$$"
mark="AH_IDLE_BENCH=$$"
mkdir -p "$OUT" "$run/home/.claude/projects" "$run/ws" "$run/xdg-run"
chmod 700 "$run/xdg-run"
# Killing the tmux server ends the sessions, but not the daemon they started:
# it detaches, and would idle on (adding load to every later run) until the
# host reboots. So every process still carrying this run's marker is ended too.
cleanup() {
  local p
  tmux -L "$sock" kill-server 2>/dev/null
  sleep 2
  for p in /proc/[0-9]*; do
    [ -O "$p" ] || continue
    grep -qz "^$mark\$" "$p/environ" 2>/dev/null && kill -TERM "${p#/proc/}" 2>/dev/null
  done
}
trap cleanup EXIT
log() { echo "$(date -Is) $*" | tee -a "$OUT/driver.log"; }
have() { tmux -L "$sock" ls 2>/dev/null | wc -l; }
grow() {
  local i
  for i in $(seq $(($(have) + 1)) "$1"); do
    mkdir -p "$run/ws/s$i" && git -C "$run/ws/s$i" init -q
    tmux -L "$sock" new-session -d -s "s$i" -x 200 -y 50 -c "$run/ws/s$i" \
      "env HOME=$run/home XDG_CONFIG_HOME=$run/home/.config XDG_DATA_HOME=$run/home/.local/share XDG_STATE_HOME=$run/home/.local/state XDG_CACHE_HOME=$run/home/.cache XDG_RUNTIME_DIR=$run/xdg-run $mark AH_BIN=$AH AH_RUNTIME_ROOT=$AH_ROOT AH_CLAUDE_BINARY=$here/stand-in-agent $AH claude --no-sandbox --working-copy in-place --fs-snapshots disable --home-isolation host --description=idle-bench-s$i 2>$run/s$i.err; sleep infinity"
    sleep 1
  done
}
# Refuses the run (exit 3) when an Agent Harbor process carrying this run's
# marker executes from outside AH_ROOT, which would measure another binary.
check_binary() {
  local p exe bad=0
  for p in /proc/[0-9]*; do
    [ -O "$p" ] || continue
    grep -qz "^$mark\$" "$p/environ" 2>/dev/null || continue
    exe=$(readlink "$p/exe" 2>/dev/null) || continue
    case "$exe" in
    "$AH_ROOT"/*) ;;
    */agent-harbor-cli-*/*)
      log "refusing run: ${p#/proc/} runs $exe, not $AH_ROOT"
      bad=1
      ;;
    esac
  done
  [ "$bad" = 0 ] || exit 3
}
sample() {
  check_binary
  python3 -I "$here/sample.py" "$WINDOW" "$OUT/$1.json" "$mark"
  log "sampled $1 ($(have) sessions; load $(cut -d' ' -f1-3 /proc/loadavg))"
}
sizes=("${@:-1}")
[ $# -eq 0 ] && sizes=(1 10 50)
for n in "${sizes[@]}"; do
  grow "$n"
  log "N=$n running $(have)"
  sleep 120
  sample "burst-$n"
  sleep "$SETTLE"
  sample "idle-$n"
done
if [ "${LOAD:-0}" = 1 ]; then
  for rate in 20 100; do
    python3 -I "$here/writer.py" "$run/home/.claude/projects" 20 "$rate" $((WINDOW + 90)) >/dev/null &
    sleep 60
    sample "load$rate-${sizes[-1]}"
    wait
  done
fi
log done
