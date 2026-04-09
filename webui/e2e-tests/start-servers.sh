#!/usr/bin/env bash
# Copyright 2025 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

set -euo pipefail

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

# Wait for mock API server to be ready
for i in {1..10}; do
  if curl -s http://localhost:3001/api/v1/sessions >/dev/null 2>&1; then
    echo "Mock REST API server ready!"
    break
  fi
  sleep 1
done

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
  # On macOS ARM64, the Nix-provided full "Google Chrome for Testing" binary
  # crashes with SIGBUS (BUS_ADRALN). Playwright's default browser discovery
  # from PLAYWRIGHT_BROWSERS_PATH prefers the full Chrome over headless shell,
  # so we must clear ALL Nix browser env vars and let Playwright use its own
  # bundled chromium (installed to ~/.cache/ms-playwright).
  # On NixOS/Linux, the Nix browsers are required and work correctly.
  # On macOS ARM64, the full "Google Chrome for Testing" binary (chromium-1200)
  # crashes with SIGBUS (BUS_ADRALN). The headless shell works correctly.
  # Force Playwright to use the headless shell instead.
  HEADLESS_SHELL_DIR=$(ls -d "${PLAYWRIGHT_BROWSERS_PATH}/chromium_headless_shell"-*/chrome-headless-shell-mac-arm64 2>/dev/null | head -1)
  if [ -z "$HEADLESS_SHELL_DIR" ]; then
    # Fall back to Playwright's own installed headless shell
    unset PLAYWRIGHT_BROWSERS_PATH PLAYWRIGHT_SKIP_BROWSER_DOWNLOAD
    npx playwright install chromium 2>/dev/null || true
    HEADLESS_SHELL_DIR=$(ls -d "$HOME/Library/Caches/ms-playwright/chromium_headless_shell"-*/chrome-headless-shell-mac-arm64 2>/dev/null | head -1)
  fi
  if [ -n "$HEADLESS_SHELL_DIR" ] && [ -x "$HEADLESS_SHELL_DIR/chrome-headless-shell" ]; then
    export PLAYWRIGHT_CHROMIUM_EXECUTABLE="$HEADLESS_SHELL_DIR/chrome-headless-shell"
    # CRITICAL: Also clear PLAYWRIGHT_BROWSERS_PATH because Playwright's browser
    # discovery from this path finds the FULL Chrome binary (which crashes) and
    # uses it instead of our executablePath override for certain operations.
    unset PLAYWRIGHT_BROWSERS_PATH
    echo "ℹ️  macOS: using headless shell at $PLAYWRIGHT_CHROMIUM_EXECUTABLE"
  else
    echo "⚠️  macOS: could not find chrome-headless-shell, tests may fail"
    unset PLAYWRIGHT_CHROMIUM_EXECUTABLE
    unset PLAYWRIGHT_BROWSERS_PATH
  fi
  unset PLAYWRIGHT_LAUNCH_OPTIONS_EXECUTABLE_PATH
fi

if [ -n "${PLAYWRIGHT_BROWSERS_PATH:-}" ] && [ -z "${PLAYWRIGHT_CHROMIUM_EXECUTABLE:-}" ]; then
  # On Linux, auto-detect the chromium executable
  CHROMIUM_DIR="$(ls -d "${PLAYWRIGHT_BROWSERS_PATH}"/chromium-* 2>/dev/null | grep -v headless | head -1 || true)"
  if [ -z "$CHROMIUM_DIR" ]; then
    echo "ℹ️  No local Playwright Chromium found. Installing Chromium..."
    yarn playwright install chromium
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
