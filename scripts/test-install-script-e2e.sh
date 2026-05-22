#!/usr/bin/env bash
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

set -euo pipefail

if [[ $# -lt 1 ]]; then
  echo "Usage: $0 <distro>" >&2
  exit 64
fi
distro="$1"

echo "=== Building test repositories ==="
./scripts/build-test-repos.sh -i dist -o dist/test-repos
echo ""
echo "=== Starting test repository server ==="
./scripts/serve-test-repos.sh -d dist/test-repos -p 8080 --background
sleep 2
echo ""
echo "=== Testing install.sh on ${distro} ==="
./scripts/verify-install-script-e2e.sh --repo-url http://host.docker.internal:8080 "${distro}" || {
  ./scripts/serve-test-repos.sh --stop
  exit 1
}
echo ""
echo "=== Stopping test repository server ==="
./scripts/serve-test-repos.sh --stop
