#!/usr/bin/env bash
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

set -euo pipefail

if [[ $# -lt 1 ]]; then
  echo "Usage: $0 <version>" >&2
  exit 64
fi
version="$1"

if [[ ! -f result-docker ]]; then
  echo "Error: result-docker not found. Run 'just build-docker' first." >&2
  exit 1
fi
docker load <result-docker
docker tag ghcr.io/agent-harbor/agent-harbor:latest "ghcr.io/blocksense-network/agent-harbor:${version}"
docker tag ghcr.io/agent-harbor/agent-harbor:latest "ghcr.io/blocksense-network/agent-harbor:latest"
docker push "ghcr.io/blocksense-network/agent-harbor:${version}"
docker push "ghcr.io/blocksense-network/agent-harbor:latest"
echo "Pushed ghcr.io/blocksense-network/agent-harbor:${version} and :latest"
