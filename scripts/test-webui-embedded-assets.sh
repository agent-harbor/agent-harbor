#!/usr/bin/env bash
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

# E2E smoke test: verify that the `ah webui` binary serves webui from
# compile-time embedded assets (rust-embed) WITHOUT the AH_WEBUI_DIR
# override.
#
# This test catches the class of bugs where the packaged Electron app
# (or any consumer of `ah webui`) fails to serve the webui because the
# embedded assets were not built or not correctly embedded.
#
# Prerequisites (handled by the Justfile recipe):
#   1. WebUI CSR assets built into webui/app/dist/client/
#   2. `ah` binary compiled with those assets embedded
#
# What the test verifies:
#   - Health endpoint (GET /api/v1/healthz) returns 200 with {"status":"ok"}
#   - Root path (GET /) returns HTML containing <script> tags and manifest.js
#   - manifest.js is served with correct content (window.manifest)
#   - At least one /_build/assets/*.js file returns 200 with JS content-type
#   - SPA fallback: unknown paths return index.html (200, not 404)
#   - The browser-executed CSR app mounts the task feed into the DOM
#
# Usage:
#   just test-webui-embedded-assets          # full build + test
#   ./scripts/test-webui-embedded-assets.sh  # test only (assumes binary is built)
#   AH_BINARY=/path/to/ah ./scripts/test-webui-embedded-assets.sh  # custom binary

set -euo pipefail

# ---------------------------------------------------------------------------
# Configuration
# ---------------------------------------------------------------------------

REPO_ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
TARGET_ROOT="${CARGO_TARGET_DIR:-$REPO_ROOT/target}"
AH_BINARY="${AH_BINARY:-${TARGET_ROOT}/debug/ah}"
MAX_WAIT_SECS=30
HEALTH_POLL_INTERVAL=0.3

# Colours for output (disabled when not a TTY)
if [ -t 1 ]; then
  GREEN='\033[0;32m'
  RED='\033[0;31m'
  YELLOW='\033[0;33m'
  BLUE='\033[0;34m'
  NC='\033[0m' # No colour
else
  GREEN='' RED='' YELLOW='' BLUE='' NC=''
fi

pass_count=0
fail_count=0

pass() {
  pass_count=$((pass_count + 1))
  echo -e "  ${GREEN}PASS${NC}  $1"
}

fail() {
  fail_count=$((fail_count + 1))
  echo -e "  ${RED}FAIL${NC}  $1"
  if [ -n "${2:-}" ]; then
    echo -e "        ${RED}$2${NC}"
  fi
}

info() {
  echo -e "${BLUE}[info]${NC} $1"
}

warn() {
  echo -e "${YELLOW}[warn]${NC} $1"
}

read_base_url_from_pid_files() {
  python3 - "$AH_PID_FILE" "$AH_TEST_HOME/webui.pid" "$AH_TEST_HOME/server.pid" <<'PY'
import json
import sys
from pathlib import Path

seen = set()
for raw_path in sys.argv[1:]:
    if not raw_path or raw_path in seen:
        continue
    seen.add(raw_path)
    path = Path(raw_path)
    if not path.is_file():
        continue
    try:
        payload = json.loads(path.read_text(encoding="utf-8"))
    except Exception:
        continue
    rest = payload.get("rest") or payload
    host = rest.get("host")
    port = rest.get("port")
    if not host or not port:
        continue
    if host in {"0.0.0.0", "::"}:
        host = "127.0.0.1"
    print(f"http://{host}:{port}")
    raise SystemExit(0)
raise SystemExit(1)
PY
}

# ---------------------------------------------------------------------------
# Prerequisite checks
# ---------------------------------------------------------------------------

if [ ! -x "$AH_BINARY" ]; then
  echo -e "${RED}Error: ah binary not found at ${AH_BINARY}${NC}"
  echo ""
  echo "Build it first with one of:"
  echo "  just test-webui-embedded-assets   # builds everything"
  echo "  cargo build -p ah-cli             # build binary only"
  echo ""
  echo "Or point to a custom binary:"
  echo "  AH_BINARY=/path/to/ah ./scripts/test-webui-embedded-assets.sh"
  exit 1
