#!/usr/bin/env bash
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

# phone-dev-loop.sh - the fast loop for the phone PWA on a real phone
# (specs/Phone-PWA.md; milestones/2026-11-27-Agent-Harbor-Phone.milestones.org,
# PHN-M6).
#
# A development hub runs on THIS host and serves a CSR build from disk
# (AH_WEBUI_DIR), so a rebuild is live at once. One ssh session to the host the
# phone is plugged into carries two forwards:
#
#   phone http://localhost:PORT  --adb reverse-->  phone-host 127.0.0.1:PORT
#                                --ssh -R------->  this host's dev hub
#   this host 127.0.0.1:ADB_PORT --ssh -L------->  phone-host adb server :5037
#
# `http://localhost` is a secure context in Chrome, so the service worker, the
# install prompt, the microphone and the push API work with no DNS and no
# certificate. Playwright's Android API drives Chrome on the phone through the
# forwarded adb server (`_android.devices({ port: ADB_PORT })`).
#
# Nothing here gates anything: it is the inner loop. Gates apply when the work
# lands. Nothing is installed on the phone; `adb reverse` is undone by `down`.
#
# Usage:
#   scripts/phone-dev-loop.sh up --phone-host HOST [--port N] [--adb-port N]
#                                [--webui-dir DIR] [--ah BIN] [--serial SERIAL]
#                                [--remote-adb PATH] [--hub-only] [--dry-run]
#   scripts/phone-dev-loop.sh status
#   scripts/phone-dev-loop.sh down [--dry-run]
#
# Environment:
#   PHONE_DEV_LOOP_STATE   state directory (default ~/.local/state/phone-dev-loop)
#
# References: adb reverse and forward, https://developer.android.com/tools/adb ;
# secure contexts, https://www.w3.org/TR/secure-contexts/#is-origin-trustworthy ;
# Playwright Android, https://playwright.dev/docs/api/class-android

set -euo pipefail

STATE="${PHONE_DEV_LOOP_STATE:-$HOME/.local/state/phone-dev-loop}"
REPO_ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"

PORT=18443
ADB_PORT=15037
PHONE_HOST=""
WEBUI_DIR="$REPO_ROOT/webui/app/dist/client"
AH_BIN="${AH_BIN:-ah}"
SERIAL=""
REMOTE_ADB="adb"
DRY_RUN=0
HUB_ONLY=0

die() {
  echo "phone-dev-loop: $*" >&2
  exit 1
}
say() { echo "phone-dev-loop: $*"; }

# Run a command, or print it under --dry-run. Each word is printed quoted so the
# printed form is the exact command.
run() {
  if [ "$DRY_RUN" = 1 ]; then
    printf '+'
    printf ' %q' "$@"
    printf '\n'
  else
    "$@"
  fi
}

# The adb command line on the phone host, with the serial when one was given.
remote_adb() {
  local cmd
  cmd="$(printf '%q' "$REMOTE_ADB")"
  [ -n "$SERIAL" ] && cmd="$cmd -s $(printf '%q' "$SERIAL")"
  printf '%s' "$cmd"
}

parse() {
  while [ $# -gt 0 ]; do
    case "$1" in
    --phone-host)
      PHONE_HOST="${2:?}"
      shift 2
      ;;
    --port)
      PORT="${2:?}"
      shift 2
      ;;
    --adb-port)
      ADB_PORT="${2:?}"
      shift 2
      ;;
    --webui-dir)
      WEBUI_DIR="${2:?}"
      shift 2
      ;;
    --ah)
      AH_BIN="${2:?}"
      shift 2
      ;;
    --serial)
      SERIAL="${2:?}"
      shift 2
      ;;
    --remote-adb)
      REMOTE_ADB="${2:?}"
      shift 2
      ;;
    --dry-run)
      DRY_RUN=1
      shift
      ;;
    --hub-only)
      HUB_ONLY=1
      shift
      ;;
    *) die "unknown argument: $1" ;;
    esac
  done
  case "$PORT$ADB_PORT" in *[!0-9]*) die "ports must be numbers" ;; esac
}

pid_alive() { [ -f "$1" ] && kill -0 "$(cat "$1")" 2>/dev/null; }

