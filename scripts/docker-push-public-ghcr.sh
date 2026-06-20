#!/usr/bin/env bash
# Copyright 2025 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# Mirror the arch-suffixed image to the PUBLIC repo's GHCR (and update :latest).
# Secrets are passed in via the environment by the CI step:
#   GHCR_TOKEN  registry password/token (CI Token Provider app token)
#   GHCR_ACTOR  registry username
#
# Usage: docker-push-public-ghcr.sh <version> <public-repo> <owner> [arch]
#   public-repo  e.g. agent-harbor/agent-harbor-public
#   owner        source GHCR owner the local arch tag lives under
set -euo pipefail

VERSION="${1:?usage: docker-push-public-ghcr.sh <version> <public-repo> <owner> [arch]}"
PUBLIC_REPO="${2:?usage: docker-push-public-ghcr.sh <version> <public-repo> <owner> [arch]}"
OWNER="${3:?usage: docker-push-public-ghcr.sh <version> <public-repo> <owner> [arch]}"
ARCH="${4:-amd64}"

echo "${GHCR_TOKEN:?GHCR_TOKEN must be set}" | docker login ghcr.io -u "${GHCR_ACTOR:?GHCR_ACTOR must be set}" --password-stdin
docker tag "ghcr.io/${OWNER}/agent-harbor:${VERSION}-${ARCH}" "ghcr.io/${PUBLIC_REPO}:${VERSION}-${ARCH}"
docker push "ghcr.io/${PUBLIC_REPO}:${VERSION}-${ARCH}"
# Also publish :latest for single-arch (until the multi-arch manifest is enabled).
docker tag "ghcr.io/${PUBLIC_REPO}:${VERSION}-${ARCH}" "ghcr.io/${PUBLIC_REPO}:latest"
docker push "ghcr.io/${PUBLIC_REPO}:latest"
