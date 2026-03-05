#!/usr/bin/env bash
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# macOS install test for Agent Harbor
# Tests the install-nix.sh script on a native macOS environment (no Docker).
#
# Expects the following environment variables:
#   STORE_PATH_x86_64_linux      - Nix store path for x86_64-linux (passed through)
#   STORE_PATH_aarch64_darwin    - Nix store path for aarch64-darwin (used for install)
#   GITHUB_TOKEN                 - GitHub token for API access (optional)
#
# Usage:
#   ./tests/nix-install-test/macos-test.sh

set -euo pipefail

SCRIPT_DIR=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)
PROJECT_ROOT=$(cd "$SCRIPT_DIR/../.." && pwd)

echo "=== Testing Agent Harbor install script on macOS ==="
echo "Architecture: $(uname -m)"
echo "macOS version: $(sw_vers -productVersion)"
echo ""

# Run the install script in non-interactive mode
echo "[1/2] Running install script..."
NO_CONFIRM=true "$PROJECT_ROOT/install/install-nix.sh"

# Add Nix profile to PATH (install-nix.sh runs in a subshell so PATH
# updates don't propagate to the caller)
echo ""
echo "[2/2] Verifying installation..."
if [ -d "$HOME/.nix-profile/bin" ]; then
  export PATH="$HOME/.nix-profile/bin:$PATH"
fi
if [ -d "/nix/var/nix/profiles/default/bin" ]; then
  export PATH="/nix/var/nix/profiles/default/bin:$PATH"
fi

command -v ah || {
  echo "ERROR: ah not found in PATH"
  exit 1
}
ah --version
ah health --json

echo ""
echo "=== macOS install test passed ==="