fi

info "Using ah binary: ${AH_BINARY}"

# ---------------------------------------------------------------------------
# Cleanup trap
# ---------------------------------------------------------------------------

WEBUI_CMD_PID=""
DAEMON_PID=""
STDOUT_FILE=""
AH_TEST_HOME=""
AH_PID_FILE=""
AH_CONTROL_SOCK=""

cleanup() {
  if [ -n "$DAEMON_PID" ] && kill -0 "$DAEMON_PID" 2>/dev/null; then
    info "Stopping ah webui daemon (PID $DAEMON_PID)..."
    kill "$DAEMON_PID" 2>/dev/null || true
    # Wait briefly for graceful shutdown
    for _ in $(seq 1 20); do
      if ! kill -0 "$DAEMON_PID" 2>/dev/null; then
        break
      fi
      sleep 0.1
    done
    # Force kill if still running
    if kill -0 "$DAEMON_PID" 2>/dev/null; then
      warn "Force-killing ah webui daemon (PID $DAEMON_PID)"
      kill -9 "$DAEMON_PID" 2>/dev/null || true
    fi
  fi
  if [ -n "$WEBUI_CMD_PID" ] && kill -0 "$WEBUI_CMD_PID" 2>/dev/null; then
    kill "$WEBUI_CMD_PID" 2>/dev/null || true
  fi
  if [ -n "$STDOUT_FILE" ] && [ -f "$STDOUT_FILE" ]; then
    rm -f "$STDOUT_FILE"
  fi
  if [ -n "$AH_TEST_HOME" ] && [ -d "$AH_TEST_HOME" ]; then
    rm -rf "$AH_TEST_HOME"
  fi
}

trap cleanup EXIT

# ---------------------------------------------------------------------------
# Launch ah webui (without AH_WEBUI_DIR)
# ---------------------------------------------------------------------------

info "Launching ah webui with embedded assets..."

STDOUT_FILE="$(mktemp)"
AH_TEST_HOME="$(mktemp -d)"
AH_PID_FILE="${AH_TEST_HOME}/server.pid"
AH_CONTROL_SOCK="${AH_TEST_HOME}/daemon.sock"
REST_PORT="$(
  python3 - <<'PY'
import socket

with socket.socket(socket.AF_INET, socket.SOCK_STREAM) as sock:
    sock.bind(("127.0.0.1", 0))
    print(sock.getsockname()[1])
PY
)"

# Explicitly unset AH_WEBUI_DIR so the binary uses embedded assets.
# Run in an isolated daemon namespace. `ah webui` is a thin
# discover-or-spawn command that exits after printing the URL, so the smoke
# test must track the daemon PID file rather than the short-lived CLI process.
env -u AH_WEBUI_DIR \
  AH_HOME="$AH_TEST_HOME" \
  AH_DAEMON_PID_FILE="$AH_PID_FILE" \
  AH_DAEMON_CONTROL_SOCK="$AH_CONTROL_SOCK" \
  "$AH_BINARY" webui --port "$REST_PORT" >"$STDOUT_FILE" 2>&1 &
WEBUI_CMD_PID=$!

info "Started ah webui command (PID $WEBUI_CMD_PID), waiting for isolated daemon to bind..."

# ---------------------------------------------------------------------------
# Wait for the server to print its URL and become healthy
# ---------------------------------------------------------------------------

BASE_URL=""
WEBUI_CMD_EXITED=0
deadline=$((SECONDS + MAX_WAIT_SECS))

