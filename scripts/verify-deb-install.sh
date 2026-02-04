#!/usr/bin/env bash
# Copyright 2025 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# Verify that a .deb package installs correctly in an Ubuntu container.
#
# This script launches a disposable Docker container running Ubuntu 24.04,
# installs the given .deb file, and checks that the `ah` binary is
# executable and reports a version string.
#
# Usage:
#   ./scripts/verify-deb-install.sh <path-to-deb>
#
# Prerequisites:
#   - Docker (or a compatible container runtime) must be available.
#   - The .deb file must have been produced by `just bundle-deb`.

set -euo pipefail

DEB_PATH="${1:?Usage: $0 <path-to-deb>}"

if [[ ! -f "${DEB_PATH}" ]]; then
  echo "Error: file not found: ${DEB_PATH}" >&2
  exit 1
fi

# Resolve to absolute path so the Docker bind-mount works regardless of cwd.
DEB_ABS="$(cd "$(dirname "${DEB_PATH}")" && pwd)/$(basename "${DEB_PATH}")"

echo "Verifying .deb installation in Ubuntu 24.04 container..."
docker run --rm \
  -v "${DEB_ABS}:/pkg/agent-harbor.deb:ro" \
  ubuntu:24.04 \
  bash -c '
    set -euo pipefail
    # Install the .deb; use apt-get -f to resolve any missing dependencies.
    dpkg -i /pkg/agent-harbor.deb || apt-get update && apt-get install -f -y
    # Smoke-test: the binary should be on PATH and print a version string.
    ah --version
    echo "Verification passed: .deb package installs and ah runs successfully."
  '
