#!/usr/bin/env bash
# Copyright 2025 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# install-ah.sh -- Install Agent Harbor and verify health.
#
# This script is executed as a Packer provisioner inside the VM being built.
# It installs Agent Harbor via the official install script and then runs the
# self-test to verify the installation is healthy.
#
# Environment variables (set by Packer):
#   AH_VERSION        - Version to install (default: "latest", meaning HEAD).
#   AH_INSTALL_FLAGS  - Additional flags to pass to the install script
#                       (default: empty).
#   AH_BINARY         - Path (inside the VM) of an `ah` binary uploaded by
#                       the build. When set, it is installed as /usr/bin/ah
#                       instead of running the install script, so an image
#                       can be built from a specific build without network
#                       access to the release channel (default: empty).
#
# References:
#   - AH install script:  https://install.agent-harbor.com
#   - AH health check:    `ah health --self-test`

set -euo pipefail

AH_VERSION="${AH_VERSION:-latest}"
AH_INSTALL_FLAGS="${AH_INSTALL_FLAGS:-}"
AH_BINARY="${AH_BINARY:-}"

echo "=== Agent Harbor Installation ==="
echo "Version:       ${AH_VERSION}"
echo "Install flags: ${AH_INSTALL_FLAGS:-<none>}"
echo "Binary:        ${AH_BINARY:-<from the install script>}"

# ---------------------------------------------------------------------------
# Install Agent Harbor
# ---------------------------------------------------------------------------

if [ -n "${AH_BINARY:-}" ]; then
  echo "Installing the uploaded binary ${AH_BINARY} as /usr/bin/ah..."
  install -m 0755 "${AH_BINARY}" /usr/bin/ah
else
  echo "Downloading and running the install script..."
  # The install script auto-detects the distribution and architecture.
  # shellcheck disable=SC2086
  curl -fsSL https://install.agent-harbor.com | sh -s -- ${AH_INSTALL_FLAGS}
fi

# ---------------------------------------------------------------------------
# Verify installation
# ---------------------------------------------------------------------------

echo ""
echo "Verifying Agent Harbor installation..."

# Check that the ah binary is in PATH.
if ! command -v ah >/dev/null 2>&1; then
  echo "ERROR: 'ah' binary not found in PATH after installation."
  exit 1
fi

AH_INSTALLED_VERSION="$(ah --version 2>/dev/null || echo 'unknown')"
echo "Installed version: ${AH_INSTALLED_VERSION}"

# Run the health self-test.  This verifies the binary is functional, the
# configuration is valid, and optional dependencies (FUSE, etc.) are
# present.  The --json flag produces machine-readable output.
echo ""
echo "Running health self-test..."
if ah health --self-test; then
  echo "Health self-test: PASSED"
else
  echo "WARNING: Health self-test failed.  The image will still be built,"
  echo "but some Agent Harbor features may not work out of the box."
  echo "Users should run 'ah health --self-test' after first boot to diagnose."
fi

echo ""
echo "Agent Harbor installation complete."
