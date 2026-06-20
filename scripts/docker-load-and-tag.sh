#!/usr/bin/env bash
# Copyright 2025 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# Load the Nix-built Docker image (result-docker) and tag it with an
# architecture-suffixed version tag for multi-arch manifest assembly.
#
# Usage: docker-load-and-tag.sh <version> <owner> [arch]
#   version  Release version (no leading "v")
#   owner    GHCR owner/org (e.g. agent-harbor)
#   arch     Image arch suffix (default: amd64)
set -euo pipefail

VERSION="${1:?usage: docker-load-and-tag.sh <version> <owner> [arch]}"
OWNER="${2:?usage: docker-load-and-tag.sh <version> <owner> [arch]}"
ARCH="${3:-amd64}"

docker load < result-docker
docker tag ghcr.io/agent-harbor/agent-harbor:latest \
  "ghcr.io/${OWNER}/agent-harbor:${VERSION}-${ARCH}"
echo "Tagged ghcr.io/${OWNER}/agent-harbor:${VERSION}-${ARCH}"
