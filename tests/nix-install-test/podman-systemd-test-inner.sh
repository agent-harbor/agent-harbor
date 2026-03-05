#!/bin/bash
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# Inner test script for the Podman systemd install test.
# Runs inside a container with systemd as PID 1.
# Verifies that Nix installation works correctly in a systemd environment.
#
# Usage (inside container):
#   /test/podman-systemd-test-inner.sh /test/test.log

set -e

LOG_FILE="${1:-/tmp/test.log}"

# Redirect all output to log file for debugging
exec >"$LOG_FILE" 2>&1

echo "=== Testing Agent Harbor install with systemd init ==="
echo "Running as: $(whoami) (UID: $(id -u))"
echo "PID 1: $(ps -p 1 -o comm= 2>/dev/null || echo 'unknown')"
echo "Systemd status: $(systemctl is-system-running 2>/dev/null || echo 'unknown')"
echo "Date: $(date -Iseconds)"
echo ""

# Verify systemd is running as PID 1
PID1_COMM=$(ps -p 1 -o comm= 2>/dev/null || echo "unknown")
if [ "$PID1_COMM" != "systemd" ]; then
  echo "WARNING: PID 1 is '$PID1_COMM', expected 'systemd'"
  echo "  -> Continuing anyway, but this test is designed for systemd init"
fi

echo "[1/4] Verifying systemd environment..."
echo "  -> Checking systemctl availability..."
if command -v systemctl >/dev/null 2>&1; then
  echo "  -> systemctl is available"
  echo "  -> System state: $(systemctl is-system-running 2>/dev/null || echo 'unavailable')"
else
  echo "  -> systemctl not found, but continuing..."
fi

echo ""
echo "[2/4] Running install script..."
NO_CONFIRM=true GITHUB_TOKEN="${GITHUB_TOKEN:-}" /test/install/install-nix.sh 2>&1 || {
  echo "ERROR: install-nix.sh failed"
  exit 1
}

# Ensure nix-daemon is started and running (systemd multi-user install)
echo ""
echo "  -> Ensuring nix-daemon is started..."
if systemctl is-enabled nix-daemon.service >/dev/null 2>&1 ||
  systemctl is-enabled nix-daemon.socket >/dev/null 2>&1; then
  # Reload systemd to pick up the new unit files
  systemctl daemon-reload 2>/dev/null || true
  # Start the socket (preferred) or service
  if systemctl is-enabled nix-daemon.socket >/dev/null 2>&1; then
    systemctl start nix-daemon.socket 2>&1 || true
    echo "  -> Started nix-daemon.socket"
  else
    systemctl start nix-daemon.service 2>&1 || true
    echo "  -> Started nix-daemon.service"
  fi
  # Wait for socket to be ready
  wait_count=0
  while [ "$wait_count" -lt 10 ]; do
    if [ -S /nix/var/nix/daemon-socket/socket ]; then
      echo "  -> Nix daemon socket is ready"
      break
    fi
    sleep 1
    wait_count=$((wait_count + 1))
  done
fi

echo ""
echo "[3/4] Setting up PATH..."
if [ -d "$HOME/.nix-profile/bin" ]; then
  export PATH="$HOME/.nix-profile/bin:$PATH"
  echo "  -> Added \$HOME/.nix-profile/bin to PATH"
fi
if [ -d "/nix/var/nix/profiles/default/bin" ]; then
  export PATH="/nix/var/nix/profiles/default/bin:$PATH"
  echo "  -> Added /nix/var/nix/profiles/default/bin to PATH"
fi

echo ""
echo "[4/4] Verifying installation..."
if ! command -v ah >/dev/null 2>&1; then
  echo "ERROR: ah not found in PATH"
  echo "  -> PATH is: $PATH"
  exit 1
fi
echo "  -> 'ah' found at: $(command -v ah)"

echo "  -> Running 'ah --version'..."
ah --version 2>&1 || echo "  -> 'ah --version' failed (non-fatal)"

echo "  -> Running 'ah health --json'..."
if ! ah health --json 2>&1; then
  echo "ERROR: Health check failed"
  exit 1
fi
echo "  -> Health check passed"

# Check if nix-daemon service is running (multi-user install creates this)
echo ""
echo "=== Checking Nix daemon status ==="
if systemctl is-active nix-daemon.service >/dev/null 2>&1; then
  echo "nix-daemon.service: $(systemctl is-active nix-daemon.service)"
  echo "Nix daemon is running as a systemd service"
elif systemctl is-active nix-daemon.socket >/dev/null 2>&1; then
  echo "nix-daemon.socket: $(systemctl is-active nix-daemon.socket)"
  echo "Nix daemon socket is active"
else
  echo "nix-daemon service/socket not active (may be single-user install or different setup)"
fi

# Show Nix configuration
echo ""
echo "=== Nix configuration ==="
if [ -f /etc/nix/nix.custom.conf ]; then
  echo "Contents of /etc/nix/nix.custom.conf:"
  cat /etc/nix/nix.custom.conf
elif [ -f /etc/nix/nix.conf ]; then
  echo "Contents of /etc/nix/nix.conf:"
  cat /etc/nix/nix.conf
fi

echo ""
echo "=== Podman systemd init test passed ==="
echo "Completed at: $(date -Iseconds)"
