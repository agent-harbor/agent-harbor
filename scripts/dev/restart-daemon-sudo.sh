#!/usr/bin/env bash
# Copyright 2025 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

# Restart the ah-fs-snapshots-daemon for development
#
# This script:
# 1. Stops any running daemon instances
# 2. Rebuilds the daemon binary
# 3. Starts the new daemon instance
#
# Prerequisites:
#   - Run scripts/dev/setup-daemon-dev-sudo.sh once to configure passwordless sudo
#
# Usage:
#   ./scripts/dev/restart-daemon-sudo.sh [--release]
#
# Options:
#   --release    Build and run the release binary (default: debug)

set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd "$SCRIPT_DIR/../.." && pwd)"

# Colors for output
RED='\033[0;31m'
GREEN='\033[0;32m'
YELLOW='\033[1;33m'
BLUE='\033[0;34m'
NC='\033[0m' # No Color

# Parse arguments
BUILD_MODE="debug"
if [[ "${1:-}" == "--release" ]]; then
  BUILD_MODE="release"
fi

echo -e "${BLUE}=== Restarting Agent Harbor Daemon (${BUILD_MODE}) ===${NC}"
echo ""

# Step 1: Stop any running daemon instances
echo -e "${YELLOW}[1/4] Stopping daemon...${NC}"

# Try to stop via launchctl first (if it's managed by launchd)
if sudo -n launchctl list | grep -q "agent-harbor" 2>/dev/null; then
  echo "Stopping daemon via launchctl..."
  sudo -n launchctl stop com.agent-harbor.fs-snapshots-daemon 2>/dev/null || true
  sudo -n launchctl unload ~/Library/LaunchAgents/com.agent-harbor.fs-snapshots-daemon.plist 2>/dev/null || true
fi

# Kill any remaining processes (in case they're running standalone)
if pgrep -f ah-fs-snapshots-daemon >/dev/null 2>&1; then
  echo "Killing remaining daemon processes..."
  sudo -n pkill -f ah-fs-snapshots-daemon || true
  sleep 1

  # Force kill if still running
  if pgrep -f ah-fs-snapshots-daemon >/dev/null 2>&1; then
    echo "Force killing stubborn processes..."
    sudo -n pkill -9 -f ah-fs-snapshots-daemon || true
    sleep 1
  fi
fi

if pgrep -f ah-fs-snapshots-daemon >/dev/null 2>&1; then
  echo -e "${RED}ERROR: Failed to stop daemon${NC}"
  exit 1
else
  echo -e "${GREEN}✓ Daemon stopped${NC}"
fi

# Step 2: Build the daemon
echo ""
echo -e "${YELLOW}[2/4] Building daemon...${NC}"

cd "$REPO_ROOT"

if [[ "$BUILD_MODE" == "release" ]]; then
  cargo build --release -p ah-fs-snapshots-daemon
  DAEMON_BIN="$REPO_ROOT/target/release/ah-fs-snapshots-daemon"
else
  cargo build -p ah-fs-snapshots-daemon
  DAEMON_BIN="$REPO_ROOT/target/debug/ah-fs-snapshots-daemon"
fi

if [[ ! -x "$DAEMON_BIN" ]]; then
  echo -e "${RED}ERROR: Failed to build daemon binary${NC}"
  exit 1
fi

echo -e "${GREEN}✓ Daemon built: $DAEMON_BIN${NC}"

# Step 3: Determine daemon arguments and paths
echo ""
echo -e "${YELLOW}[3/4] Preparing daemon environment...${NC}"

# Socket path (default or from environment)
DAEMON_SOCKET="${AH_FS_SNAPSHOTS_DAEMON_SOCKET:-$HOME/Library/Caches/agent-harbor/run/ah-fs-snapshots-daemon.sock}"
DAEMON_SOCKET_DIR="$(dirname "$DAEMON_SOCKET")"

# Ensure socket directory exists
mkdir -p "$DAEMON_SOCKET_DIR"

# Remove stale socket if it exists
if [[ -S "$DAEMON_SOCKET" ]]; then
  echo "Removing stale socket: $DAEMON_SOCKET"
  rm -f "$DAEMON_SOCKET"
fi

# Log directory
LOG_DIR="$HOME/Library/Logs/agent-harbor"
mkdir -p "$LOG_DIR"
LOG_FILE="$LOG_DIR/ah-fs-snapshots-daemon.log"

echo "Socket path: $DAEMON_SOCKET"
echo "Log file: $LOG_FILE"
echo -e "${GREEN}✓ Environment prepared${NC}"

# Step 4: Start the daemon
echo ""
echo -e "${YELLOW}[4/4] Starting daemon...${NC}"

# Start daemon in background with sudo
# Redirect stdout/stderr to log file
sudo -n "$DAEMON_BIN" \
  --socket-path "$DAEMON_SOCKET" \
  --log-level debug \
  --log-file "$LOG_FILE" \
  </dev/null \
  >>"$LOG_FILE" 2>&1 &

DAEMON_PID=$!

# Wait a moment for daemon to start
sleep 1

# Check if daemon is running
if ! pgrep -f ah-fs-snapshots-daemon >/dev/null 2>&1; then
  echo -e "${RED}ERROR: Daemon failed to start${NC}"
  echo "Last 20 lines of log file:"
  tail -n 20 "$LOG_FILE" || true
  exit 1
fi

# Check if socket was created
MAX_WAIT=5
for i in $(seq 1 $MAX_WAIT); do
  if [[ -S "$DAEMON_SOCKET" ]]; then
    break
  fi
  if [[ $i -eq $MAX_WAIT ]]; then
    echo -e "${RED}ERROR: Daemon socket not created after ${MAX_WAIT}s${NC}"
    echo "Last 20 lines of log file:"
    tail -n 20 "$LOG_FILE" || true
    exit 1
  fi
  sleep 1
done

echo -e "${GREEN}✓ Daemon started (PID: $DAEMON_PID)${NC}"

# Step 5: Verify daemon is responsive
echo ""
echo -e "${YELLOW}[5/5] Verifying daemon...${NC}"

# Use the check script if it exists
if [[ -x "$REPO_ROOT/scripts/check-ah-fs-snapshots-daemon.sh" ]]; then
  if "$REPO_ROOT/scripts/check-ah-fs-snapshots-daemon.sh" --socket-path "$DAEMON_SOCKET" >/dev/null 2>&1; then
    echo -e "${GREEN}✓ Daemon is responding to requests${NC}"
  else
    echo -e "${YELLOW}Warning: Daemon check failed, but daemon is running${NC}"
    echo "You may need to check the logs: $LOG_FILE"
  fi
else
  echo -e "${YELLOW}Note: Daemon check script not found, skipping verification${NC}"
fi

echo ""
echo -e "${GREEN}=== Daemon Restart Complete ===${NC}"
echo ""
echo "Daemon is running with:"
echo "  PID: $DAEMON_PID"
echo "  Socket: $DAEMON_SOCKET"
echo "  Logs: $LOG_FILE"
echo ""
echo "To view logs:"
echo "  tail -f $LOG_FILE"
echo ""
echo "To stop daemon:"
echo "  just stop-daemon-dev"
echo ""
