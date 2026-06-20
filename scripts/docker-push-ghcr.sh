#!/usr/bin/env bash
# Copyright 2025 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# Log in to GHCR and push the arch-suffixed image to the source org's GHCR.
# Secrets are passed in via the environment by the CI step:
#   GHCR_TOKEN  registry password/token
#   GHCR_ACTOR  registry username
#
# Usage: docker-push-ghcr.sh <version> <owner> [arch]
set -euo pipefail

VERSION="${1:?usage: docker-push-ghcr.sh <version> <owner> [arch]}"
OWNER="${2:?usage: docker-push-ghcr.sh <version> <owner> [arch]}"
ARCH="${3:-amd64}"

echo "${GHCR_TOKEN:?GHCR_TOKEN must be set}" | docker login ghcr.io -u "${GHCR_ACTOR:?GHCR_ACTOR must be set}" --password-stdin
docker push "ghcr.io/${OWNER}/agent-harbor:${VERSION}-${ARCH}"
