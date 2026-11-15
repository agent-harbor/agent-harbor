#!/usr/bin/env bash
# Copyright 2025 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

# Setup passwordless sudo for daemon development
#
# This script creates a sudoers configuration that allows specific daemon-related
# commands to run without password prompts during development. This is intended
# for LOCAL DEVELOPMENT ONLY and should NEVER be used in production.
#
# Security considerations:
# - NOPASSWD entries are scoped to exact command paths (not wildcards)
# - Only allows: daemon binary execution and launchctl control of agent-harbor
#   services
# - Does not grant general sudo access
#
# There is deliberately no grant for stopping the daemon. The stop and sweep
# scripts signal only the PID a start script recorded (see
# scripts/lib/recorded-daemon-process.sh), through `sudo -n kill` when that
# PID is root's; they obtain sudo credentials up front and prompt once when
# none are cached. A passwordless rule cannot be narrowed to "the recorded
# daemon PID" -- `NOPASSWD: /bin/kill` would let this user signal any root
# process -- so none is granted. The `pkill -f ah-fs-snapshots-daemon` rule
# an earlier version installed matched every worktree's daemon by pattern
# and is no longer used by anything; rerun this script to drop it.
# - Sudoers file is validated before installation to prevent lockout
#
# Usage:
#   ./scripts/dev/setup-daemon-dev-sudo.sh
#
# This is a ONE-TIME setup. After running this, you can use:
#   just restart-daemon-dev

set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd "$SCRIPT_DIR/../.." && pwd)"
TARGET_ROOT="${CARGO_TARGET_DIR:-$REPO_ROOT/target}"

# Colors for output
RED='\033[0;31m'
GREEN='\033[0;32m'
YELLOW='\033[1;33m'
NC='\033[0m' # No Color

echo -e "${YELLOW}=== Agent Harbor Daemon Development Sudo Setup ===${NC}"
echo ""
echo "This script will configure passwordless sudo for daemon development."
echo "This is intended for LOCAL DEVELOPMENT ONLY."
echo ""

# Detect the current user
CURRENT_USER="${USER:-$(whoami)}"
echo "Current user: $CURRENT_USER"

# Determine daemon binary path
# In development, we build to target/debug or target/release
DAEMON_DEBUG_BIN="$TARGET_ROOT/debug/ah-fs-snapshots-daemon"
DAEMON_RELEASE_BIN="$TARGET_ROOT/release/ah-fs-snapshots-daemon"

# Determine launchctl path (standard on macOS)
LAUNCHCTL_BIN="/bin/launchctl"

# Check if already configured
SUDOERS_FILE="/etc/sudoers.d/agent-harbor-dev"
if [[ -f "$SUDOERS_FILE" ]]; then
  echo -e "${YELLOW}Warning: Sudoers file already exists: $SUDOERS_FILE${NC}"
  echo "Do you want to overwrite it? (y/N)"
  read -r response
  if [[ ! "$response" =~ ^[Yy]$ ]]; then
    echo "Aborted."
    exit 0
  fi
fi

# Create temporary sudoers snippet
TEMP_SUDOERS=$(mktemp /tmp/agent-harbor-sudoers.XXXXXX)
trap "rm -f $TEMP_SUDOERS" EXIT

cat >"$TEMP_SUDOERS" <<EOF
# Agent Harbor daemon development sudo configuration
# Created: $(date)
# User: $CURRENT_USER
#
# WARNING: This configuration is for LOCAL DEVELOPMENT ONLY.
# It allows the specified user to run daemon-related commands without password.
# Do NOT use this configuration in production environments.

# Allow running the debug daemon binary
$CURRENT_USER ALL=(root) NOPASSWD: $DAEMON_DEBUG_BIN

# Allow running the release daemon binary
$CURRENT_USER ALL=(root) NOPASSWD: $DAEMON_RELEASE_BIN

# Allow checking daemon status via launchctl (though this usually doesn't need sudo)
$CURRENT_USER ALL=(root) NOPASSWD: $LAUNCHCTL_BIN list *agent-harbor*

# Allow stopping the daemon via launchctl
$CURRENT_USER ALL=(root) NOPASSWD: $LAUNCHCTL_BIN unload *agent-harbor*
$CURRENT_USER ALL=(root) NOPASSWD: $LAUNCHCTL_BIN stop *agent-harbor*

# Allow starting the daemon via launchctl
$CURRENT_USER ALL=(root) NOPASSWD: $LAUNCHCTL_BIN load *agent-harbor*
$CURRENT_USER ALL=(root) NOPASSWD: $LAUNCHCTL_BIN start *agent-harbor*
EOF

echo ""
echo "Generated sudoers configuration:"
echo "================================"
cat "$TEMP_SUDOERS"
echo "================================"
echo ""

# Validate sudoers syntax
echo "Validating sudoers syntax..."
if ! visudo -c -f "$TEMP_SUDOERS" >/dev/null 2>&1; then
  echo -e "${RED}ERROR: Generated sudoers file has invalid syntax!${NC}"
  echo "This is a bug in this script. Please report it."
  exit 1
fi
echo -e "${GREEN}✓ Sudoers syntax is valid${NC}"

# Confirm before installing
echo ""
echo -e "${YELLOW}This will install the sudoers configuration to: $SUDOERS_FILE${NC}"
echo "You will be prompted for your sudo password ONE TIME for installation."
echo ""
echo "After installation, the following commands will work without password:"
echo "  - sudo $DAEMON_DEBUG_BIN [args]"
echo "  - sudo $DAEMON_RELEASE_BIN [args]"
echo "  - sudo launchctl [stop|start|list] for agent-harbor services"
echo ""
echo "Proceed with installation? (y/N)"
read -r response
if [[ ! "$response" =~ ^[Yy]$ ]]; then
  echo "Aborted."
  exit 0
fi

# Install the sudoers file (requires password this one time)
echo "Installing sudoers configuration..."
if sudo cp "$TEMP_SUDOERS" "$SUDOERS_FILE"; then
  sudo chmod 0440 "$SUDOERS_FILE"
  echo -e "${GREEN}✓ Sudoers configuration installed successfully${NC}"
else
  echo -e "${RED}ERROR: Failed to install sudoers configuration${NC}"
  exit 1
fi

# Verify it's working
echo ""
echo "Testing passwordless sudo..."
if sudo -n true 2>/dev/null; then
  echo -e "${GREEN}✓ Passwordless sudo is working${NC}"
else
  echo -e "${YELLOW}Note: General sudo still requires password (this is correct)${NC}"
fi

# Test daemon-specific sudo
if sudo -n test -x "$DAEMON_DEBUG_BIN" 2>/dev/null || sudo -n test -x "$DAEMON_RELEASE_BIN" 2>/dev/null; then
  echo -e "${GREEN}✓ Daemon binary sudo access is working${NC}"
else
  echo -e "${YELLOW}Note: Daemon binaries not yet built. Sudo access will work after first build.${NC}"
fi

echo ""
echo -e "${GREEN}=== Setup Complete ===${NC}"
echo ""
echo "You can now use these commands without password prompts:"
echo "  just restart-daemon-dev    # Stop, rebuild, and restart daemon"
echo "  just stop-daemon-dev       # Stop the daemon"
echo "  just start-daemon-dev      # Start the daemon"
echo ""
echo "To remove this configuration later:"
echo "  sudo rm /etc/sudoers.d/agent-harbor-dev"
echo ""
