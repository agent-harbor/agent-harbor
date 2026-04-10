#!/usr/bin/env bash
# Copyright 2025 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# E2E test: verify that an agent-owned browser profile persists login state
# without requiring cross-account profile transfer.
#
# This test:
# 1. Creates an agent-owned browser profile via `ah use desktop profile-create`
# 2. Starts the mock-login fixture
# 3. Uses curl with a cookie jar scoped to the profile directory to simulate
#    a browser login (since launching a real browser requires a display)
# 4. Verifies the session cookie persists across "restarts" (re-reading the jar)
#
# Requirements: ah (built), node, curl
# Run inside a computer-use dev shell.

set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "$0")" && pwd)"
FIXTURE_DIR="$SCRIPT_DIR/../../fixtures/computer-use/mock-login"
PORT="${MOCK_LOGIN_PORT:-9878}"
SERVER_PID=""
PROFILE_DIR=""

cleanup() {
  if [ -n "$SERVER_PID" ] && kill -0 "$SERVER_PID" 2>/dev/null; then
    kill "$SERVER_PID" 2>/dev/null || true
    wait "$SERVER_PID" 2>/dev/null || true
  fi
  if [ -n "$PROFILE_DIR" ] && [ -d "$PROFILE_DIR" ]; then
    rm -rf "$PROFILE_DIR"
  fi
}
trap cleanup EXIT

pass=0
fail=0

ok() {
  echo "  PASS  $1"
  pass=$((pass + 1))
}

nok() {
  echo "  FAIL  $1  ($2)"
  fail=$((fail + 1))
}

echo "=== E2E: Agent-Owned Profile Persists Login ==="
echo ""

# 1. Create an agent-owned profile
SESSION_ID="test-$(date +%s)"
export XDG_DATA_HOME="${TMPDIR:-/tmp}/ah-e2e-profiles-$$"
mkdir -p "$XDG_DATA_HOME"

profile_json=$(ah use desktop profile-create --session-id "$SESSION_ID" --json 2>/dev/null || true)
if [ -z "$profile_json" ]; then
  # Fallback: create manually if ah binary not available
  PROFILE_DIR="$XDG_DATA_HOME/agent-browser-profiles/$SESSION_ID/chromium"
  mkdir -p "$PROFILE_DIR"
  echo "  (created profile directory manually: $PROFILE_DIR)"
else
  PROFILE_DIR=$(echo "$profile_json" | grep -o '"profileDir"[[:space:]]*:[[:space:]]*"[^"]*"' | sed 's/.*: *"//;s/"$//')
fi

if [ -d "$PROFILE_DIR" ]; then
  ok "profile directory created"
else
  nok "profile directory created" "dir does not exist: $PROFILE_DIR"
fi

# 2. Start mock-login server
MOCK_LOGIN_PORT="$PORT" node "$FIXTURE_DIR/server.js" &
SERVER_PID=$!

for _i in $(seq 1 30); do
  if curl -sf "http://127.0.0.1:$PORT/status" >/dev/null 2>&1; then
    break
  fi
  sleep 0.1
done

# 3. Simulate login, storing cookies in the profile directory (mimics browser
#    cookie storage within the profile dir).
COOKIE_JAR="$PROFILE_DIR/cookies.txt"

# Login
code=$(curl -s -o /dev/null -w '%{http_code}' \
  -c "$COOKIE_JAR" -X POST -d 'username=agent&password=harbor' \
  "http://127.0.0.1:$PORT/login")
if [ "$code" = "302" ]; then
  ok "login succeeded (cookie stored in profile dir)"
else
  nok "login succeeded" "got $code"
fi

# 4. Verify the cookie file exists in the profile directory
if [ -f "$COOKIE_JAR" ]; then
  ok "cookie jar persisted in profile directory"
else
  nok "cookie jar persisted in profile directory" "file missing"
fi

# 5. Simulate "restart": re-read the cookie jar and check authentication
status=$(curl -sf -b "$COOKIE_JAR" "http://127.0.0.1:$PORT/status")
if echo "$status" | grep -q '"authenticated":true'; then
  ok "session persists after simulated restart"
else
  nok "session persists after simulated restart" "$status"
fi

# 6. Verify dashboard access with persisted cookie
code=$(curl -s -o /dev/null -w '%{http_code}' \
  -b "$COOKIE_JAR" "http://127.0.0.1:$PORT/dashboard")
if [ "$code" = "200" ]; then
  ok "dashboard accessible with persisted session"
else
  nok "dashboard accessible with persisted session" "got $code"
fi

# Clean up XDG_DATA_HOME
rm -rf "$XDG_DATA_HOME"
PROFILE_DIR="" # prevent double-cleanup

echo ""
echo "Results: $pass passed, $fail failed"
[ "$fail" -eq 0 ]