# Start the development hub: a real `ah server start` with an isolated AH_HOME,
# on loopback only, serving WEBUI_DIR. No API key is set, so the hub is open on
# loopback, which only this host and the tunnel can reach.
start_hub() {
  [ -f "$WEBUI_DIR/index.html" ] || [ "$DRY_RUN" = 1 ] ||
    die "no CSR build at $WEBUI_DIR (run: just webui-build-csr)"
  local home="$STATE/hub-home"
  run mkdir -p "$home/sockets"
  if pid_alive "$STATE/hub.pid"; then
    say "dev hub already running (pid $(cat "$STATE/hub.pid"))"
    return
  fi
  local fleet_port=$((PORT + 1))
  if [ "$DRY_RUN" = 1 ]; then
    run env AH_HOME="$home" AH_WEBUI_DIR="$WEBUI_DIR" "$AH_BIN" server start \
      --rest-host 127.0.0.1 --rest-port "$PORT" --fleet-listen "127.0.0.1:$fleet_port" \
      --db-path "$home/daemon.sqlite" --acp-standard-agents=false
    return
  fi
  env HOME="$home" AH_HOME="$home" AH_WEBUI_DIR="$WEBUI_DIR" \
    AH_DAEMON_PID_FILE="$home/daemon.pid" AH_DAEMON_CONTROL_SOCK="$home/daemon.sock" \
    AH_DAEMON_DB_PATH="$home/daemon.sqlite" AH_SOCKET_DIR="$home/sockets" \
    AH_PREWARM_ENABLED=false \
    "$AH_BIN" server start --rest-host 127.0.0.1 --rest-port "$PORT" \
    --fleet-listen "127.0.0.1:$fleet_port" --db-path "$home/daemon.sqlite" \
    --acp-standard-agents=false --acp-agent-cmd /bin/echo --acp-uds "$home/acp.sock" \
    >"$STATE/hub.log" 2>&1 &
  echo $! >"$STATE/hub.pid"
  local i
  for i in $(seq 1 120); do
    if curl -fsS "http://127.0.0.1:$PORT/api/v1/healthz" >/dev/null 2>&1; then
      say "dev hub up at http://127.0.0.1:$PORT (log $STATE/hub.log)"
      return
    fi
    pid_alive "$STATE/hub.pid" || die "the dev hub exited; see $STATE/hub.log"
    sleep 2
  done
  die "the dev hub did not answer within 240 s; see $STATE/hub.log"
}

# One ssh session: -R puts the dev hub on the phone host's loopback, -L brings
# the phone host's adb server here. ControlPath=none keeps it our own session.
start_tunnel() {
  [ -n "$PHONE_HOST" ] || die "--phone-host is required"
  if pid_alive "$STATE/tunnel.pid"; then
    say "tunnel already running (pid $(cat "$STATE/tunnel.pid"))"
    return
  fi
  local args=(ssh -o ControlPath=none -o ExitOnForwardFailure=yes -o ServerAliveInterval=30
    -N -R "127.0.0.1:$PORT:127.0.0.1:$PORT" -L "127.0.0.1:$ADB_PORT:127.0.0.1:5037" "$PHONE_HOST")
  if [ "$DRY_RUN" = 1 ]; then
    run "${args[@]}"
    return
  fi
  "${args[@]}" >"$STATE/tunnel.log" 2>&1 &
  echo $! >"$STATE/tunnel.pid"
  echo "$PHONE_HOST" >"$STATE/phone-host"
  sleep 3
  pid_alive "$STATE/tunnel.pid" || die "the ssh tunnel exited; see $STATE/tunnel.log"
  say "tunnel up: $PHONE_HOST:$PORT -> dev hub, adb on 127.0.0.1:$ADB_PORT"
}

# `adb reverse` on the phone host: the phone's localhost:PORT reaches the phone
# host's loopback, where the tunnel's -R listens. It lasts until `down` or until
# the phone is unplugged.
adb_reverse() {
  run ssh -o ControlPath=none "$PHONE_HOST" "$(remote_adb) reverse tcp:$PORT tcp:$PORT"
  say "on the phone, open http://localhost:$PORT"
}

cmd_up() {
  parse "$@"
  run mkdir -p "$STATE"
  start_hub
  # --hub-only: the dev hub alone, for a phone reached some other way (and for
  # the script's own tests).
  [ "$HUB_ONLY" = 1 ] && return
  start_tunnel
  adb_reverse
  say "Playwright: _android.devices({ host: '127.0.0.1', port: $ADB_PORT })"
}

cmd_down() {
  parse "$@"
  local host
  host="${PHONE_HOST:-$(cat "$STATE/phone-host" 2>/dev/null || true)}"
  if [ -n "$host" ]; then
    PHONE_HOST="$host"
    run ssh -o ControlPath=none "$PHONE_HOST" "$(remote_adb) reverse --remove tcp:$PORT" || true
  fi
  local name
  for name in tunnel hub; do
    if pid_alive "$STATE/$name.pid"; then
      run kill "$(cat "$STATE/$name.pid")"
      say "stopped the $name (pid $(cat "$STATE/$name.pid"))"
    fi
    [ "$DRY_RUN" = 1 ] || rm -f "$STATE/$name.pid"
  done
}

cmd_status() {
  local name
  for name in hub tunnel; do
    if pid_alive "$STATE/$name.pid"; then
      echo "$name: running (pid $(cat "$STATE/$name.pid"))"
    else
      echo "$name: stopped"
    fi
  done
}

main() {
  local sub="${1:-}"
  [ $# -gt 0 ] && shift
  case "$sub" in
  up) cmd_up "$@" ;;
  down) cmd_down "$@" ;;
  status) cmd_status ;;
  *)
    sed -n '2,/^set -euo/p' "${BASH_SOURCE[0]}" | sed -n '/^# Usage/,/^# References/p' >&2
    exit 2
    ;;
  esac
}

main "$@"
