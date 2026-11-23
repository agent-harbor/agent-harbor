#!/usr/bin/env bash
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# Credential-Automation demo: complete a REAL interactive provider login through
# the Agent Harbor WebUI RemoteView surface.
#
# It brings up the real REST daemon + the SolidStart WebUI, enables auto-
# provisioning of the interactive login surface (Credential-Automation M6), and
# then walks you through raising a login request that lights up a REAL Chromium
# login window embedded in the WebUI via wayvnc -> noVNC (the request-scoped
# /novnc/{id}/ proxy). You complete the login in that embedded browser; the
# parked flow resumes on completion.
#
# End to end the moving parts are:
#   ah desktop login-session   -> nested Sway + wayvnc + real Chromium, registers
#                                 the per-request surface entry (login_surface).
#   ah-rest-server /novnc/{id}/ -> same-origin proxy to that wayvnc/noVNC upstream.
#   WebUI "LOGIN REQUIRED" card -> embeds /novnc/{id}/vnc.html for the request.
#
# This script orchestrates the daemon side and prints the exact interactive
# steps. It intentionally leaves the servers running in the foreground; Ctrl-C
# tears them down.
#
# Usage:
#   scripts/cred-login-webui-demo.sh [--provider chatgpt] [--task <TASK_ID>]
#                                    [--rest-port 3001] [--web-port 3000]
#                                    [--no-auto-provision]
#
# Prerequisites (must be on PATH in your shell — they are provided by the Nix
# environment): sway, wayvnc, novnc, chromium, node, yarn, and a built `ah`.

set -euo pipefail

PROVIDER="chatgpt"
TASK_ID=""
REST_PORT="${AH_REST_PORT:-3001}"
WEB_PORT="3000"
AUTO_PROVISION=1

while [[ $# -gt 0 ]]; do
  case "$1" in
  --provider)
    PROVIDER="$2"
    shift 2
    ;;
  --task)
    TASK_ID="$2"
    shift 2
    ;;
  --rest-port)
    REST_PORT="$2"
    shift 2
    ;;
  --web-port)
    WEB_PORT="$2"
    shift 2
    ;;
  --no-auto-provision)
    AUTO_PROVISION=0
    shift
    ;;
  -h | --help)
    sed -n '2,40p' "$0"
    exit 0
    ;;
  *)
    echo "unknown argument: $1" >&2
    exit 2
    ;;
  esac
done

ROOT_DIR="$(cd "$(dirname "$0")/.." && pwd)"
cd "$ROOT_DIR"

log() { printf '\033[1;36m[demo]\033[0m %s\n' "$*"; }
warn() { printf '\033[1;33m[demo] WARN:\033[0m %s\n' "$*"; }
die() {
  printf '\033[1;31m[demo] ERROR:\033[0m %s\n' "$*" >&2
  exit 1
}

# --- 1. Prerequisite check -------------------------------------------------
log "Checking prerequisites on PATH..."
MISSING=()
for bin in sway wayvnc novnc chromium node yarn; do
  command -v "$bin" >/dev/null 2>&1 || MISSING+=("$bin")
