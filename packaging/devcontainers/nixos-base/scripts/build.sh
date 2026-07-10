#!/usr/bin/env bash
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# SC28 — convenience driver for the Family A devcontainer base image.
#
# Workflow:
#
#   1. `nix build` the flake's
#      `packages.<system>.ah-devcontainer-nixos-base` output. This
#      produces a `result` symlink pointing at a tarball.
#   2. `docker load < result` to import it into the local docker daemon.
#   3. Tag the image with the canonical name + an optional override.
#
# Usage:
#
#   ./scripts/build.sh                              # tags :latest
#   ./scripts/build.sh --tag dev                    # tags :latest + :dev
#   ./scripts/build.sh --system x86_64-linux        # cross-arch build
#
# Cross-arch builds from a Darwin host need a remote Linux builder.
# Configure one in /etc/nix/machines or via the SC15 Tart VM.

set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/../../../.." && pwd)"
IMAGE="${IMAGE:-agent-harbor-nixos-devcontainer-base}"
TAG="${TAG:-latest}"
SYSTEM=""
EXTRA_TAG=""

while [[ $# -gt 0 ]]; do
  case "$1" in
  --tag)
    EXTRA_TAG="$2"
    shift 2
    ;;
  --system)
    SYSTEM="$2"
    shift 2
    ;;
  --help | -h)
    sed -n '4,24p' "$0"
    exit 0
    ;;
  *)
    echo "unknown arg: $1" >&2
    exit 1
    ;;
  esac
done

if [[ -z "${SYSTEM}" ]]; then
  SYSTEM="$(nix eval --raw --impure --expr builtins.currentSystem)"
fi

flake_ref="${ROOT}#packages.${SYSTEM}.ah-devcontainer-nixos-base"

echo "[sc28-nixos-base] building ${flake_ref}..."
result="$(mktemp -d)/result"
trap 'rm -rf "$(dirname "${result}")"' EXIT
nix build --accept-flake-config --out-link "${result}" "${flake_ref}"

echo "[sc28-nixos-base] loading into docker..."
load_output="$(docker load <"${result}" 2>&1)"
printf '%s\n' "${load_output}"

# `dockerTools.buildLayeredImage` tags the image as
# `<name>:<tag>`; we re-tag to the canonical name regardless of what
# the flake produced.
src="$(printf '%s\n' "${load_output}" | sed -n 's/^Loaded image: //p' | tail -n 1)"
if [[ -z "${src}" ]]; then
  src="$(printf '%s\n' "${load_output}" | sed -n 's/^Loaded image ID: //p' | tail -n 1)"
fi
if [[ -z "${src}" ]]; then
  echo "failed to determine loaded docker image from docker load output" >&2
  exit 1
fi
if [[ -n "${src}" && "${src}" != "${IMAGE}:${TAG}" ]]; then
  docker tag "${src}" "${IMAGE}:${TAG}"
fi

if [[ -n "${EXTRA_TAG}" ]]; then
  docker tag "${IMAGE}:${TAG}" "${IMAGE}:${EXTRA_TAG}"
  echo "[sc28-nixos-base] tagged ${IMAGE}:${EXTRA_TAG}"
fi

echo "[sc28-nixos-base] image ready: ${IMAGE}:${TAG}"
docker images "${IMAGE}"
