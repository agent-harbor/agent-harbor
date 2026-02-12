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
run_nix_install_internal() {
  info "Agent Harbor Nix Installer"
  info "=========================="

  local platform
  platform=$(detect_platform)
  info "Platform: $platform"
  info "Version: $VERSION"

  # Check/install Nix
  if ! check_nix_installed; then
    install_nix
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
    install_from_store_path "$store_path"
  else
    install_from_flake "$VERSION"
  fi

  # Ensure PATH includes Nix profile directories
  ensure_nix_profile_in_path

  # Verify
  if command -v ah >/dev/null 2>&1; then
    info "Agent Harbor CLI installed successfully!"
    ah --version
  else
    die "Installation verification failed - 'ah' not in PATH"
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
