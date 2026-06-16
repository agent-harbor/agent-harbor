#!/usr/bin/env bash
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# SC28 — convenience driver for the Family B (Ubuntu) devcontainer
# Layer-2 base image.
#
# Usage:
#
#   ./scripts/build.sh                              # current arch, tag :latest
#   ./scripts/build.sh --platform linux/arm64       # specific arch
#   ./scripts/build.sh --tag dev                    # extra docker tag
#   ./scripts/build.sh --apt-repo-url=local         # offline mode (file:// urls)
#   ./scripts/build.sh --apt-repo-url=https://apt.agent-harbor.com
#   ./scripts/build.sh --push                       # docker buildx --push instead of --load
#
# Offline `--apt-repo-url=local` is shorthand for:
#   INSTALLER_URL=file:///srv/installer/install.sh
#   APT_REPO_URL=file:///srv/local-apt
#   SKIP_GPG_CHECK=true
#
# The host paths must be bind-mounted into the build context; the SC15
# harness wrapper (`tests/sc15-incus/scripts/build-base-images.sh`)
# handles this automatically.

set -euo pipefail

HERE="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
IMAGE="${IMAGE:-agent-harbor-ubuntu-devcontainer-base}"
TAG="${TAG:-latest}"
PLATFORM=""
EXTRA_TAG=""
APT_REPO_URL="${APT_REPO_URL:-https://apt.agent-harbor.com}"
INSTALLER_URL="${INSTALLER_URL:-https://install.agent-harbor.com/install.sh}"
SKIP_GPG_CHECK="${SKIP_GPG_CHECK:-false}"
ACTION="--load"

while [[ $# -gt 0 ]]; do
  case "$1" in
  --platform)
    PLATFORM="$2"
    shift 2
    ;;
  --tag)
    EXTRA_TAG="$2"
    shift 2
    ;;
  --apt-repo-url=local)
    APT_REPO_URL="file:///srv/local-apt"
    INSTALLER_URL="file:///srv/installer/install.sh"
    SKIP_GPG_CHECK="true"
    shift 1
    ;;
  --apt-repo-url=*)
    APT_REPO_URL="${1#*=}"
    shift 1
    ;;
  --installer-url=*)
    INSTALLER_URL="${1#*=}"
    shift 1
    ;;
  --push)
    ACTION="--push"
    shift 1
    ;;
  --help | -h)
    sed -n '4,26p' "$0"
    exit 0
    ;;
  *)
    echo "unknown arg: $1" >&2
    exit 1
    ;;
  esac
done

if [[ -z "${PLATFORM}" ]]; then
  case "$(uname -m)" in
  x86_64 | amd64) PLATFORM="linux/amd64" ;;
  aarch64 | arm64) PLATFORM="linux/arm64" ;;
  *) PLATFORM="linux/amd64" ;;
  esac
fi

echo "[sc28-ubuntu-base] building ${IMAGE}:${TAG} for ${PLATFORM}"
echo "[sc28-ubuntu-base]   INSTALLER_URL=${INSTALLER_URL}"
echo "[sc28-ubuntu-base]   APT_REPO_URL=${APT_REPO_URL}"
echo "[sc28-ubuntu-base]   SKIP_GPG_CHECK=${SKIP_GPG_CHECK}"

docker buildx build \
  --platform "${PLATFORM}" \
  --build-arg "INSTALLER_URL=${INSTALLER_URL}" \
  --build-arg "APT_REPO_URL=${APT_REPO_URL}" \
  --build-arg "SKIP_GPG_CHECK=${SKIP_GPG_CHECK}" \
  -t "${IMAGE}:${TAG}" \
  ${EXTRA_TAG:+-t "${IMAGE}:${EXTRA_TAG}"} \
  "${ACTION}" \
  "${HERE}"

echo "[sc28-ubuntu-base] done."
