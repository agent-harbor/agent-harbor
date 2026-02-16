#!/usr/bin/env bash
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# Agent Harbor Nix-based installation script
# Installs Agent Harbor CLI using Nix + Cachix binary cache
#
# Usage:
#   ./install-nix.sh [version]
#   VERSION=v1.2.3 ./install-nix.sh

set -euo pipefail

# Get the directory where this script is located
SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"

# Source common utilities
# shellcheck source=lib/common.sh
source "${SCRIPT_DIR}/lib/common.sh"

# ============================================================================
# Configuration
# ============================================================================

VERSION="${VERSION:-latest}"

# ============================================================================
# Internal installation function (can be called directly or used standalone)
# ============================================================================

# Run the Nix installation process. Can be called directly when sourced,
# or via main() when run standalone.
# Returns 0 on success, 1 on failure.
run_nix_install_internal() {
  info "Agent Harbor Nix Installer"
  info "=========================="

  local platform
  platform=$(detect_platform)
  info "Platform: $platform"
  info "Version: $VERSION"

  # Ensure Nix is in PATH first (in case it was installed previously but PATH not set)
  ensure_nix_profile_in_path

  # Check/install Nix
  if ! check_nix_installed; then
    if ! install_nix; then
      error "Failed to install Nix package manager"
      return 1
    fi
    # Ensure PATH is updated immediately after installation
    ensure_nix_profile_in_path
  fi

  # Try to get store path
  local store_path=""
  if ! store_path=$(fetch_store_paths "$VERSION"); then
    warn "Could not fetch from hosted store-paths.json, trying GitHub API..."
    if ! store_path=$(fetch_store_paths_from_github "$VERSION"); then
      error "Could not fetch store path - binary cache unavailable"
      error ""
      error "The installer requires pre-built binaries from the Cachix binary cache."
      error "To build from source instead, clone the repository:"
      error "  git clone https://github.com/blocksense-network/agent-harbor"
      error "  cd agent-harbor && nix build .#ah"
      return 1
    fi
  fi

  # Install from store path
  if [[ -n "$store_path" ]]; then
    if ! install_from_store_path "$store_path"; then
      error "Store path installation failed"
      return 1
    fi
  else
    error "No store path available for installation"
    return 1
  fi

  # Return success - verification is handled by caller (dispatcher or main)
  return 0
}

# Standalone entry point (when script is executed directly)
main() {
  # Check if already installed (skips install if true)
  check_existing_installation || return 0

  if ! run_nix_install_internal; then
    return 1
  fi

  # Ensure PATH is updated before verification
  ensure_nix_profile_in_path
  verify_installation || true # Don't fail if ah not immediately in PATH
  return 0
}

# Run if executed directly (not sourced)
if [[ "${BASH_SOURCE[0]}" == "${0}" ]]; then
  main "$@"
fi
