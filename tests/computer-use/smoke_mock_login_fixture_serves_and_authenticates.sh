#!/usr/bin/env bash
# Copyright 2025 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# Smoke test: verify the mock-login fixture serves pages and authenticates.
#
# Requirements: node, curl

set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "$0")" && pwd)"
FIXTURE_DIR="$SCRIPT_DIR/../../fixtures/computer-use/mock-login"
PORT="${MOCK_LOGIN_PORT:-9877}"
SERVER_PID=""

cleanup() {
  if [ -n "$SERVER_PID" ] && kill -0 "$SERVER_PID" 2>/dev/null; then
    kill "$SERVER_PID" 2>/dev/null || true
    wait "$SERVER_PID" 2>/dev/null || true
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

echo "=== Mock Login Fixture Smoke Test ==="
echo ""

# Start the server
MOCK_LOGIN_PORT="$PORT" node "$FIXTURE_DIR/server.js" &
SERVER_PID=$!

# Wait for the server to start
for i in $(seq 1 30); do
  if curl -sf "http://127.0.0.1:$PORT/status" >/dev/null 2>&1; then
    break
  fi
  sleep 0.1
done

# 1. GET / serves HTML with a form
body=$(curl -sf "http://127.0.0.1:$PORT/")
if echo "$body" | grep -q '<form'; then
  ok "GET / serves login form"
else
  nok "GET / serves login form" "no <form> found"
fi

# 2. GET /status before login → authenticated: false
status=$(curl -sf "http://127.0.0.1:$PORT/status")
if echo "$status" | grep -q '"authenticated":false'; then
  ok "GET /status unauthenticated"
else
  nok "GET /status unauthenticated" "$status"
fi

# 3. POST /login with invalid credentials → 401
code=$(curl -s -o /dev/null -w '%{http_code}' \
  -X POST -d 'username=bad&password=wrong' \
  "http://127.0.0.1:$PORT/login")
if [ "$code" = "401" ]; then
  ok "POST /login invalid creds → 401"
else
  nok "POST /login invalid creds → 401" "got $code"
fi

# 4. POST /login with valid credentials → 302 + session cookie
cookie_jar=$(mktemp)
code=$(curl -s -o /dev/null -w '%{http_code}' \
  -c "$cookie_jar" -X POST -d 'username=agent&password=harbor' \
  "http://127.0.0.1:$PORT/login")
if [ "$code" = "302" ]; then
  ok "POST /login valid creds → 302"
else
  nok "POST /login valid creds → 302" "got $code"
fi

# 5. GET /status with session cookie → authenticated: true
status=$(curl -sf -b "$cookie_jar" "http://127.0.0.1:$PORT/status")
if echo "$status" | grep -q '"authenticated":true'; then
  ok "GET /status authenticated"
else
  nok "GET /status authenticated" "$status"
fi

# 6. GET /dashboard with session cookie → 200
code=$(curl -s -o /dev/null -w '%{http_code}' \
  -b "$cookie_jar" "http://127.0.0.1:$PORT/dashboard")
if [ "$code" = "200" ]; then
  ok "GET /dashboard authenticated → 200"
else
  nok "GET /dashboard authenticated → 200" "got $code"
fi

# 7. GET /dashboard without cookie → 302
code=$(curl -s -o /dev/null -w '%{http_code}' \
  "http://127.0.0.1:$PORT/dashboard")
if [ "$code" = "302" ]; then
  ok "GET /dashboard unauthenticated → 302"
else
  nok "GET /dashboard unauthenticated → 302" "got $code"
fi

rm -f "$cookie_jar"

echo ""
echo "Results: $pass passed, $fail failed"
[ "$fail" -eq 0 ]
