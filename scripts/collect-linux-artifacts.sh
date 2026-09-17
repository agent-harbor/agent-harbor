#!/usr/bin/env bash
# Copyright 2025 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# Collect the Nix-bundler Linux packages (symlinks into the store) into dist/ by
# dereferencing them. The lightweight nfpm packages are already written to dist/
# by the bundle-* targets; this gathers the `-nix` variants + AppImage. Expects
# the result-* symlinks to exist in the CWD (run after the bundle-*-nix targets).
set -euo pipefail

mkdir -p dist

# Split packages (Nix bundler)
cp -L result-deb-agent-harbor-fs-nix/* dist/ 2>/dev/null || true
cp -L result-rpm-agent-harbor-fs-nix/* dist/ 2>/dev/null || true
# Combined packages (Nix bundler)
cp -L result-deb-nix/* dist/ 2>/dev/null || true
cp -L result-rpm-nix/* dist/ 2>/dev/null || true
# AppImage (Nix bundler only — no lightweight variant)
for appimage_src in result-appimage-nix result-appimage; do
  if [[ -d "${appimage_src}" ]]; then
    cp -L "${appimage_src}"/* dist/ 2>/dev/null || true
  elif [[ -e "${appimage_src}" ]]; then
    base=$(basename "$(readlink -f "${appimage_src}" 2>/dev/null || echo "${appimage_src}")")
    case "${base}" in
      *.AppImage|*.appimage) cp -L "${appimage_src}" "dist/${base}" 2>/dev/null || true ;;
      *) cp -L "${appimage_src}" dist/agent-harbor.AppImage 2>/dev/null || true ;;
    esac
  fi
done

echo "dist/ contents:"
ls -la dist/
