#!/usr/bin/env bash
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

# Build a channel-bearing flake output for AH_BUILD_CHANNEL's channel.
#
# Nix builds do not see AH_BUILD_CHANNEL (specs/Local-State-Channels.md
# § Build channels): `.#<attribute>` is always a dev build, and the release
# build is the separate `.#<attribute>-release` output (nix/packages.nix
# withReleaseChannel). A recipe that builds a published binary therefore
# names the dev attribute and lets this script append the channel's suffix
# (scripts/lib/build-channel.sh, shared with
# scripts/build-lightweight-packages.sh), so a release job that sets
# AH_BUILD_CHANNEL=release gets the release output and a developer gets the
# dev one. Before this, the portable and musl tarballs' `ah` was a dev build
# (issues/2026-11-13-the-published-linux-portable-ah-reports-version-dev-and-channel-dev-instead-of-the-release-version-and-channel.org).
#
# Usage:
#   build-channel-output.sh <attribute> <out-link>
#       nix build .#<attribute><suffix> -o <out-link>, with AH_NIX_ARGS (the
#       global Nix options the Justfile's `nix` variable also adds).
#   build-channel-output.sh --print-attribute <attribute>
#       Print the attribute that would be built, and build nothing.
#
# An AH_BUILD_CHANNEL other than unset, `dev` or `release` exits 2 before
# anything is built; so does bad usage.
set -euo pipefail

script_dir="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
# shellcheck source=lib/build-channel.sh
source "${script_dir}/lib/build-channel.sh"

usage() {
  echo "Usage: $0 <attribute> <out-link> | --print-attribute <attribute>" >&2
  exit 2
}

[[ $# -eq 2 && -n "$1" && -n "$2" ]] || usage
suffix="$(ah_build_channel_suffix)" || exit 2

if [[ "$1" == --print-attribute ]]; then
  printf '%s%s\n' "$2" "${suffix}"
  exit 0
fi
[[ "$1" != -* ]] || usage

attribute="$1${suffix}"
out_link="$2"
# AH_NIX_ARGS holds space-separated global options (`--max-jobs 1 --cores 1`
# on the Linux arm64 release jobs; see the Justfile's `nix` variable).
read -r -a nix_args <<<"${AH_NIX_ARGS:-}"
echo "Building .#${attribute} (AH_BUILD_CHANNEL=${AH_BUILD_CHANNEL:-dev}) into ${out_link}"
nix --extra-experimental-features 'nix-command flakes' "${nix_args[@]}" \
  build ".#${attribute}" -o "${out_link}"
