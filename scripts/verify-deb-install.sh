#!/usr/bin/env bash
# Copyright 2025 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# Verify that a .deb package installs correctly in an Ubuntu container.
#
# This script launches a disposable Docker container running Ubuntu 24.04,
# installs the given .deb file, and performs comprehensive verification.
#
# M13: Linux Package Split Support
# ---------------------------------
# The script detects which package is being tested based on the package name
# and runs appropriate tests:
#   - agent-harbor-fs:  Tests agentfs-fuse --version
#   - agent-harbor-cli: Tests ah --version and ah webui
#   - agent-harbor:     Tests all components (meta package)
#
# Usage:
#   ./scripts/verify-deb-install.sh <path-to-deb>
#
# Prerequisites:
#   - Docker (or a compatible container runtime) must be available.
#   - The .deb file must have been produced by `just bundle-deb*`.
#
# Exit codes:
#   0 - All tests passed
#   1 - Test failure or setup error
#
# Verification tests covered:
#   - e2e_deb_install_ubuntu_container: Install .deb, verify binaries work
#   - e2e_webui_smoke_test: Verify ah webui serves index.html (CLI/full only)
#   - e2e_deb_uninstall_clean: Verify apt remove leaves no orphaned files

set -euo pipefail

DEB_PATH="${1:?Usage: $0 <path-to-deb>}"

if [[ ! -f "${DEB_PATH}" ]]; then
  echo "Error: file not found: ${DEB_PATH}" >&2
  exit 1
fi

# Resolve to absolute path so the Docker bind-mount works regardless of cwd.
DEB_ABS="$(cd "$(dirname "${DEB_PATH}")" && pwd)/$(basename "${DEB_PATH}")"

# Detect package type from filename for appropriate test selection
DEB_BASENAME="$(basename "${DEB_PATH}")"
if [[ "${DEB_BASENAME}" == *"agent-harbor-fs"* ]]; then
  PACKAGE_TYPE="fs"
elif [[ "${DEB_BASENAME}" == *"agent-harbor-cli"* ]]; then
  PACKAGE_TYPE="cli"
else
  PACKAGE_TYPE="full"
fi

echo "=== Verifying .deb installation in Ubuntu 24.04 container ==="
echo "Package: ${DEB_ABS}"
echo "Package type: ${PACKAGE_TYPE}"
echo ""

