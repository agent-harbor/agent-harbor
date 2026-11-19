#!/usr/bin/env bash
# Copyright 2025 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# Collect the electron-builder Linux packages for a given arch into dist/:
# exactly one AppImage, one .deb and one .rpm of that architecture, or fail
# without copying anything. electron-builder writes to
# electron-app/release/<app-version>/; the app version comes from
# electron-app/package.json (read without needing node on PATH).
#
# electron-builder 26.18.1 names the x64 AppImage `<productName>-<version>.AppImage`,
# with no architecture, and the arm64 one `<productName>-<version>-arm64.AppImage`
# (specs/Agent-Harbor-GUI.md fact A9). The AppImage is selected by
# `scripts/appimage-toolset.py release-images`, the rule the post-build check
# (`just verify-electron-linux-appimage-runtime`) uses, so the collected image
# is the one that check verified. Matching only names that carry an
# architecture lost the x64 AppImage from every release up to v0.6.17
# (issues/2026-11-18-collect-electron-artifacts-misses-the-x64-appimage-so-no-release-carries-it.org;
# tests/collect_electron_artifacts_test.py).
#
# Usage: collect-electron-artifacts.sh <x64|arm64>
set -euo pipefail

ARCH="${1:?usage: collect-electron-artifacts.sh <x64|arm64>}"
SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"

# The .deb and .rpm carry the Debian and RPM architecture names.
case "$ARCH" in
x64)
  deb_glob="*_amd64.deb"
  rpm_glob="*.x86_64.rpm"
  ;;
arm64)
  deb_glob="*_arm64.deb"
  rpm_glob="*.aarch64.rpm"
  ;;
*)
  echo "unknown arch: ${ARCH} (expected x64 or arm64)" >&2
  exit 2
  ;;
esac

VERSION="$(grep -o '"version": *"[^"]*"' electron-app/package.json | head -1 | grep -o '[0-9][0-9.]*')"
echo "Electron app version: ${VERSION}"

# Only this version's directory: electron-app/release/ may hold other versions'
# packages, which must never reach this release.
search_dir="electron-app/release/${VERSION}"
if [[ ! -d "$search_dir" ]]; then
  echo "error: ${search_dir} does not exist; build the ${ARCH} packages first" >&2
  exit 1
fi
echo "Searching ${search_dir} for ${ARCH} artifacts"

# Succeeds when exactly one file was found for the format; otherwise fails,
# naming the format and every file found.
only_one() {
  local format="$1"
  shift
  local -a found=("$@")
  if [[ ${#found[@]} -ne 1 ]]; then
    echo "error: expected one ${ARCH} ${format} in ${search_dir}, found ${#found[@]}:" >&2
    if [[ ${#found[@]} -gt 0 ]]; then
      printf '  %s\n' "${found[@]}" >&2
    fi
    return 1
  fi
}

# A command substitution, not a process substitution, so that a failure of the
# selector stops the script (set -e) instead of reading as "no AppImage".
appimage_list="$(python3 "${SCRIPT_DIR}/appimage-toolset.py" release-images "$search_dir" --arch "$ARCH")"
appimages=()
if [[ -n "$appimage_list" ]]; then
  mapfile -t appimages <<<"$appimage_list"
fi
mapfile -t debs < <(find "$search_dir" -maxdepth 1 -type f -name "$deb_glob" | sort)
mapfile -t rpms < <(find "$search_dir" -maxdepth 1 -type f -name "$rpm_glob" | sort)

# Every format is checked before anything is copied, so a failed collection
# leaves no partial set in dist/ for a later upload step to publish.
status=0
only_one AppImage "${appimages[@]}" || status=1
only_one .deb "${debs[@]}" || status=1
only_one .rpm "${rpms[@]}" || status=1
if [[ $status -ne 0 ]]; then
  exit 1
fi

mkdir -p dist
cp -- "${appimages[0]}" "${debs[0]}" "${rpms[0]}" dist/

echo "Collected ${ARCH} artifacts:"
ls -la dist/
