#!/usr/bin/env bash
# Copyright 2025 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

# Local development enrollment example
# Uses dev identity provider with self-signed certificates

set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd "$SCRIPT_DIR/../.." && pwd)"
DATA_DIR="${DATA_DIR:-/tmp/ah-dev-enrollment}"

echo "=== Agent Harbor Local Development Enrollment ==="
echo "Data directory: $DATA_DIR"

mkdir -p "$DATA_DIR"

# Start access point in background
echo "Starting access point..."
ah agent access-point \
  --fleet-listen 127.0.0.1:4433 \
  --data-dir "$DATA_DIR/access-point" \
  &
AP_PID=$!
echo "Access point started (PID: $AP_PID)"

# Wait for access point to be ready
sleep 2

# Enroll executor with dev identity
echo "Enrolling executor..."
ah agent enroll \
  --remote-server https://127.0.0.1:4433 \
  --name dev-executor-1 \
  --data-dir "$DATA_DIR/executor-1"

echo ""
echo "=== Enrollment Complete ==="
echo "Access point PID: $AP_PID"
echo "Executor data: $DATA_DIR/executor-1"
echo ""
echo "To stop: kill $AP_PID"
