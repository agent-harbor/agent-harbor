#!/usr/bin/env bash
# Copyright 2025 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

set -euo pipefail

PLAYWRIGHT_CLI="../../node_modules/playwright/cli.js"

# Cleanup function for graceful exit
cleanup() {
  echo "Cleaning up servers..."
  if [ -n "${SSR_PID:-}" ]; then kill $SSR_PID 2>/dev/null || true; fi
  if [ -n "${MOCK_API_PID:-}" ]; then kill $MOCK_API_PID 2>/dev/null || true; fi
  echo "Server log files preserved at: $TEST_RUN_DIR"
  ls -la "$TEST_RUN_DIR"/*.log 2>/dev/null || echo "No server log files found"
}
trap cleanup EXIT

# Create timestamp for this test run.
# Keep server logs outside Playwright's test-results tree because Playwright
# may delete that directory at startup.
export TEST_RUN_TIMESTAMP=$(date +"%Y-%m-%dT%H-%M-%S")
export TEST_RUN_DIR="$(pwd)/.tmp/e2e-server-logs/test-run-${TEST_RUN_TIMESTAMP}"
mkdir -p "$TEST_RUN_DIR"
echo "DEBUG: Directory created, exists=$(test -d "$TEST_RUN_DIR" && echo yes || echo no)"

# Kill any existing server processes
echo "Killing any existing server processes..."
if command -v pkill >/dev/null 2>&1; then
  pkill -f "yarn.*dev" || true
  pkill -f "mock_server.*3001" || true
fi
# Also kill by port to handle processes that don't match the pattern
if command -v lsof >/dev/null 2>&1; then
  lsof -ti :3001 | xargs kill 2>/dev/null || true
  lsof -ti :3002 | xargs kill 2>/dev/null || true
fi
sleep 2

# Start Rust mock server (port 3001)
# This server provides a programmable mock API with mock control endpoints
# Tests use the Mock Control API (/__mock__/*) to set up test-specific state
echo "Starting Rust mock REST API server..."
# Go up to repo root (from webui/e2e-tests -> repo root is ../..)
cd ../..
target/debug/mock_server \
  --bind 127.0.0.1:3001 \
  --cors \
  --log-level info \
  >"$TEST_RUN_DIR/mock-api-server.log" 2>&1 &
MOCK_API_PID=$!
cd webui/e2e-tests
echo "Started mock REST API server (PID: $MOCK_API_PID)"
echo "DEBUG: Mock log file exists=$(test -f "$TEST_RUN_DIR/mock-api-server.log" && echo yes || echo no)"

# Wait for mock API server to be ready.
#
# Probe a Mock Control endpoint (/__mock__/requests), NOT /api/v1/sessions: a
# real `ah` server left running by another worktree/session can occupy port
# 3001 and answers /api/v1/sessions, which would fool the readiness check into
# proceeding against the wrong server — every /__mock__/* call then 404s and
# hundreds of tests fail misleadingly. /__mock__/* only exists on our mock.
MOCK_READY=""
for i in {1..10}; do
  # If the mock process we launched has already exited (e.g. it failed to bind
  # because the port is in use), stop immediately rather than probing a foreign
  # server that happens to answer.
  if ! kill -0 "$MOCK_API_PID" 2>/dev/null; then
    break
  fi
  if curl -s -o /dev/null -w "%{http_code}" http://localhost:3001/__mock__/requests 2>/dev/null | grep -qE "200|405"; then
    MOCK_READY=1
    echo "Mock REST API server ready!"
    break
  fi
  sleep 1
done
if [ -z "$MOCK_READY" ]; then
  echo "ERROR: mock server did not become ready on 127.0.0.1:3001." >&2
  if ! kill -0 "$MOCK_API_PID" 2>/dev/null; then
    echo "ERROR: the mock_server process exited — port 3001 is likely held by another" >&2
    echo "       process (e.g. a stray 'ah server' from another worktree). Free it and retry:" >&2
    echo "         lsof -i :3001" >&2
  else
    echo "ERROR: a server is answering on 3001 but it is not our mock (no /__mock__ API)." >&2
  fi
  echo "--- mock-api-server.log ---" >&2
  tail -20 "$TEST_RUN_DIR/mock-api-server.log" >&2 2>/dev/null || true
  exit 1
fi

# Start SSR sidecar (port 3002) with quiet mode
# Note: `yarn dev` handles building automatically, no need for separate build step
(
  # Export PORT to ensure it's available to all child processes
  export PORT=3002
  echo "Starting SSR server..."
  QUIET_MODE=true yarn workspace ah-webui-ssr-sidecar run dev
) >"$TEST_RUN_DIR/ssr-server.log" 2>&1 &
SSR_PID=$!
echo "Started SSR server (PID: $SSR_PID)"

# Detect the actual SSR URL from vinxi output. On Windows, a pre-existing
# process may occupy 3002 and vinxi can auto-select a different port.
SSR_BASE_URL=""
for i in {1..60}; do
  SSR_BASE_URL="$(sed -nE 's@.*(http://localhost:[0-9]+/).*@\1@p' "$TEST_RUN_DIR/ssr-server.log" | tail -1 || true)"
  if [ -n "$SSR_BASE_URL" ]; then
    break
  fi
  sleep 1
done
if [ -z "$SSR_BASE_URL" ]; then
  SSR_BASE_URL="http://localhost:3002/"
fi

# Wait for SSR server to be ready with HTTP check.
# Dev server build + startup takes ~15-30s, so allow 60s total.
echo "Waiting for SSR server to be ready at $SSR_BASE_URL..."
for i in {1..60}; do
  if curl -s -o /dev/null -w "%{http_code}" "$SSR_BASE_URL" | grep -q "200\|301\|302"; then
    echo "SSR server ready!"
    break
  fi
  sleep 1
done

# Verify server is actually responding to HTTP requests
if ! curl -s -o /dev/null -w "%{http_code}" "$SSR_BASE_URL" | grep -q "200\|301\|302"; then
  echo "Timeout: SSR server not ready"
  echo "SSR server logs:"
  tail -100 "$TEST_RUN_DIR/ssr-server.log" || echo "No SSR server logs available"
  exit 1
fi

export BASE_URL="${SSR_BASE_URL%/}"
echo "Using BASE_URL=$BASE_URL"

# Pre-warm the vinxi route compiler. The dev server uses lazy JIT
# transformation per-route; the FIRST hit to any deep route can take
# 40+ seconds while esbuild+babel pipeline through the admin/portal
# subtree. Without pre-warming, the first Playwright test on a deep
# route times out (the 30s default) and only the second/third retry
# passes. Pre-warming during server startup means tests get a
# consistent warm baseline.
echo "Pre-warming admin/portal route subtrees..."
for warm_url in \
  "$BASE_URL/" \
  "$BASE_URL/admin/tenants/warmup/api-keys" \
  "$BASE_URL/admin/tenants/warmup/quotas" \
  "$BASE_URL/portal" \
  "$BASE_URL/portal/api-keys"; do
  curl -s -o /dev/null --max-time 120 "$warm_url" || true
done
echo "Pre-warm complete."

# Run tests (we're already in webui/e2e-tests after line 40)

# Ensure test results directories exist for reporters
echo "Creating test-results/logs directory..."
mkdir -p test-results/logs
echo "Directory created."

# Export test run directory for reporters to access
export TEST_RUN_DIR="$TEST_RUN_DIR"

# Playwright browsers: Use Nix-provided browsers if available, otherwise fall back to local
# The Nix flake sets PLAYWRIGHT_BROWSERS_PATH and PLAYWRIGHT_CHROMIUM_EXECUTABLE
# If these are not set (e.g., running outside Nix shell), use local browsers
if [ -z "${PLAYWRIGHT_BROWSERS_PATH:-}" ]; then
  export PLAYWRIGHT_BROWSERS_PATH="$(pwd)/browsers"
  echo "⚠️  Warning: PLAYWRIGHT_BROWSERS_PATH not set - using local browsers"
  echo "   For reproducible tests, run inside Nix dev shell (direnv allow)"
fi

# Handle environment variable naming differences between Nix flake versions
# Some Nix flakes set PLAYWRIGHT_LAUNCH_OPTIONS_EXECUTABLE_PATH instead of PLAYWRIGHT_CHROMIUM_EXECUTABLE
if [ -z "${PLAYWRIGHT_CHROMIUM_EXECUTABLE:-}" ] && [ -n "${PLAYWRIGHT_LAUNCH_OPTIONS_EXECUTABLE_PATH:-}" ]; then
  export PLAYWRIGHT_CHROMIUM_EXECUTABLE="${PLAYWRIGHT_LAUNCH_OPTIONS_EXECUTABLE_PATH}"
  echo "ℹ️  Set PLAYWRIGHT_CHROMIUM_EXECUTABLE from PLAYWRIGHT_LAUNCH_OPTIONS_EXECUTABLE_PATH"
fi

# Dynamically detect the chromium executable if not already set correctly.
# On macOS, we do NOT set PLAYWRIGHT_CHROMIUM_EXECUTABLE because the full
# "Google Chrome for Testing" binary crashes with SIGBUS on Apple Silicon.
# Instead, we let Playwright use chrome-headless-shell from PLAYWRIGHT_BROWSERS_PATH,
# which is the default for headless mode since Playwright 1.49+.
# See: https://github.com/microsoft/playwright/issues/33566
if [ "$(uname)" = "Darwin" ]; then
  # On macOS 26+ (Tahoe) ARM64, ALL Chromium binaries (full Chrome AND headless
  # shell) crash with SIGBUS when rendering complex SolidJS pages. Firefox works
  # correctly. Set PLAYWRIGHT_FIREFOX_EXECUTABLE so the config can use Firefox
  # as the browser for all browser-based test projects on macOS.
  FIREFOX_DIR=$(ls -d "${PLAYWRIGHT_BROWSERS_PATH}"/firefox-*/firefox 2>/dev/null | head -1)
  if [ -n "$FIREFOX_DIR" ] && [ -d "$FIREFOX_DIR/Nightly.app" ]; then
    export PLAYWRIGHT_FIREFOX_EXECUTABLE="$FIREFOX_DIR/Nightly.app/Contents/MacOS/firefox"
    export PLAYWRIGHT_USE_FIREFOX=1
    echo "ℹ️  macOS: using Firefox at $PLAYWRIGHT_FIREFOX_EXECUTABLE (Chromium crashes with SIGBUS)"
  else
    echo "⚠️  macOS: Firefox not found in PLAYWRIGHT_BROWSERS_PATH, Chromium tests may crash"
  fi
  unset PLAYWRIGHT_CHROMIUM_EXECUTABLE
  unset PLAYWRIGHT_LAUNCH_OPTIONS_EXECUTABLE_PATH
