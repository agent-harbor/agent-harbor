#!/bin/bash
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

# Test script for session socket server integration

set -e

TARGET_ROOT="${CARGO_TARGET_DIR:-target}"

echo "Building ah-cli..."
cargo build --package ah-cli --release

echo "Testing session socket server..."
echo "Terminal 1: Starting sandbox with session socket"
timeout 10 "$TARGET_ROOT/release/ah" agent sandbox -- bash -c 'for i in {1..5}; do echo "Line $i"; sleep 1; done' &
SANDBOX_PID=$!

# Wait a moment for session socket to be created
sleep 2

echo "Checking for session socket..."
SESSION_SOCK=$(find /tmp -name "ah-sandbox-session-*.sock" -type s 2>/dev/null | head -1)
if [ -z "$SESSION_SOCK" ]; then
  echo "ERROR: Session socket not found"
  kill $SANDBOX_PID 2>/dev/null || true
  exit 1
fi

echo "Found session socket: $SESSION_SOCK"

# Test follower connection
echo "Terminal 2: Connecting as follower..."
timeout 5 "$TARGET_ROOT/release/ah" show-sandbox-execution test-cmd --session-socket "$SESSION_SOCK" &
FOLLOWER_PID=$!

# Wait for sandbox to complete
wait $SANDBOX_PID
SANDBOX_EXIT=$?

# Wait for follower to complete
wait $FOLLOWER_PID
FOLLOWER_EXIT=$?

echo "Sandbox exit code: $SANDBOX_EXIT"
echo "Follower exit code: $FOLLOWER_EXIT"

if [ $SANDBOX_EXIT -eq 0 ] && [ $FOLLOWER_EXIT -eq 0 ]; then
  echo "SUCCESS: Session socket server working correctly"
  exit 0
else
  echo "FAILURE: One or more components failed"
  exit 1
fi
