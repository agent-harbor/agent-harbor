#!/usr/bin/env bash
# Copyright 2025 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

set -euo pipefail

echo "Starting WebUI with mock server for manual testing (DEV MODE)..."
echo "Mock server will cycle through 5 scenarios: bug_fix, code_refactoring, documentation, feature_implementation, testing_workflow"
echo "Create new tasks to see different scenarios in action!"
echo ""
echo "WebUI: http://localhost:3000"
echo "Mock API: http://localhost:3001"
echo ""
echo "Note: Using development servers (not production build) for hot reload and better debugging"
echo ""

# This script stops only the servers it starts itself. It used to begin with
# `pkill -f "yarn.*dev"`, which also killed every other checkout's (and any
# unrelated project's) yarn dev server. If a server from an earlier run still
# holds port 3000 or 3001, the new one fails to bind and says so; stop that
# run with Ctrl+C in its terminal.

# Job control: each server leads a process group of its own (PGID = its PID),
# so the cleanup signals yarn and everything it started, and nothing else.
# Under job control a background job keeps the terminal as its stdin, and a
# dev server that puts a TTY stdin in raw mode (Vite's key shortcuts) is
# stopped by SIGTTOU from a background group; so stdin is /dev/null, as it is
# for a background job without job control.
set -m

# Start mock server in background
cd webui
yarn workspace ah-webui-mock-server run dev </dev/null &
MOCK_PID=$!

# Start SSR dev server in background
yarn workspace ah-webui-ssr-sidecar run dev </dev/null &
SSR_PID=$!
set +m

# Wait a moment for servers to start
sleep 3

echo "Servers started successfully!"
echo "Press Ctrl+C to stop both servers"

# Function to cleanup on exit
cleanup() {
  echo ""
  echo "Stopping servers..."
  kill -TERM -- "-$MOCK_PID" 2>/dev/null || true
  kill -TERM -- "-$SSR_PID" 2>/dev/null || true
  exit 0
}

# Set trap for cleanup
trap cleanup INT TERM

# Wait for user to stop
wait
