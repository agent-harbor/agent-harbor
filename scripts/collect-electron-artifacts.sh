#!/usr/bin/env bash
# Copyright 2025 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# Collect the electron-builder Linux packages for a given arch into dist/.
# electron-builder writes to electron-app/release/<app-version>/; the app version
# comes from electron-app/package.json (read without needing node on PATH).
#
# Usage: collect-electron-artifacts.sh <x64|arm64>
set -euo pipefail

ARCH="${1:?usage: collect-electron-artifacts.sh <x64|arm64>}"

mkdir -p dist
VERSION="$(grep -o '"version": *"[^"]*"' electron-app/package.json | head -1 | grep -o '[0-9][0-9.]*')"
echo "Electron app version: ${VERSION}"

case "$ARCH" in
  x64)
    patterns=(-name "*amd64*.deb" -o -name "*x86_64*.rpm" -o -name "*x86_64*.AppImage" -o -name "*x64*.AppImage")
    ;;
  arm64)
    patterns=(-name "*arm64*.deb" -o -name "*aarch64*.rpm")
    ;;
  *)
    echo "unknown arch: ${ARCH} (expected x64 or arm64)" >&2
    exit 2
    ;;
esac

search_dir="electron-app/release/${VERSION}"
[[ -d "$search_dir" ]] || search_dir="electron-app/release"
echo "Searching ${search_dir} for ${ARCH} artifacts"
find "$search_dir" -type f \( "${patterns[@]}" \) -exec cp {} dist/ \;

echo "Collected ${ARCH} artifacts:"
ls -la dist/
