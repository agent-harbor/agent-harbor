#!/usr/bin/env bash
# Copyright 2025 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# Verify that a .deb package installs correctly in an Ubuntu container.
#
# This script launches a disposable Docker container running Ubuntu 24.04,
# installs the given .deb file, and performs comprehensive verification:
#   1. Install the .deb package
#   2. Verify `ah --version` works
#   3. Smoke test `ah webui` (start server, curl index.html)
#   4. Uninstall and verify no orphaned files remain
#
# Usage:
#   ./scripts/verify-deb-install.sh <path-to-deb>
#
# Prerequisites:
#   - Docker (or a compatible container runtime) must be available.
#   - The .deb file must have been produced by `just bundle-deb`.
#
# Exit codes:
#   0 - All tests passed
#   1 - Test failure or setup error
#
# Verification tests covered:
#   - e2e_deb_install_ubuntu_container: Install .deb, verify ah --version works
#   - e2e_webui_smoke_test: Verify ah webui serves index.html
#   - e2e_deb_uninstall_clean: Verify apt remove leaves no orphaned files

set -euo pipefail

DEB_PATH="${1:?Usage: $0 <path-to-deb>}"

if [[ ! -f "${DEB_PATH}" ]]; then
  echo "Error: file not found: ${DEB_PATH}" >&2
  exit 1
fi

# Resolve to absolute path so the Docker bind-mount works regardless of cwd.
DEB_ABS="$(cd "$(dirname "${DEB_PATH}")" && pwd)/$(basename "${DEB_PATH}")"

echo "=== Verifying .deb installation in Ubuntu 24.04 container ==="
echo "Package: ${DEB_ABS}"
echo ""

docker run --rm \
  -v "${DEB_ABS}:/pkg/agent-harbor.deb:ro" \
  ubuntu:24.04 \
  bash -c '
    set -euo pipefail

    echo "[1/4] Installing .deb package..."
    # Install the .deb; use apt-get -f to resolve any missing dependencies.
    apt-get update -qq
    dpkg -i /pkg/agent-harbor.deb || apt-get install -f -y
    echo "      Package installed successfully."
    echo ""

    echo "[2/4] Testing ah --version..."
    VERSION_OUTPUT=$(ah --version)
    echo "      ${VERSION_OUTPUT}"
    if [[ -z "${VERSION_OUTPUT}" ]]; then
      echo "ERROR: ah --version returned empty output" >&2
      exit 1
    fi
    echo "      PASSED: ah --version works."
    echo ""

    echo "[3/4] Testing ah webui smoke test..."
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

    echo "[4/4] Testing uninstall leaves no orphaned files..."
    # Record installed files before removal
    dpkg -L agent-harbor > /tmp/installed-files.txt 2>/dev/null || true

    # Remove the package
    apt-get remove -y agent-harbor >/dev/null 2>&1

    # Verify the binary is gone
    if command -v ah >/dev/null 2>&1; then
      echo "ERROR: ah command still exists after uninstall" >&2
      exit 1
    fi
    echo "      PASSED: ah binary removed."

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
