#!/usr/bin/env bash
# Copyright 2025 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# Bundle the agent-harbor Nix package into a distributable Linux format.
#
# Supported formats:
#   deb       - Debian/Ubuntu .deb package  (via NixOS/bundlers#toDEB)
#   rpm       - Fedora/RHEL .rpm package    (via NixOS/bundlers#toRPM)
#   appimage  - Portable AppImage           (via ralismark/nix-appimage)
#
# Usage:
#   ./scripts/bundle-linux-package.sh <format> [output-link]
#
# The output-link defaults to "result-<format>".
#
# Bundler functions are re-exported in the local flake (nix/packages.nix)
# so that `nix bundle --bundler .#<name>` uses the versions pinned in
# flake.lock.  These bundlers only produce Linux artifacts; the script
# exits with an error on non-Linux hosts to give a clear diagnostic
# rather than a cryptic Nix evaluation failure.

set -euo pipefail

FORMAT="${1:?Usage: $0 <deb|rpm|appimage> [output-link]}"
OUTPUT_LINK="${2:-result-${FORMAT}}"

if [[ "$(uname -s)" != "Linux" ]]; then
  echo "Error: .${FORMAT} bundling is only supported on Linux." >&2
  exit 1
fi

case "${FORMAT}" in
deb)
  echo "Building .deb package..."
  # toDEB is re-exported from NixOS/bundlers via nix/packages.nix bundlers output.
  nix bundle --bundler .#toDEB .#agent-harbor -o "${OUTPUT_LINK}"
  echo "Done. .deb package created at: ${OUTPUT_LINK}"
  ;;
rpm)
  echo "Building .rpm package..."
  # toRPM is re-exported from NixOS/bundlers via nix/packages.nix bundlers output.
  nix bundle --bundler .#toRPM .#agent-harbor -o "${OUTPUT_LINK}"
  echo "Done. .rpm package created at: ${OUTPUT_LINK}"
  ;;
appimage)
  echo "Building AppImage..."
  # toAppImageNS is re-exported from ralismark/nix-appimage (User Namespace based).
  nix bundle --bundler .#toAppImageNS .#agent-harbor -o "${OUTPUT_LINK}"
  echo "Done. AppImage created at: ${OUTPUT_LINK}"
  ;;
*)
  echo "Error: unknown format '${FORMAT}'. Supported: deb, rpm, appimage" >&2
  exit 1
  ;;
esac