while [ $SECONDS -lt $deadline ]; do
  # `ah webui` exits after it has ensured the daemon is running and printed
  # the URL. Treat a zero exit as expected; surface non-zero exits early.
  if [ "$WEBUI_CMD_EXITED" -eq 0 ] && ! kill -0 "$WEBUI_CMD_PID" 2>/dev/null; then
    if wait "$WEBUI_CMD_PID"; then
      WEBUI_CMD_EXITED=1
      WEBUI_CMD_PID=""
    else
      echo -e "${RED}Error: ah webui command failed${NC}"
      echo "--- stdout/stderr ---"
      cat "$STDOUT_FILE"
      echo "--- end ---"
      exit 1
    fi
  fi

  # Try to extract the URL from stdout
  if [ -z "$BASE_URL" ]; then
    url_line=$(grep -m1 -E "Agent Harbor WebUI:|^http://|^https://" "$STDOUT_FILE" 2>/dev/null || true)
    if [ -n "$url_line" ]; then
      BASE_URL=$(echo "$url_line" | sed 's/.*Agent Harbor WebUI: //')
      BASE_URL="${BASE_URL%/}"
      info "Server URL: ${BASE_URL}"
    elif BASE_URL_FROM_PID="$(read_base_url_from_pid_files 2>/dev/null)"; then
      BASE_URL="${BASE_URL_FROM_PID%/}"
      info "Server URL from PID file: ${BASE_URL}"
    fi
  fi

  # If we have the URL, check health
  if [ -n "$BASE_URL" ]; then
    if curl -sf "${BASE_URL}/api/v1/healthz" >/dev/null 2>&1; then
      break
    fi
  fi

  sleep "$HEALTH_POLL_INTERVAL"
done

if [ -z "$BASE_URL" ]; then
  echo -e "${RED}Error: Could not determine server URL after ${MAX_WAIT_SECS}s${NC}"
  echo "--- stdout/stderr ---"
  cat "$STDOUT_FILE"
  echo "--- end ---"
  exit 1
fi

# Final health check
if ! curl -sf "${BASE_URL}/api/v1/healthz" >/dev/null 2>&1; then
  echo -e "${RED}Error: Server at ${BASE_URL} not healthy after ${MAX_WAIT_SECS}s${NC}"
  echo "--- stdout/stderr ---"
  cat "$STDOUT_FILE"
  echo "--- end ---"
  exit 1
fi

DAEMON_PID="$(
  python3 - "$AH_PID_FILE" <<'PY'
import json
import sys

with open(sys.argv[1], "r", encoding="utf-8") as handle:
    print(json.load(handle)["pid"])
PY
)"

info "Server is healthy. Running smoke tests..."
echo ""

# ---------------------------------------------------------------------------
# Test 1: Health endpoint returns {"status":"ok"}
# ---------------------------------------------------------------------------

health_response=$(curl -sf "${BASE_URL}/api/v1/healthz" 2>&1)
health_status=$(echo "$health_response" | python3 -c "import sys,json; print(json.load(sys.stdin).get('status',''))" 2>/dev/null || true)

if [ "$health_status" = "ok" ]; then
  pass "GET /api/v1/healthz returns {\"status\":\"ok\"}"
else
  fail "GET /api/v1/healthz" "Expected status=ok, got: ${health_response}"
fi

# ---------------------------------------------------------------------------
# Test 2: Root path (/) returns HTML with expected content
# ---------------------------------------------------------------------------

root_response=$(curl -sf "${BASE_URL}/" 2>&1)

if echo "$root_response" | grep -q '<!DOCTYPE html>'; then
  pass "GET / returns HTML document"
else
  fail "GET / returns HTML document" "Response does not contain <!DOCTYPE html>"
fi

if echo "$root_response" | grep -q '<script.*src=.*/manifest.js'; then
  pass "GET / HTML includes manifest.js script tag"
else
  fail "GET / HTML includes manifest.js script tag" "No manifest.js script tag found"
fi

if echo "$root_response" | grep -q '<script.*type="module"'; then
  pass "GET / HTML includes module script tag"
else
  fail "GET / HTML includes module script tag" "No type=\"module\" script tag found"
fi

if echo "$root_response" | grep -q '<div id="app"'; then
  pass "GET / HTML includes #app container"
else
  fail "GET / HTML includes #app container" "No <div id=\"app\"> found"
