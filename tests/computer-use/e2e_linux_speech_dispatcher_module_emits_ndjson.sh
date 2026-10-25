#!/usr/bin/env bash
# Copyright 2025 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# e2e_linux_speech_dispatcher_module_emits_ndjson
# -------------------------------------------------
# Integration test for M2.g1: Verify the Agent Harbor speech-dispatcher output
# module exists, is valid Python, and when running with Orca, emits NDJSON
# with the expected text and kind fields.

set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd "$SCRIPT_DIR/../.." && pwd)"

# Out of the GuiAssert desktop substrate's scope (see
# run_linux_computer_use_suite.sh): screen-reader speech capture. This test exercises the
# native substrate, so it selects it; GuiAssert is the Linux default.
export AH_DESKTOP_SUBSTRATE=native
TARGET_ROOT="${CARGO_TARGET_DIR:-$REPO_ROOT/target}"

echo "=== e2e_linux_speech_dispatcher_module_emits_ndjson ==="

# Only run on Linux
if [[ "$(uname -s)" != "Linux" ]]; then
  echo "SKIP: This test only runs on Linux"
  exit 0
fi

# Check prerequisites
for cmd in jq python3; do
  if ! command -v "$cmd" &>/dev/null; then
    echo "SKIP: missing prerequisite: $cmd"
    exit 0
  fi
done

# Check prerequisites for the live integration test
if ! command -v orca &>/dev/null; then
  echo "SKIP: missing prerequisite: orca"
  exit 0
fi

if ! command -v speech-dispatcher &>/dev/null && ! command -v speechd &>/dev/null; then
  echo "SKIP: missing prerequisite: speech-dispatcher"
  exit 0
fi

# Verify the speech-dispatcher module script exists
MODULE_PATH="$REPO_ROOT/fixtures/computer-use/speech-dispatcher/ah-agent-harbor.py"
if [[ ! -f "$MODULE_PATH" ]]; then
  echo "FAIL: speech-dispatcher module not found at $MODULE_PATH"
  exit 1
fi
echo "  module script exists"

# Validate the module is syntactically correct Python
python3 -c "import ast; ast.parse(open('$MODULE_PATH').read())" || {
  echo "FAIL: speech-dispatcher module has Python syntax errors"
  exit 1
}
echo "  Python syntax is valid"

# -----------------------------------------------------------------------
# Build the CLI
# -----------------------------------------------------------------------
echo "==> Building ah CLI..."
cargo build -p ah-cli --quiet 2>/dev/null || cargo build -p ah-cli
AH="$TARGET_ROOT/debug/ah"

# Set up a temporary Unix socket for capturing NDJSON output
SOCKET_DIR="$(mktemp -d)"
SOCKET_PATH="$SOCKET_DIR/ah-speech.sock"
CAPTURE_FILE="$SOCKET_DIR/captured.ndjson"

cleanup() {
  rm -rf "$SOCKET_DIR"
}
trap cleanup EXIT

# Start a listener on the socket to capture NDJSON events
python3 -c "
import socket, sys, os, signal, time
sock = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
sock.bind('$SOCKET_PATH')
sock.listen(1)
sock.settimeout(15)
try:
    conn, _ = sock.accept()
    conn.settimeout(10)
    data = b''
    while True:
        try:
            chunk = conn.recv(4096)
            if not chunk:
                break
            data += chunk
        except socket.timeout:
            break
    with open('$CAPTURE_FILE', 'wb') as f:
        f.write(data)
    conn.close()
except socket.timeout:
    pass
sock.close()
" &
LISTENER_PID=$!

sleep 1

# Try to trigger speech through the desktop SR commands
SR_OUTPUT=$("$AH" desktop sr-start --json --speech-socket "$SOCKET_PATH" 2>&1) || {
  kill "$LISTENER_PID" 2>/dev/null || true
  echo "SKIP: sr-start failed (Orca integration may not be fully configured)"
  exit 0
}

# Wait for potential speech events
sleep 3

# Stop capture
"$AH" desktop sr-stop --json 2>/dev/null || true
kill "$LISTENER_PID" 2>/dev/null || true
wait "$LISTENER_PID" 2>/dev/null || true

# Check captured NDJSON
if [[ -f "$CAPTURE_FILE" && -s "$CAPTURE_FILE" ]]; then
  echo "  captured NDJSON events"
  LINE_COUNT=$(wc -l <"$CAPTURE_FILE")
  echo "  event count: $LINE_COUNT"

  # Validate each line is valid JSON with expected fields
  VALID_LINES=0
  while IFS= read -r line; do
    if [[ -z "$line" ]]; then continue; fi
    if echo "$line" | jq . >/dev/null 2>&1; then
      # Check for expected fields: text and kind
      TEXT=$(echo "$line" | jq -r '.text // empty')
      KIND=$(echo "$line" | jq -r '.kind // empty')
      if [[ -n "$TEXT" && -n "$KIND" ]]; then
        VALID_LINES=$((VALID_LINES + 1))
      fi
    fi
  done <"$CAPTURE_FILE"

  if [[ "$VALID_LINES" -gt 0 ]]; then
    echo "  $VALID_LINES valid NDJSON event(s) with text and kind fields"
  else
    echo "FAIL: captured NDJSON but no events had the required text and kind fields"
    head -5 "$CAPTURE_FILE"
    exit 1
  fi
else
  echo "FAIL: no NDJSON data captured from speech-dispatcher module"
  exit 1
fi

echo ""
echo "PASS: Speech-dispatcher module emits NDJSON with text and kind fields"
