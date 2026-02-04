#!/usr/bin/env bash
# Copyright 2025 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# Verify that an AppImage runs correctly in an Ubuntu container.
#
# This script launches a disposable Docker container running Ubuntu 24.04
# with FUSE support, executes the given AppImage, and checks that the
# `ah` binary inside it reports a version string.
#
# Usage:
#   ./scripts/verify-appimage.sh <path-to-appimage>
#
# Prerequisites:
#   - Docker (or a compatible container runtime) must be available.
#   - The container must have access to /dev/fuse (--device or --privileged).
#   - The AppImage must have been produced by `just bundle-appimage`.

set -euo pipefail

APPIMAGE_PATH="${1:?Usage: $0 <path-to-appimage>}"

if [[ ! -f "${APPIMAGE_PATH}" ]]; then
  echo "Error: file not found: ${APPIMAGE_PATH}" >&2
  exit 1
fi

# Resolve to absolute path so the Docker bind-mount works regardless of cwd.
APPIMAGE_ABS="$(cd "$(dirname "${APPIMAGE_PATH}")" && pwd)/$(basename "${APPIMAGE_PATH}")"

echo "Verifying AppImage in Ubuntu 24.04 container..."
# --privileged is needed because AppImage may use FUSE to mount itself,
# and the nix-appimage variant uses User Namespaces which require
# unprivileged user namespaces to be enabled in the kernel.
docker run --rm \
  --privileged \
  -v "${APPIMAGE_ABS}:/pkg/agent-harbor.AppImage:ro" \
  ubuntu:24.04 \
  bash -c '
    set -euo pipefail
    apt-get update -qq && apt-get install -y -qq fuse libfuse2 > /dev/null 2>&1
    cp /pkg/agent-harbor.AppImage /tmp/agent-harbor.AppImage
    chmod +x /tmp/agent-harbor.AppImage
    /tmp/agent-harbor.AppImage --version
    echo "Verification passed: AppImage runs and ah reports its version."
  '
