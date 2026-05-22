#!/usr/bin/env bash
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

set -euo pipefail
version=$(./scripts/bump-version.sh --show)
tag="v${version}"
echo "Creating tag: ${tag}"
if git rev-parse "${tag}" >/dev/null 2>&1; then
  echo "Error: Tag ${tag} already exists"
  exit 1
fi
git tag -a "${tag}" -m "Release ${tag}"
echo ""
echo "Tag created: ${tag}"
echo ""
echo "To trigger release workflow, push the tag:"
echo "  git push origin ${tag}"
