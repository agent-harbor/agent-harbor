#!/usr/bin/env bash
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

set -euo pipefail

if [[ $# -lt 1 ]]; then
  echo "Usage: $0 <version>" >&2
  exit 64
fi
version="$1"

if [[ ! -f result-docker-admin-api ]]; then
  echo "Error: result-docker-admin-api not found. Run 'just build-docker-admin-api' first." >&2
  exit 1
fi
docker load <result-docker-admin-api
docker tag ghcr.io/blocksense-network/ah-admin-api:latest "ghcr.io/blocksense-network/ah-admin-api:${version}"
docker push "ghcr.io/blocksense-network/ah-admin-api:${version}"
docker push "ghcr.io/blocksense-network/ah-admin-api:latest"
echo "Pushed ghcr.io/blocksense-network/ah-admin-api:${version} and :latest"
