#!/usr/bin/env bash
# Copyright 2025 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# Verify that an AppImage runs correctly in an Ubuntu container.
#
# This script launches a disposable Docker container running Ubuntu 24.04
# with FUSE support, executes the given AppImage, and performs comprehensive
# verification:
#   1. Run the AppImage and verify `ah --version` works
#   2. Smoke test `ah webui` (start server, curl index.html)
#
# Note: AppImage is a portable format - there is no install/uninstall to test.
# The nix-appimage variant uses User Namespaces and squashfs for fast startup.
#
# Usage:
#   ./scripts/verify-appimage.sh <path-to-appimage>
#
# Prerequisites:
#   - Docker (or a compatible container runtime) must be available.
#   - The container must have access to /dev/fuse (--device or --privileged).
#   - The AppImage must have been produced by `just bundle-appimage`.
#
# Exit codes:
#   0 - All tests passed
#   1 - Test failure or setup error
#
# Verification tests covered:
#   - e2e_appimage_ubuntu_container: Run AppImage, verify ah --version works
#   - e2e_webui_smoke_test: Verify ah webui serves index.html

set -euo pipefail

APPIMAGE_PATH="${1:?Usage: $0 <path-to-appimage>}"

if [[ ! -f "${APPIMAGE_PATH}" ]]; then
  echo "Error: file not found: ${APPIMAGE_PATH}" >&2
  exit 1
fi

# Resolve to absolute path so the Docker bind-mount works regardless of cwd.
APPIMAGE_ABS="$(cd "$(dirname "${APPIMAGE_PATH}")" && pwd)/$(basename "${APPIMAGE_PATH}")"

echo "=== Verifying AppImage in Ubuntu 24.04 container ==="
echo "AppImage: ${APPIMAGE_ABS}"
echo ""

# --privileged is needed because AppImage may use FUSE to mount itself,
# and the nix-appimage variant uses User Namespaces which require
# unprivileged user namespaces to be enabled in the kernel.
docker run --rm --network host \
  --privileged \
  -v "${APPIMAGE_ABS}:/pkg/agent-harbor.AppImage:ro" \
  ubuntu:24.04 \
  bash -c '
    set -euo pipefail

    echo "[1/3] Setting up AppImage environment..."
    apt-get update -qq && apt-get install -y -qq fuse libfuse2 curl > /dev/null 2>&1
    cp /pkg/agent-harbor.AppImage /tmp/agent-harbor.AppImage
    chmod +x /tmp/agent-harbor.AppImage
    # Create a symlink for easier invocation
    ln -sf /tmp/agent-harbor.AppImage /usr/local/bin/ah
    echo "      AppImage prepared."
    echo ""

    echo "[2/3] Testing ah --version..."
    VERSION_OUTPUT=$(/tmp/agent-harbor.AppImage --version)
    echo "      ${VERSION_OUTPUT}"
    if [[ -z "${VERSION_OUTPUT}" ]]; then
      echo "ERROR: ah --version returned empty output" >&2
      exit 1
    fi
    echo "      PASSED: ah --version works."
    echo ""

    echo "[3/3] Testing ah webui smoke test..."
    # Start webui server in background
    # Use a non-standard port to avoid conflicts and specify bind address
    /tmp/agent-harbor.AppImage webui --port 18080 --host 127.0.0.1 &
    WEBUI_PID=$!

    # Give the server time to start (AppImage may take longer due to squashfs mount)
    sleep 5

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

    echo "=== All verification tests passed ==="
  '

echo ""
echo "SUCCESS: AppImage verification complete."
