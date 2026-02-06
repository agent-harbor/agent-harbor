#!/usr/bin/env bash
# Copyright 2025 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# Bundle Agent Harbor Nix packages into distributable Linux formats.
#
# Supported formats:
#   deb       - Debian/Ubuntu .deb package  (via NixOS/bundlers#toDEB)
#   rpm       - Fedora/RHEL .rpm package    (via NixOS/bundlers#toRPM)
#   appimage  - Portable AppImage           (via ralismark/nix-appimage)
#
# Usage:
#   ./scripts/bundle-linux-package.sh <format> [package] [output-link]
#
# Arguments:
#   format      Package format: deb, rpm, or appimage
#   package     Nix package to bundle (default: agent-harbor)
#               Supported packages:
#                 - agent-harbor      Complete suite (meta package)
#                 - agent-harbor-fs   FUSE filesystem host only
#                 - agent-harbor-cli  CLI tools only (ah, daemon)
#   output-link Output symlink name (default: result-<format>[-<package>])
#
# Examples:
#   # Bundle the complete agent-harbor package
#   ./scripts/bundle-linux-package.sh deb
#
#   # Bundle individual split packages
#   ./scripts/bundle-linux-package.sh deb agent-harbor-fs
#   ./scripts/bundle-linux-package.sh deb agent-harbor-cli
#   ./scripts/bundle-linux-package.sh rpm agent-harbor-fs
#
#   # Bundle all split packages at once
#   ./scripts/bundle-linux-package.sh deb all
#
# M13: Linux Package Split
# -------------------------
# As part of M13, the agent-harbor package is split into modular components:
#   - agent-harbor-fs:  FUSE host binary (agentfs-fuse), depends on fuse3
#   - agent-harbor-cli: ah, ah-fs-snapshots-daemon, depends on agent-harbor-fs
#   - agent-harbor:     Meta package depending on agent-harbor-cli
#
# Note: Bundler functions are re-exported in the local flake (nix/packages.nix)
# so that `nix bundle --bundler .#<name>` uses the versions pinned in flake.lock.
# These bundlers only produce Linux artifacts; the script exits with an error
# on non-Linux hosts.
#
# Package Dependencies
# --------------------
# The Nix packages define runtime dependencies via passthru.runtimeDependencies
# (e.g., agent-harbor-fs depends on fuse3). However, the NixOS/bundlers create
# self-contained packages that bundle all dependencies from the Nix store rather
# than declaring system package dependencies in the .deb/.rpm control files.
#
# This means:
#   - The generated packages are fully self-contained and portable
#   - No system fuse3 package is required (libfuse3 is bundled)
#   - The passthru.runtimeDependencies attribute is preserved for introspection
#     but not automatically translated to .deb Depends: or .rpm Requires:
#
# For users who prefer using system fuse3, they can install it alongside:
#   apt install fuse3  # For .deb systems
#   dnf install fuse3  # For .rpm systems
#
# The bundled package will work regardless of system fuse3 presence.
#
# Portable Binary Alternatives (M15)
# -----------------------------------
# For lightweight distribution without the Nix store overhead, portable binaries
# are available that use patchelf to redirect to system libraries:
#
#   agentfs-fuse-portable - FUSE host with minimal deps (glibc, libgcc_s only)
#   ah-portable           - CLI with bundled libseccomp (planned)
#
# Build portable binaries with:
#   just build-portable-agentfs-fuse
#   just verify-portable-agentfs-fuse
#
# See docs/Linux-Binary-Portability.md for technical details on the portable
# binary approach and trade-offs vs. the bundled Nix store packages.

set -euo pipefail

FORMAT="${1:?Usage: $0 <deb|rpm|appimage> [package] [output-link]}"
PACKAGE="${2:-agent-harbor}"
OUTPUT_LINK="${3:-}"

# Validate package name
VALID_PACKAGES="agent-harbor agent-harbor-fs agent-harbor-cli all"
if [[ ! " ${VALID_PACKAGES} " =~ " ${PACKAGE} " ]]; then
  echo "Error: unknown package '${PACKAGE}'." >&2
  echo "Valid packages: ${VALID_PACKAGES}" >&2
  exit 1
fi

if [[ "$(uname -s)" != "Linux" ]]; then
  echo "Error: .${FORMAT} bundling is only supported on Linux." >&2
  exit 1
fi

# Helper function to bundle a single package
bundle_package() {
  local format="$1"
  local pkg="$2"
  local output="${3:-result-${format}-${pkg}}"

  echo "Building .${format} package for ${pkg}..."

  case "${format}" in
  deb)
    nix bundle --bundler .#toDEB ".#${pkg}" -o "${output}"
    ;;
  rpm)
    nix bundle --bundler .#toRPM ".#${pkg}" -o "${output}"
    ;;
  appimage)
    nix bundle --bundler .#toAppImageNS ".#${pkg}" -o "${output}"
    ;;
  esac

  echo "Done. Package created at: ${output}"
}

# Handle "all" to bundle all split packages
if [[ "${PACKAGE}" == "all" ]]; then
  echo "Building all split packages in ${FORMAT} format..."
  echo ""

  for pkg in agent-harbor-fs agent-harbor-cli agent-harbor; do
    bundle_package "${FORMAT}" "${pkg}"
    echo ""
  done

  echo "All packages built successfully."
  exit 0
fi

# Set default output link if not provided
if [[ -z "${OUTPUT_LINK}" ]]; then
  if [[ "${PACKAGE}" == "agent-harbor" ]]; then
    OUTPUT_LINK="result-${FORMAT}"
  else
    OUTPUT_LINK="result-${FORMAT}-${PACKAGE}"
  fi
fi

case "${FORMAT}" in
deb)
  bundle_package deb "${PACKAGE}" "${OUTPUT_LINK}"
  ;;
rpm)
  bundle_package rpm "${PACKAGE}" "${OUTPUT_LINK}"
  ;;
appimage)
  bundle_package appimage "${PACKAGE}" "${OUTPUT_LINK}"
  ;;
*)
  echo "Error: unknown format '${FORMAT}'. Supported: deb, rpm, appimage" >&2
  exit 1
  ;;
esac