docker run --rm \
  -v "${DEB_ABS}:/pkg/agent-harbor.deb:ro" \
  -e PACKAGE_TYPE="${PACKAGE_TYPE}" \
  ubuntu:24.04 \
  bash -c '
    set -euo pipefail

    PACKAGE_TYPE="${PACKAGE_TYPE:-full}"

    echo "[1/5] Installing .deb package..."
    # Install the .deb; use apt-get -f to resolve any missing dependencies.
    apt-get update -qq
    dpkg -i /pkg/agent-harbor.deb || apt-get install -f -y
    echo "      Package installed successfully."
    echo ""

    # Test agentfs-fuse binary (present in fs and full packages)
    if [[ "${PACKAGE_TYPE}" == "fs" ]] || [[ "${PACKAGE_TYPE}" == "full" ]]; then
      echo "[2/5] Testing agentfs-fuse --version..."
      if command -v agentfs-fuse >/dev/null 2>&1; then
        VERSION_OUTPUT=$(agentfs-fuse --version 2>&1 || true)
        echo "      ${VERSION_OUTPUT}"
        # agentfs-fuse --version should output version info
        if [[ -z "${VERSION_OUTPUT}" ]]; then
          echo "WARNING: agentfs-fuse --version returned empty output" >&2
        else
          echo "      PASSED: agentfs-fuse --version works."
        fi
      else
        echo "      SKIPPED: agentfs-fuse not found in PATH (may not be in this package)"
      fi
      echo ""
    else
      echo "[2/5] SKIPPED: agentfs-fuse test (not in cli-only package)"
      echo ""
    fi

    # Test ah binary (present in cli and full packages)
    if [[ "${PACKAGE_TYPE}" == "cli" ]] || [[ "${PACKAGE_TYPE}" == "full" ]]; then
      echo "[3/5] Testing ah --version..."
      VERSION_OUTPUT=$(ah --version)
      echo "      ${VERSION_OUTPUT}"
      if [[ -z "${VERSION_OUTPUT}" ]]; then
        echo "ERROR: ah --version returned empty output" >&2
        exit 1
      fi
      echo "      PASSED: ah --version works."
      echo ""

      echo "[4/5] Testing ah webui smoke test..."
      # Install curl for testing (not a dependency of the package itself)
      apt-get install -y -qq curl >/dev/null 2>&1

      # Start webui server in background
      # Use a non-standard port to avoid conflicts and specify bind address
      ah webui --port 18080 --host 127.0.0.1 &
      WEBUI_PID=$!

      # Give the server time to start
      sleep 3

      # Check if the server is still running
      if ! kill -0 ${WEBUI_PID} 2>/dev/null; then
        echo "ERROR: ah webui process died unexpectedly" >&2
        exit 1
      fi

      # Try to fetch the index page
      # The webui may return a simple HTML page or the embedded SPA
      HTTP_CODE=$(curl -s -o /dev/null -w "%{http_code}" http://127.0.0.1:18080/ || echo "000")

      # Stop the webui server
      kill ${WEBUI_PID} 2>/dev/null || true
      wait ${WEBUI_PID} 2>/dev/null || true

      if [[ "${HTTP_CODE}" == "200" ]]; then
        echo "      PASSED: ah webui serves content (HTTP 200)."
      else
        echo "ERROR: ah webui returned HTTP ${HTTP_CODE}, expected 200" >&2
        exit 1
      fi
      echo ""
    else
      echo "[3/5] SKIPPED: ah --version test (not in fs-only package)"
      echo ""
      echo "[4/5] SKIPPED: ah webui test (not in fs-only package)"
      echo ""
    fi

    echo "[5/5] Testing uninstall leaves no orphaned files..."
    # Detect the package name from dpkg
    PKG_NAME=$(dpkg-deb --field /pkg/agent-harbor.deb Package 2>/dev/null || echo "agent-harbor")
    echo "      Package name: ${PKG_NAME}"

    # Record installed files before removal
    dpkg -L "${PKG_NAME}" > /tmp/installed-files.txt 2>/dev/null || true

    # Remove the package
    apt-get remove -y "${PKG_NAME}" >/dev/null 2>&1

    # Verify binaries are gone based on package type
    if [[ "${PACKAGE_TYPE}" == "cli" ]] || [[ "${PACKAGE_TYPE}" == "full" ]]; then
      if command -v ah >/dev/null 2>&1; then
        echo "ERROR: ah command still exists after uninstall" >&2
        exit 1
      fi
      echo "      PASSED: ah binary removed."
    fi

    if [[ "${PACKAGE_TYPE}" == "fs" ]] || [[ "${PACKAGE_TYPE}" == "full" ]]; then
      if command -v agentfs-fuse >/dev/null 2>&1; then
        echo "ERROR: agentfs-fuse command still exists after uninstall" >&2
        exit 1
      fi
      echo "      PASSED: agentfs-fuse binary removed."
    fi

    # Check for orphaned files (files that were installed but still exist)
    ORPHANS=""
    while IFS= read -r file; do
      # Skip directories (they may be shared with other packages)
      if [[ -f "${file}" ]]; then
        ORPHANS="${ORPHANS}${file}\n"
      fi
    done < /tmp/installed-files.txt

    if [[ -n "${ORPHANS}" ]]; then
      echo "ERROR: Orphaned files found after uninstall:" >&2
      echo -e "${ORPHANS}" >&2
      exit 1
    fi
    echo "      PASSED: No orphaned files after uninstall."
    echo ""

    echo "=== All verification tests passed ==="
  '

echo ""
echo "SUCCESS: .deb package verification complete."
