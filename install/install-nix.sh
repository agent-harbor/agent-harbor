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
      warn "Could not fetch store path, will use flake installation"
    fi
  fi

  # Install
  if [[ -n "$store_path" ]]; then
    if ! install_from_store_path "$store_path"; then
      warn "Store path installation failed, trying flake..."
      if ! install_from_flake "$VERSION"; then
        error "Flake installation also failed"
        return 1
      fi
    fi
  else
    if ! install_from_flake "$VERSION"; then
      error "Flake installation failed"
      return 1
    fi
  fi

  # Ensure PATH includes Nix profile directories (for ah binary)
  ensure_nix_profile_in_path

  # Verify
  if command -v ah >/dev/null 2>&1; then
    info "Agent Harbor CLI installed successfully!"
    ah --version
  else
    error "Installation verification failed - 'ah' not in PATH"
    return 1
  fi

  info ""
  info "Installation complete! 🎉"
  info "Run 'ah --help' to get started"
}

# Standalone entry point (when script is executed directly)
main() {
  run_nix_install_internal
}

# Run if executed directly (not sourced)
if [[ "${BASH_SOURCE[0]}" == "${0}" ]]; then
  main "$@"
fi