fi

# ---------------------------------------------------------------------------
# Test 3: manifest.js is served and contains window.manifest
# ---------------------------------------------------------------------------

manifest_http_code=$(curl -s -o /dev/null -w "%{http_code}" "${BASE_URL}/manifest.js" 2>&1 || echo "000")
manifest_content_type=$(curl -s -o /dev/null -w "%{content_type}" "${BASE_URL}/manifest.js" 2>&1 || echo "")
manifest_body=$(curl -sf "${BASE_URL}/manifest.js" 2>&1 || echo "")

if [ "$manifest_http_code" = "200" ]; then
  pass "GET /manifest.js returns 200"
else
  fail "GET /manifest.js returns 200" "Got HTTP ${manifest_http_code}"
fi

if echo "$manifest_body" | grep -q 'window\.manifest'; then
  pass "GET /manifest.js contains window.manifest assignment"
else
  fail "GET /manifest.js contains window.manifest assignment" "Body does not contain window.manifest"
fi

# ---------------------------------------------------------------------------
# Test 4: At least one JS asset under /assets/ returns 200
# ---------------------------------------------------------------------------

# Extract JS asset paths from manifest.js or index.html
js_asset_path=""

# First try: extract from manifest.js body (JSON has paths like "/assets/...")
if [ -n "$manifest_body" ]; then
  js_asset_path=$(echo "$manifest_body" | grep -oE '/assets/[a-zA-Z0-9._-]+\.js' | head -1 || true)
fi

# Fallback: extract from index.html
if [ -z "$js_asset_path" ]; then
  js_asset_path=$(echo "$root_response" | grep -oE 'src="(/[^"]*\.js)"' | head -1 | sed 's/src="//;s/"//' || true)
fi

if [ -n "$js_asset_path" ]; then
  # Remove leading slash for the URL construction if present, then add it back
  asset_url="${BASE_URL}${js_asset_path}"
  asset_http_code=$(curl -s -o /dev/null -w "%{http_code}" "$asset_url" 2>&1 || echo "000")
  asset_content_type=$(curl -s -o /dev/null -w "%{content_type}" "$asset_url" 2>&1 || echo "")

  if [ "$asset_http_code" = "200" ]; then
    pass "GET ${js_asset_path} returns 200"
  else
    fail "GET ${js_asset_path} returns 200" "Got HTTP ${asset_http_code}"
  fi

  if echo "$asset_content_type" | grep -qi 'javascript\|ecmascript'; then
    pass "GET ${js_asset_path} has JavaScript content-type"
  else
    # Some servers use application/octet-stream for JS; check body starts with JS-like content
    asset_head=$(curl -sf "$asset_url" 2>&1 | head -c 200 || echo "")
    if echo "$asset_head" | grep -qE '(import |export |function |var |const |let |"use strict")'; then
      pass "GET ${js_asset_path} has JavaScript content (content-type: ${asset_content_type})"
    else
      fail "GET ${js_asset_path} has JavaScript content-type" "Got content-type: ${asset_content_type}"
    fi
  fi
else
  fail "Extract JS asset path from manifest or HTML" "Could not find any JS asset path"
fi

# ---------------------------------------------------------------------------
# Test 5: CSS asset is served (if referenced in HTML)
# ---------------------------------------------------------------------------

css_path=$(echo "$root_response" | grep -oE 'href="(/[^"]*\.css)"' | head -1 | sed 's/href="//;s/"//' || true)

if [ -n "$css_path" ]; then
  css_http_code=$(curl -s -o /dev/null -w "%{http_code}" "${BASE_URL}${css_path}" 2>&1 || echo "000")
  if [ "$css_http_code" = "200" ]; then
    pass "GET ${css_path} returns 200"
  else
    fail "GET ${css_path} returns 200" "Got HTTP ${css_http_code}"
  fi
else
  warn "No CSS path found in index.html (skipping CSS test)"
fi

