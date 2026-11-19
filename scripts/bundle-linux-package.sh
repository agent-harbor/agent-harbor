#!/usr/bin/env bash
# Copyright 2025 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# Bundle the agent-harbor-fs Nix package into a self-contained .deb or .rpm.
#
# The release bundles only agent-harbor-fs with the Nix bundler (about 23 MB).
# Up to v0.6.17 it also bundled the whole agent-harbor package as a .deb, an
# .rpm and an AppImage (2.2 to 3.26 GB). All three were over GitHub's 2 GiB
# per-asset limit and no channel carried them, so the operator decided on
# 2026-11-18 to stop building them (specs/Packaging.md, "1. Nix Bundler
# Packages"; BPP-M2n). On Linux the full suite is the lightweight nfpm
# agent-harbor package (`just bundle-deb`, `just bundle-rpm`).
#
# M18: Package Naming
# -------------------
# The bundler names its output after the package and a placeholder version 1.0
# (agent-harbor-fs_1.0_amd64.deb). scripts/collect-linux-artifacts.sh renames it
# to carry `-nix` (agent-harbor-fs-nix_1.0_amd64.deb), so it never collides with
# the lightweight nfpm package (agent-harbor-fs_<version>-1_amd64.deb).
#
# Usage:
#   ./scripts/bundle-linux-package.sh <deb|rpm> agent-harbor-fs [output-link]
#
# Arguments:
#   format      deb (via NixOS/bundlers#toDEB) or rpm (via NixOS/bundlers#toRPM)
#   package     agent-harbor-fs (required; the only package the release bundles)
#   output-link Output symlink name (default: result-<format>-agent-harbor-fs-nix,
#               which scripts/collect-linux-artifacts.sh reads)
#
# Both arguments are checked before anything else runs, so a refused request
# never starts a Nix evaluation (tests/nix_bundler_release_outputs_test.py).
#
# Note: Bundler functions are re-exported in the local flake (flake.nix
# `flake.bundlers`) so that `nix bundle --bundler .#<name>` uses the versions
# pinned in flake.lock. These bundlers only produce Linux artifacts; the script
# exits with an error on non-Linux hosts.
#
# Package Dependencies
# --------------------
# The Nix package declares fuse3 via passthru.runtimeDependencies. NixOS/bundlers
# creates a self-contained package that bundles every dependency from the Nix
# store instead of declaring system package dependencies, so no system fuse3
# package is required (libfuse3 is bundled), and the package works whether or
# not the system has one.

set -euo pipefail

readonly DECISION='(operator decision 2026-11-18, specs/Packaging.md "1. Nix Bundler Packages")'

FORMAT="${1:-}"
PACKAGE="${2:-}"
OUTPUT_LINK="${3:-}"

if [[ "${PACKAGE}" != "agent-harbor-fs" ]]; then
  echo "error: the release bundles only agent-harbor-fs with the Nix bundler ${DECISION}" >&2
  echo "usage: $0 <deb|rpm> agent-harbor-fs [output-link]" >&2
  exit 1
fi

case "${FORMAT}" in
deb) BUNDLER="toDEB" ;;
rpm) BUNDLER="toRPM" ;;
*)
  echo "error: unsupported format '${FORMAT}'. The release bundles agent-harbor-fs only as deb or rpm ${DECISION}" >&2
  exit 1
  ;;
esac

if [[ "$(uname -s)" != "Linux" ]]; then
  echo "Error: .${FORMAT} bundling is only supported on Linux." >&2
  exit 1
fi

OUTPUT_LINK="${OUTPUT_LINK:-result-${FORMAT}-${PACKAGE}-nix}"

echo "Building Nix bundler .${FORMAT} package for ${PACKAGE} (self-contained, about 23 MB)..."
nix bundle --bundler ".#${BUNDLER}" ".#${PACKAGE}" -o "${OUTPUT_LINK}"
echo "Done. Package created at: ${OUTPUT_LINK}"
