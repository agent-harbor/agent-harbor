#!/usr/bin/env bash
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# Create the git tag that triggers the
# .github/workflows/build-and-push-ah-base-images.yml workflow.
#
# The workflow listens for tag pushes matching `images/<image>/v<semver>`
# and builds + pushes the corresponding AH base image to
# ghcr.io/agent-harbor/<image>:{v<semver>,latest}.
#
# Usage: create-image-tag.sh <image>
#   reads images/versions.json for the current <image> version, creates
#   tag `images/<image>/v<version>`, prints the push command.
#
# Mirrors scripts/create-version-tag.sh in shape and surface.

set -euo pipefail

image="${1:-}"
if [[ -z "$image" ]]; then
  echo "Usage: $(basename "$0") <image>" >&2
  echo "" >&2
  echo "Tracked images:" >&2
  ./scripts/bump-image-version.sh --list >&2 || true
  exit 2
fi

version="$(./scripts/bump-image-version.sh --show "$image")"
tag="images/${image}/v${version}"

echo "Creating tag: ${tag}"
if git rev-parse "${tag}" >/dev/null 2>&1; then
  echo "Error: Tag ${tag} already exists" >&2
  echo "" >&2
  echo "If you intend to re-build this version, delete the tag first:" >&2
  echo "  git tag -d ${tag}" >&2
  echo "  git push origin :refs/tags/${tag}" >&2
  exit 1
fi

git tag -a "${tag}" -m "Release ${tag}"
echo ""
echo "Tag created: ${tag}"
echo ""
echo "To trigger the build-and-push-ah-base-images workflow, push the tag:"
echo "  git push origin ${tag}"
