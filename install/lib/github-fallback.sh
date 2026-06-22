#!/usr/bin/env bash
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# GitHub flake-based installation fallback.
#
# This file is NOT merged into the bundled install script because the repo
# is currently private. Once the repo is public, this can be sourced to
# provide fallback installation via `github:agent-harbor/agent-harbor`.
#
# Usage (after repo is public):
#   source "$(dirname "$0")/lib/github-fallback.sh"
#   install_agents_from_github  # or install_ah_from_github

# Requires: common.sh to be sourced first (for ATTIC_SUBSTITUTER, ATTIC_TRUSTED_PUBLIC_KEY, etc.)

# Install the main ah CLI from the github flake.
# Returns 0 on success, 1 on failure.
install_ah_from_github() {
  info "Installing ah CLI from GitHub flake..."

  if nix_profile_install "github:agent-harbor/agent-harbor#ah" \
    --option extra-substituters "$ATTIC_SUBSTITUTER" \
    --option trusted-public-keys "$NIXPKGS_KEY $ATTIC_TRUSTED_PUBLIC_KEY"; then
    info "ah CLI installed successfully from GitHub!"
    return 0
  fi

  warn "Failed to install ah CLI from GitHub flake"
  return 1
}

# Install AI coding agents from the github flake.
# Returns 0 on success, 1 on failure.
install_agents_from_github() {
  info "Installing AI coding agents from GitHub flake..."

  if nix_profile_install "github:agent-harbor/agent-harbor#ah-agents" \
    --option extra-substituters "$ATTIC_SUBSTITUTER" \
    --option trusted-public-keys "$NIXPKGS_KEY $ATTIC_TRUSTED_PUBLIC_KEY"; then
    info "AI coding agents installed successfully from GitHub! 🤖"
    return 0
  fi

  warn "Failed to install AI coding agents from GitHub flake"
  return 1
}
