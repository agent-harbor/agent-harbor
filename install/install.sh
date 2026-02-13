#!/usr/bin/env bash
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# Agent Harbor Installation Script
# Intelligent dispatcher that chooses between Nix and native package installation
#
# Usage:
#   curl -fsSL https://install.agent-harbor.com/install.sh | bash
#   curl -fsSL https://install.agent-harbor.com/install.sh | bash -s -- --nix
#   curl -fsSL https://install.agent-harbor.com/install.sh | bash -s -- --native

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
PACKAGE_VARIANT="${PACKAGE_VARIANT:-agent-harbor}"

# Installation mode: "auto" (default), "nix", or "native"
INSTALL_MODE="${INSTALL_MODE:-auto}"

# ============================================================================
# Banner
# ============================================================================

print_banner() {
  printf "%b" "${BOLD}"
  printf "    _                    _     _   _            _               \n"
  printf "   / \\   __ _  ___ _ __ | |_  | | | | __ _ _ __| |__   ___  _ __ \n"
  printf "  / _ \\ / _\` |/ _ \\ '_ \\| __| | |_| |/ _\` | '__| '_ \\ / _ \\| '__|\n"
  printf " / ___ \\ (_| |  __/ | | | |_  |  _  | (_| | |  | |_) | (_) | |   \n"
  printf "/_/   \\_\\__, |\\___|_| |_|\\__| |_| |_|\\__,_|_|  |_.__/ \\___/|_|   \n"
  printf "        |___/                                                    \n"
  printf "%b" "${NC}"
  printf "\n"
  printf "Agent Harbor Installation Script\n"
  printf "https://agent-harbor.com\n"
  printf "\n"
}

# ============================================================================
# Command line argument parsing
# ============================================================================

usage() {
  cat <<EOF
Agent Harbor Installation Script

Usage:
  curl -fsSL https://install.agent-harbor.com/install.sh | bash
  curl -fsSL https://install.agent-harbor.com/install.sh | bash -s -- [OPTIONS]

Options:
  --nix               Force Nix-based installation (uses Cachix binary cache)
  --native            Force native package manager installation (APT/YUM/DNF/APK)
  --auto              Auto-detect best method (default: try Nix first, fallback to native)
  --variant NAME      Package variant to install (agent-harbor, agent-harbor-cli, agent-harbor-fs)
  --version VERSION   Specific version to install (default: latest)
  --yes, -y           Skip confirmation prompts (same as --no-confirm)
  --no-confirm        Skip confirmation prompts (for automation)
  --verbose, -v       Enable verbose debug output
  -h, --help          Show this help message

Environment Variables:
  INSTALL_MODE        Installation mode: auto, nix, or native
  VERSION             Version to install (default: latest)
  PACKAGE_VARIANT     Package variant (default: agent-harbor)
  NO_CONFIRM          Skip confirmation prompts: true or false (default: false)
  VERBOSE             Enable verbose debug output: true or false (default: false)
  NO_COLOR            Disable colored output

Examples:
  # Auto-detect (default)
  curl -fsSL https://install.agent-harbor.com/install.sh | bash

  # Force Nix install
  curl -fsSL https://install.agent-harbor.com/install.sh | bash -s -- --nix

  # Install CLI tools only via native packages
  curl -fsSL https://install.agent-harbor.com/install.sh | bash -s -- --native --variant agent-harbor-cli

  # Install specific version
  curl -fsSL https://install.agent-harbor.com/install.sh | bash -s -- --version v1.2.3

  # Skip confirmations (for CI/automation)
  curl -fsSL https://install.agent-harbor.com/install.sh | bash -s -- --no-confirm

EOF
}

parse_args() {
  while [[ $# -gt 0 ]]; do
    case "$1" in
    --nix)
      INSTALL_MODE="nix"
      shift
      ;;
    --native)
      INSTALL_MODE="native"
      shift
      ;;
    --auto)
      INSTALL_MODE="auto"
      shift
      ;;
    --variant)
      if [[ -n "${2:-}" ]]; then
        PACKAGE_VARIANT="$2"
        shift 2
      else
        die "--variant requires an argument"
      fi
      ;;
    --version)
      if [[ -n "${2:-}" ]]; then
        VERSION="$2"
        shift 2
      else
        die "--version requires an argument"
      fi
      ;;
    --yes | -y)
      NO_CONFIRM="true"
      shift
      ;;
    --no-confirm)
      NO_CONFIRM="true"
      shift
      ;;
    --verbose | -v)
      VERBOSE="true"
      shift
      ;;
    -h | --help)
      usage
      exit 0
      ;;
    *)
      die "Unknown option: $1"
      ;;
    esac
  done
}

# ============================================================================
# Backend selection logic
# ============================================================================