done
if [[ ${#MISSING[@]} -gt 0 ]]; then
  warn "missing binaries: ${MISSING[*]}"
  warn "the RemoteView surface needs sway+wayvnc+novnc+chromium; enter the Nix dev shell first."
fi

AH_BIN="$(command -v ah || true)"
if [[ -z "$AH_BIN" ]]; then
  warn "the 'ah' binary is not on PATH; building it (cargo build -p ah-cli --bin ah)..."
  cargo build -p ah-cli --bin ah
  AH_BIN="$ROOT_DIR/${CARGO_TARGET_DIR:-target}/debug/ah"
  [[ -x "$AH_BIN" ]] || AH_BIN="${CARGO_TARGET_DIR:-$ROOT_DIR/target}/debug/ah"
fi
log "using ah: $AH_BIN"

# --- 2. Build the WebUI shared libs (the app imports @agent-harbor/webui-shared) ---
log "Building WebUI libs (just webui-build-libs)..."
just webui-build-libs

# --- 3. Start the real REST daemon (with auto-provision) -------------------
PIDS=()
cleanup() {
  log "tearing down..."
  for pid in "${PIDS[@]:-}"; do kill "$pid" 2>/dev/null || true; done
}
trap cleanup EXIT INT TERM

export AH_REST_HOST="127.0.0.1"
export AH_REST_PORT="$REST_PORT"
if [[ "$AUTO_PROVISION" == "1" ]]; then
  export AH_LOGIN_AUTO_PROVISION=1
  export AH_LOGIN_AUTO_PROVISION_BROWSER="${AH_LOGIN_AUTO_PROVISION_BROWSER:-real-chromium}"
  log "auto-provision ENABLED (a raised login request will spawn 'ah desktop login-session' automatically)"
else
  log "auto-provision DISABLED (you will run 'ah desktop login-session' by hand — printed below)"
fi

log "Starting the REST daemon on 127.0.0.1:$REST_PORT ('ah webui')..."
"$AH_BIN" webui >/tmp/ah-webui-demo-rest.log 2>&1 &
PIDS+=("$!")

# Wait for the REST port.
for _ in $(seq 1 60); do
  if curl -sf "http://127.0.0.1:$REST_PORT/api/v1/healthz" >/dev/null 2>&1 ||
    curl -sf "http://127.0.0.1:$REST_PORT/" >/dev/null 2>&1; then
    break
  fi
  sleep 0.5
done
log "REST daemon log: /tmp/ah-webui-demo-rest.log"

# --- 4. Start the SolidStart WebUI -----------------------------------------
log "Starting the WebUI dev server on :$WEB_PORT (just webui-dev)..."
just webui-dev >/tmp/ah-webui-demo-app.log 2>&1 &
PIDS+=("$!")
for _ in $(seq 1 120); do
  curl -sf "http://127.0.0.1:$WEB_PORT/" >/dev/null 2>&1 && break
  sleep 0.5
done
log "WebUI log: /tmp/ah-webui-demo-app.log"

# --- 5. Raise a login request ----------------------------------------------
if [[ -n "$TASK_ID" ]]; then
  CREATE_URL="http://127.0.0.1:$REST_PORT/api/v1/tasks/$TASK_ID/login-requests"
else
  CREATE_URL="http://127.0.0.1:$REST_PORT/api/v1/login-requests"
fi
log "Raising a login request for provider '$PROVIDER': POST $CREATE_URL"
CREATE_RESP="$(curl -sX POST "$CREATE_URL" -H 'content-type: application/json' \
  -d "{\"provider\":\"$PROVIDER\"}" || true)"
echo "  -> $CREATE_RESP"
REQ_ID="$(printf '%s' "$CREATE_RESP" | sed -n 's/.*"id":"\{0,1\}\([0-9]\{1,\}\).*/\1/p' | head -1)"

cat <<BANNER

  ==========================================================================
  WALK-THROUGH — complete the login in a real browser via the WebUI
  ==========================================================================
  Request id: ${REQ_ID:-<see response above>}   provider: $PROVIDER

  1. Open the WebUI:
$(
  [[ -n "$TASK_ID" ]] &&
    echo "        http://localhost:$WEB_PORT/tasks/$TASK_ID" ||
    echo "        http://localhost:$WEB_PORT/   (open the task that owns the request; a" \
    ;
  [[ -z "$TASK_ID" ]] && echo "        task-less request has no dedicated inbox route yet — pass --task <id>)"
)

  2. The amber "LOGIN REQUIRED" card mounts (it polls GET /login-requests?status=pending)
     and embeds the noVNC RemoteView iframe at:
        http://localhost:$WEB_PORT  ->  /novnc/${REQ_ID:-<id>}/vnc.html

  3. A REAL Chromium login window for '$PROVIDER' is shown inside that iframe.
     Log in there as you normally would.
$(
  [[ "$AUTO_PROVISION" != "1" ]] && cat <<MANUAL
     (auto-provision is OFF — in another terminal, run:
        $AH_BIN desktop login-session --request-id ${REQ_ID:-<id>} --service $PROVIDER --browser real-chromium
      add --owner <org-id> if the /novnc/ proxy rejects the caller)
MANUAL
)
  4. On completion the surface tears down, the request transitions -> completed,
     and the parked flow resumes automatically.

  Servers are running (Ctrl-C here to stop). REST: :$REST_PORT  WebUI: :$WEB_PORT
  ==========================================================================

BANNER

log "Leaving servers up. Press Ctrl-C to tear down."
wait