# ---------------------------------------------------------------------------
# Test 6: SPA fallback - unknown path returns index.html (200, not 404)
# ---------------------------------------------------------------------------

spa_http_code=$(curl -s -o /dev/null -w "%{http_code}" "${BASE_URL}/some/nonexistent/client/route" 2>&1 || echo "000")
spa_body=$(curl -sf "${BASE_URL}/some/nonexistent/client/route" 2>&1 || echo "")

if [ "$spa_http_code" = "200" ]; then
  pass "GET /some/nonexistent/client/route returns 200 (SPA fallback)"
else
  fail "GET /some/nonexistent/client/route returns 200 (SPA fallback)" "Got HTTP ${spa_http_code}"
fi

if echo "$spa_body" | grep -q '<div id="app"'; then
  pass "SPA fallback response contains #app container (serves index.html)"
else
  fail "SPA fallback response contains #app container" "Response does not look like index.html"
fi

# ---------------------------------------------------------------------------
# Test 7: Browser-executed CSR app mounts
# ---------------------------------------------------------------------------

render_check_output=""
if render_check_output=$(
  cd "$REPO_ROOT" && BASE_URL="$BASE_URL" node <<'NODESCRIPT'
const { chromium } = require('playwright');

const baseUrl = process.env.BASE_URL;
if (!baseUrl) {
  throw new Error('BASE_URL is required');
}

(async () => {
  const browser = await chromium.launch({ headless: true });
  const page = await browser.newPage({ viewport: { width: 1280, height: 900 } });
  const runtimeErrors = [];

  page.on('pageerror', error => {
    runtimeErrors.push(error.message);
  });

  page.on('response', response => {
    if (response.status() >= 500) {
      runtimeErrors.push(`${response.status()} ${response.url()}`);
    }
  });

  await page.goto(baseUrl, { waitUntil: 'domcontentloaded', timeout: 15000 });
  await page.waitForSelector('[data-testid="task-feed"]', { timeout: 15000 });

  const metrics = await page.evaluate(() => ({
    hydrated: document.body.dataset.hydrated === 'true',
    hasMain: document.querySelector('main') !== null,
    hasTaskFeed: document.querySelector('[data-testid="task-feed"]') !== null,
    taskCards: document.querySelectorAll('[data-testid="task-card"]').length,
    draftCards: document.querySelectorAll('[data-testid="draft-task-card"]').length,
    bodyTextLength: document.body.innerText.length,
  }));

  await browser.close();

  if (runtimeErrors.length > 0) {
    throw new Error(`runtime errors: ${runtimeErrors.join('; ')}`);
  }
  if (!metrics.hasMain || !metrics.hasTaskFeed || metrics.bodyTextLength === 0) {
    throw new Error(`dashboard did not mount: ${JSON.stringify(metrics)}`);
  }

  console.log(JSON.stringify(metrics));
})().catch(error => {
  console.error(error.stack || error.message || String(error));
  process.exit(1);
});
NODESCRIPT
); then
  pass "Browser renders WebUI task feed"
  info "Browser render metrics: ${render_check_output}"
else
  fail "Browser renders WebUI task feed" "$render_check_output"
fi

# ---------------------------------------------------------------------------
# Test 8: API routes still work alongside webui
# ---------------------------------------------------------------------------

version_http_code=$(curl -s -o /dev/null -w "%{http_code}" "${BASE_URL}/api/v1/version" 2>&1 || echo "000")

if [ "$version_http_code" = "200" ]; then
  pass "GET /api/v1/version returns 200 (API routes work alongside webui)"
else
  fail "GET /api/v1/version returns 200" "Got HTTP ${version_http_code}"
fi

# ---------------------------------------------------------------------------
# Summary
# ---------------------------------------------------------------------------

echo ""
total=$((pass_count + fail_count))
if [ "$fail_count" -eq 0 ]; then
  echo -e "${GREEN}All ${total} tests passed.${NC}"
  exit 0
else
  echo -e "${RED}${fail_count} of ${total} tests failed.${NC}"
  exit 1
fi
