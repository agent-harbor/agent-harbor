#!/usr/bin/env bash
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# The servers the WebUI labs page's end-to-end test drives (VUC-D1.6,
# webui/e2e-tests/tests/call-demo-labs.spec.ts): the fake talker (canned
# replies, no GPU) and the call server serving the prebuilt labs bundle.
#   e2e-servers.sh <bundle-dir> <port-file>
# Writes the call server's port to <port-file> once it answers, and stays in
# the foreground until killed; it kills the two servers it started (their
# PIDs, recorded at start) when it ends.
set -euo pipefail
HERE="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
source "$HERE/../dev-shell.sh"
voice_poc_dev_shell "$HERE/.." "$0" "$@"
BUNDLE="$(cd "$1" && pwd)" PORT_FILE="$2"
[[ -f "$BUNDLE/index.html" ]] || {
  echo "no labs bundle at $BUNDLE: build it with VITE_AH_LABS=1 just webui-build-csr" >&2
  exit 1
}
PY="$HOME/.cache/agent-harbor/voice-poc/conductor/venv/bin/python"
TMP="$(mktemp -d)"
FT="" CS=""
cleanup() {
  [[ -n "$CS" ]] && kill "$CS" 2>/dev/null || true
  [[ -n "$FT" ]] && kill "$FT" 2>/dev/null || true
  rm -rf "$TMP"
}
trap cleanup EXIT INT TERM
cd "$HERE/../conductor"
"$PY" fake_talker.py --port 0 --port-file "$TMP/talker.port" --hear none \
  --canned "Merge matrices is still running." >"$TMP/talker.log" 2>&1 &
FT=$!
for _ in $(seq 150); do
  [[ -s "$TMP/talker.port" ]] && break
  sleep 0.2
done
PORT=$("$PY" -c 'import socket; s=socket.socket(); s.bind(("127.0.0.1", 0)); print(s.getsockname()[1])')
"$PY" call_server.py --port "$PORT" --talker "ws://127.0.0.1:$(cat "$TMP/talker.port")" --stt none --brain none \
  --static "$BUNDLE" --records none >"$TMP/server.log" 2>&1 &
CS=$!
for _ in $(seq 150); do
  curl -fsS -o /dev/null "http://127.0.0.1:$PORT/call-demo/health" 2>/dev/null && break
  sleep 0.2
done
echo "$PORT" >"$PORT_FILE"
wait "$CS"
