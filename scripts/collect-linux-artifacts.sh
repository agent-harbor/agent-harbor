#!/usr/bin/env bash
# Copyright 2025 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# Collect the Nix-bundler Linux packages (symlinks into the store) into dist/ by
# dereferencing them. The lightweight nfpm packages are already written to dist/
# by the bundle-* targets; this gathers the `-nix` variants + AppImage. Expects
# the result-* symlinks to exist in the CWD (run after the bundle-*-nix targets).
#
# Naming (specs/Packaging.md, "Public Release Channels", channels 4 and 5):
# NixOS/bundlers names its output after the package and a placeholder version,
# `agent-harbor_1.0_amd64.deb` and `agent-harbor-1.0-1.x86_64.rpm`. Those names
# collide with the lightweight packages (`agent-harbor_<release>-1_amd64.deb`),
# and because the placeholder `1.0` sorts above every 0.x release, the v0.6.17
# APT and YUM repositories published the multi-gigabyte closure bundle as the
# newest `agent-harbor` and `agent-harbor-fs`. So every bundler output is
# renamed here to carry `-nix` after the package name, as
# scripts/bundle-linux-package.sh documents:
#   agent-harbor_1.0_amd64.deb       -> agent-harbor-nix_1.0_amd64.deb
#   agent-harbor-fs-1.0-1.x86_64.rpm -> agent-harbor-fs-nix-1.0-1.x86_64.rpm
# The release workflow keeps `*-nix[_-]*` out of the package-repository
# artifact, and scripts/check-repo-package-versions.sh refuses anything in a
# repository input that is not the release version.
set -euo pipefail

mkdir -p dist

# nix_bundler_name FILE: print the `-nix` name for a bundler output file name
# (return 1 for a deb or rpm whose name has an unknown shape, so a bundler
# naming change fails the release instead of letting a package through
# without its -nix name).
nix_bundler_name() {
  local base="$1"
  case "${base}" in
  *-nix_* | *-nix-*)
    # Already carries the marker (idempotent re-run).
    printf '%s' "${base}"
    ;;
  *.deb)
    # <name>_<version>_<arch>.deb; the package name never contains `_`.
    if [[ "${base}" =~ ^([^_]+)_(.+_[^_]+\.deb)$ ]]; then
      printf '%s-nix_%s' "${BASH_REMATCH[1]}" "${BASH_REMATCH[2]}"
    else
      return 1
    fi
    ;;
  *.rpm)
    # <name>-<version>-<release>.<arch>.rpm; the version starts with a digit.
    if [[ "${base}" =~ ^(.+)-([0-9][^-]*-[^-]+\.[^.-]+\.rpm)$ ]]; then
      printf '%s-nix-%s' "${BASH_REMATCH[1]}" "${BASH_REMATCH[2]}"
    else
      return 1
    fi
    ;;
  *)
    printf '%s' "${base}"
    ;;
  esac
}

# collect_bundler_dir DIR: copy every file of a bundler result directory into
# dist/ under its `-nix` name. A missing directory is not an error: the split
# and combined bundles are built by separate steps.
collect_bundler_dir() {
  local dir="$1" src base dest
  [[ -d "${dir}" ]] || return 0
  for src in "${dir}"/*; do
    [[ -e "${src}" ]] || continue
    base="$(basename "${src}")"
    if ! dest="$(nix_bundler_name "${base}")"; then
      echo "error: cannot derive a -nix name for bundler output '${base}' (${dir})" >&2
      return 1
    fi
    cp -L "${src}" "dist/${dest}"
  done
}

# Split packages (Nix bundler)
collect_bundler_dir result-deb-agent-harbor-fs-nix
collect_bundler_dir result-rpm-agent-harbor-fs-nix
# Combined packages (Nix bundler)
collect_bundler_dir result-deb-nix
collect_bundler_dir result-rpm-nix
# AppImage (Nix bundler only — no lightweight variant)
for appimage_src in result-appimage-nix result-appimage; do
  if [[ -d "${appimage_src}" ]]; then
    cp -L "${appimage_src}"/* dist/ 2>/dev/null || true
  elif [[ -e "${appimage_src}" ]]; then
    base=$(basename "$(readlink -f "${appimage_src}" 2>/dev/null || echo "${appimage_src}")")
    case "${base}" in
    *.AppImage | *.appimage) cp -L "${appimage_src}" "dist/${base}" 2>/dev/null || true ;;
    *) cp -L "${appimage_src}" dist/agent-harbor.AppImage 2>/dev/null || true ;;
    esac
  fi
done

echo "dist/ contents:"
ls -la dist/