# Try to install via Nix (fast, from binary cache)
# Returns 0 on success, 1 on failure
try_nix_install() {
  info "Attempting Nix-based installation..."
  debug "Nix install version: $VERSION"

  # Ensure Nix is in PATH first (in case it was installed previously but PATH not set)
  debug "Ensuring Nix profile is in PATH..."
  ensure_nix_profile_in_path

  # Check/install Nix
  if ! check_nix_installed; then
    info "Nix not found, installing Nix package manager..."
    if ! install_nix; then
      warn "Failed to install Nix"
      return 1
    fi
    # Ensure PATH is updated immediately after installation
    ensure_nix_profile_in_path
  else
    debug "Nix already installed"
  fi

  # Try to get store path
  debug "Fetching store paths..."
  local store_path=""
  if ! store_path=$(fetch_store_paths "$VERSION"); then
    warn "Could not fetch store paths from hosted JSON"
    debug "Trying GitHub API fallback..."
    if ! store_path=$(fetch_store_paths_from_github "$VERSION"); then
      warn "Could not fetch store paths from GitHub either"
      return 1
    fi
  fi

  # Install from store path
  debug "Installing from store path: $store_path"
  if ! install_from_store_path "$store_path"; then
    warn "Store path installation failed, trying flake..."
    debug "Attempting flake installation..."
    if ! install_from_flake "$VERSION"; then
      warn "Flake installation also failed"
      return 1
    fi
  fi

  info "Nix installation completed successfully"
  return 0
}

# Try to install via native package manager
# Returns 0 on success, 1 on failure
try_native_install() {
  info "Attempting native package installation..."

  # Check if we have a native install script
  if [[ ! -f "${SCRIPT_DIR}/install-native.sh" ]]; then
    warn "Native install script not found at ${SCRIPT_DIR}/install-native.sh"
    return 1
  fi

  # Run native install
  debug "Running native install script: ${SCRIPT_DIR}/install-native.sh"
  if ! PACKAGE_VARIANT="$PACKAGE_VARIANT" VERBOSE="$VERBOSE" "${SCRIPT_DIR}/install-native.sh"; then
    warn "Native installation script failed"
    return 1
  fi

  info "Native installation completed successfully"
  return 0
}

# Auto-detect best installation method
# Priority:
# 1. Nix already installed? Use it (developer fast path)
# 2. Native packages available? Use them (preferred for regular users)
# 3. No native packages? Install Nix and use binary cache (fallback)
auto_install() {
  info "Auto-detecting best installation method..."

  # 1. Nix already installed? Use it (developer path - they already have it)
  debug "Checking if Nix is already installed..."
  if check_nix_installed; then
    info "Nix detected - using Nix install (fast from binary cache)"
    debug "Running Nix installation backend..."
    if try_nix_install; then
      return 0
    fi
    warn "Nix install failed, trying native packages..."
  else
    debug "Nix not found in PATH"
  fi

  # 2. Try native packages first (preferred for regular users - no Nix needed)
  # In the future, this will be the common path for most users
  info "Attempting native package installation (preferred)..."
  debug "Checking native packages..."
  if [[ "${VERBOSE:-false}" == "true" ]]; then
    if try_native_install; then
      return 0
    fi
  else
    if try_native_install 2>/dev/null; then
      return 0
    fi
  fi
  warn "Native packages not available"

  # 3. Native not available - install Nix and use binary cache
  warn "Installing Nix as fallback..."
  debug "Starting Nix installation (fallback)..."
  if try_nix_install; then
    return 0
  fi

  die "Both native and Nix installation methods failed"
}

# ============================================================================
# Main entry point
# ============================================================================

main() {
  # Parse arguments
  parse_args "$@"

  # Print banner
  print_banner

  # Show configuration
  info "Install mode: $INSTALL_MODE"
  info "Version: $VERSION"
  info "Package variant: $PACKAGE_VARIANT"
  info "Confirm: $([[ "${NO_CONFIRM:-false}" == "true" ]] && echo "no" || echo "yes")"
  info "Verbose: $([[ "${VERBOSE:-false}" == "true" ]] && echo "yes" || echo "no")"

  # Enable shell tracing in verbose mode for maximum debugging
  if [[ "${VERBOSE:-false}" == "true" ]]; then
    debug "Verbose mode enabled - shell tracing active"
    set -x
  fi

  # Dispatch to appropriate backend
  case "$INSTALL_MODE" in
  nix)
    debug "Dispatching to Nix installation backend..."
    if ! try_nix_install; then
      die "Nix installation failed"
    fi
    ;;
  native)
    debug "Dispatching to native installation backend..."
    if ! try_native_install; then
      die "Native installation failed"
    fi
    ;;
  auto)
    debug "Dispatching to auto-detect installation..."
    if ! auto_install; then
      die "Installation failed"
    fi
    ;;
  *)
    die "Unknown install mode: $INSTALL_MODE"
    ;;
  esac

  # Ensure PATH includes Nix profile directories (important for curl|bash)
  ensure_nix_profile_in_path

  # Verify
  if command -v ah >/dev/null 2>&1; then
    info ""
    info "Agent Harbor CLI installed successfully! 🎉"
    ah --version
    info ""
    info "Run 'ah --help' to get started"
  else
    warn "'ah' command not found in PATH after installation"
    warn "You may need to restart your shell or add to PATH manually"
  fi
}

# Execute main with all arguments
main "$@"
