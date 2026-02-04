#!/usr/bin/env bash
# Copyright 2025 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# Verify that an .rpm package installs correctly in a Fedora container.
#
# This script launches a disposable Docker container running Fedora 40,
# installs the given .rpm file, and checks that the `ah` binary is
# executable and reports a version string.
#
# Usage:
#   ./scripts/verify-rpm-install.sh <path-to-rpm>
#
# Prerequisites:
#   - Docker (or a compatible container runtime) must be available.
#   - The .rpm file must have been produced by `just bundle-rpm`.

set -euo pipefail

RPM_PATH="${1:?Usage: $0 <path-to-rpm>}"

if [[ ! -f "${RPM_PATH}" ]]; then
  echo "Error: file not found: ${RPM_PATH}" >&2
  exit 1
fi

# Resolve to absolute path so the Docker bind-mount works regardless of cwd.
RPM_ABS="$(cd "$(dirname "${RPM_PATH}")" && pwd)/$(basename "${RPM_PATH}")"

echo "Verifying .rpm installation in Fedora 40 container..."
docker run --rm \
  -v "${RPM_ABS}:/pkg/agent-harbor.rpm:ro" \
  fedora:40 \
  bash -c '
    set -euo pipefail
    rpm -i /pkg/agent-harbor.rpm
    # Smoke-test: the binary should be on PATH and print a version string.
    ah --version
    echo "Verification passed: .rpm package installs and ah runs successfully."
  '
