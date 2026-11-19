#!/usr/bin/env bash
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# Agent Harbor Nix-based installation script
# Installs Agent Harbor CLI using Nix + Attic binary cache
#
# Usage:
#   ./install-nix.sh [version]
#   VERSION=v1.2.3 ./install-nix.sh

set -euo pipefail

# >>> install-dev-only: the bundler (scripts/bundle-install-script.sh) drops
# this block, because the bundle already holds lib/common.sh.
SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
# shellcheck source=lib/common.sh
source "${SCRIPT_DIR}/lib/common.sh"
# <<< install-dev-only

# ============================================================================
# Configuration
# ============================================================================

# ============================================================================
# Internal installation function (can be called directly or used standalone)
# ============================================================================

# Run the Nix installation process. Can be called directly when sourced,
# or via main() when run standalone.
# Returns 0 on success, 1 on failure.
run_nix_install_internal() {
  local platform
  platform=$(detect_platform)
  info "Platform: $platform"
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

  # Offer to self-heal daemon trust before store-path install.
  maybe_offer_nix_trust_self_heal

  # Get embedded store path for current platform
  local store_path=""
  if ! store_path=$(get_store_path); then
    error "No store path available for this platform"
    error ""
    error "The installer requires pre-built binaries from the Attic binary cache."
    error "To build from source instead, clone the repository:"
    error "  git clone https://github.com/agent-harbor/agent-harbor-public"
    error "  cd agent-harbor && nix build .#ah"
    return 1
  fi

  # Install from store path
  if [[ -n "$store_path" ]]; then
    if ! install_from_store_path "$store_path"; then
      error "Store path installation failed"
      return 1
    fi
    setup_snapshot_daemon_systemd_unit_for_nix_profile "$store_path"
    setup_snapshot_daemon_launchd_for_macos "$store_path"
    # tmux is required for dashboard/session management.
    if ! ensure_tmux_installed; then
      error "tmux installation failed"
      return 1
    fi
  else
    error "No store path available for installation"
    return 1
  fi

  # Return success - verification is handled by caller (dispatcher or main)
  return 0
}

# >>> install-dev-only: the standalone entry point; the bundle's is install.sh's main.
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

if [[ "${BASH_SOURCE[0]}" == "${0}" ]]; then
  main "$@"
fi
# <<< install-dev-only