fi

if [ -n "${PLAYWRIGHT_BROWSERS_PATH:-}" ] && [ -z "${PLAYWRIGHT_CHROMIUM_EXECUTABLE:-}" ]; then
  # On Linux, auto-detect the chromium executable
  CHROMIUM_DIR="$(ls -d "${PLAYWRIGHT_BROWSERS_PATH}"/chromium-* 2>/dev/null | grep -v headless | head -1 || true)"
  if [ -z "$CHROMIUM_DIR" ]; then
    echo "ℹ️  No local Playwright Chromium found. Installing Chromium..."
    node "$PLAYWRIGHT_CLI" install chromium
    CHROMIUM_DIR="$(ls -d "${PLAYWRIGHT_BROWSERS_PATH}"/chromium-* 2>/dev/null | grep -v headless | head -1 || true)"
  fi
  if [ -n "$CHROMIUM_DIR" ]; then
    if [ -x "$CHROMIUM_DIR/chrome-linux64/chrome" ]; then
      export PLAYWRIGHT_CHROMIUM_EXECUTABLE="$CHROMIUM_DIR/chrome-linux64/chrome"
      echo "ℹ️  Auto-detected PLAYWRIGHT_CHROMIUM_EXECUTABLE: $PLAYWRIGHT_CHROMIUM_EXECUTABLE"
    elif [ -x "$CHROMIUM_DIR/chrome-linux/chrome" ]; then
      export PLAYWRIGHT_CHROMIUM_EXECUTABLE="$CHROMIUM_DIR/chrome-linux/chrome"
      echo "ℹ️  Auto-detected PLAYWRIGHT_CHROMIUM_EXECUTABLE: $PLAYWRIGHT_CHROMIUM_EXECUTABLE"
    elif [ -x "$CHROMIUM_DIR/chrome-win/chrome.exe" ]; then
      export PLAYWRIGHT_CHROMIUM_EXECUTABLE="$CHROMIUM_DIR/chrome-win/chrome.exe"
      echo "ℹ️  Auto-detected PLAYWRIGHT_CHROMIUM_EXECUTABLE: $PLAYWRIGHT_CHROMIUM_EXECUTABLE"
    elif [ -x "$CHROMIUM_DIR/chrome-win64/chrome.exe" ]; then
      export PLAYWRIGHT_CHROMIUM_EXECUTABLE="$CHROMIUM_DIR/chrome-win64/chrome.exe"
      echo "ℹ️  Auto-detected PLAYWRIGHT_CHROMIUM_EXECUTABLE: $PLAYWRIGHT_CHROMIUM_EXECUTABLE"
    fi
  fi
fi

echo "🧪 Running tests... (server logs captured to $TEST_RUN_DIR)"
echo "   📄 View server logs: cat $TEST_RUN_DIR/*.log"
echo ""

# Run tests and capture exit code
# Note: We disable set -e temporarily to capture the exit code
set +e
yarn test "$@"
TEST_EXIT_CODE=$?
set -e

if [ $TEST_EXIT_CODE -ne 0 ]; then
  echo ""
  echo "⚠️  yarn test exited with code $TEST_EXIT_CODE"
fi

# Exit with the test exit code (cleanup happens via trap)
exit $TEST_EXIT_CODE
