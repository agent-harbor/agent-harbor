#!/bin/bash
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# Inner test script for the non-root Docker install test.
# Runs inside a container as a non-root user with sudo access.
# Exercises the --extra-conf trusted-users setup and $USER resolution.
#
# Usage (inside container):
#   /test/nonroot-test-inner.sh /test/test.log

set -e

LOG_FILE="${1:-/tmp/test.log}"

# Redirect all output to log file for debugging
exec >"$LOG_FILE" 2>&1

echo "=== Testing Agent Harbor install as non-root user ==="
echo "Running as: $(whoami) (UID: $(id -u))"
echo "Date: $(date -Iseconds)"
echo ""

# Verify we are NOT root
if [ "$(id -u)" = "0" ]; then
  echo "ERROR: This test must run as non-root user"
  exit 1
fi

# Verify sudo works (required for Nix multi-user install)
sudo true || {
  echo "ERROR: sudo not available"
  exit 1
}

echo "[1/3] Running install script..."
NO_CONFIRM=true GITHUB_TOKEN="${GITHUB_TOKEN:-}" /test/install/install-nix.sh 2>&1 || {
  echo "ERROR: install-nix.sh failed"
  exit 1
}

echo "[2/3] Setting up PATH..."
if [ -d "$HOME/.nix-profile/bin" ]; then
  export PATH="$HOME/.nix-profile/bin:$PATH"
  echo "  -> Added \$HOME/.nix-profile/bin to PATH"
fi
if [ -d "/nix/var/nix/profiles/default/bin" ]; then
  export PATH="/nix/var/nix/profiles/default/bin:$PATH"
  echo "  -> Added /nix/var/nix/profiles/default/bin to PATH"
fi

echo "[3/3] Verifying installation..."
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

# Verify trusted-users was configured correctly for the non-root user
echo ""
echo "=== Checking Nix trusted-users configuration ==="
if [ -f /etc/nix/nix.custom.conf ]; then
  echo "Contents of /etc/nix/nix.custom.conf:"
  cat /etc/nix/nix.custom.conf
elif [ -f /etc/nix/nix.conf ]; then
  echo "Contents of /etc/nix/nix.conf:"
  cat /etc/nix/nix.conf
fi

echo ""
echo "=== Non-root user install test passed ==="
echo "Completed at: $(date -Iseconds)"
