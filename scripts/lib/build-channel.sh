# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
# shellcheck shell=bash

# The Nix attribute suffix of AH_BUILD_CHANNEL's channel
# (specs/Local-State-Channels.md § Build channels). Nix builds do not see
# AH_BUILD_CHANNEL: a flake output is a release build only if its derivation
# sets the channel itself, as the `*-release` outputs do
# (nix/packages.nix withReleaseChannel). So a script that builds a
# channel-bearing output from the environment's channel appends this suffix.
#
# Prints "" for `dev` or an unset AH_BUILD_CHANNEL, and "-release" for
# `release`. Any other value is refused with "Unsupported AH_BUILD_CHANNEL:"
# on stderr and status 2, before the caller builds anything.
ah_build_channel_suffix() {
  case "${AH_BUILD_CHANNEL-dev}" in
  dev) printf '' ;;
  release) printf -- '-release' ;;
  *)
    echo "Unsupported AH_BUILD_CHANNEL: ${AH_BUILD_CHANNEL}" >&2
    return 2
    ;;
  esac
}
