#!/usr/bin/env bash
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# Agent Harbor Installation Script
# Interactive installer that lets users choose between Nix and native package installation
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

# Installation mode: "nix", "native", or empty (will prompt interactively)
INSTALL_MODE="${INSTALL_MODE:-}"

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
  --nix               Use Nix-based installation (uses Attic binary cache)
  --native            Use native package manager installation (APT/YUM/DNF/APK/Brew)
  --with-agents       Install AI coding agents without prompting (Nix only)
  --without-agents    Skip AI coding agent installation (Nix only)
  --variant NAME      Package variant to install (agent-harbor, agent-harbor-fs)
  --version VERSION   Specific version to install (default: latest)
  --yes, -y           Skip confirmation prompts (same as --no-confirm)
  --no-confirm        Skip confirmation prompts (for automation)
  --verbose, -v       Enable verbose debug output
  -h, --help          Show this help message

Environment Variables:
  INSTALL_MODE        Installation mode: nix or native (if not set, will prompt interactively)
  VERSION             Version to install (default: latest)
  PACKAGE_VARIANT     Package variant (default: agent-harbor)
  NO_CONFIRM          Skip confirmation prompts: true or false (default: false)
  VERBOSE             Enable verbose debug output: true or false (default: false)
  NO_COLOR            Disable colored output

Installation Methods:

  Nix Installation (--nix):
    + Fast installation from pre-built binary cache (seconds, not minutes)
    + Installs ALL AI coding agents automatically (Claude Code, Goose, Gemini, OpenCode, etc.)
    + Installs terminal multiplexers (tmux, zellij, screen) and emulators (kitty, wezterm)
    + Includes Node.js, npm, and all language runtimes agents depend on
    + Works identically on any Linux distribution or macOS
    + Reproducible builds - exact same binaries every time
    + Easy updates and rollback capabilities
    + Isolated in /nix - doesn't interfere with system packages
    - Requires installing Nix package manager (one-time setup, ~1GB storage)
    - Newer ecosystem, may be unfamiliar to some users

  Native Installation (--native):
    + Uses your system's standard package manager (APT, YUM, DNF, etc.)
    + No additional package manager to install
    + Familiar workflow for system administrators
    + Integrates with system update mechanisms
    - CRITICAL: NO AI coding agents available in distro repos (Claude Code, Goose, Gemini,
      OpenCode, Codex, etc. must ALL be installed manually via npm/curl/Homebrew)
    - Manual installation of each agent with their own update mechanisms
    - Must manually install and configure Node.js/npm for most agents
    - Terminal multiplexers usually available (tmux/screen everywhere, zellij most places)
    - Platform-specific setup - different commands per distribution
    - May require root/sudo access for repository configuration
    - Limited to supported distributions

Examples:
  # Interactive mode (will prompt you to choose)
  curl -fsSL https://install.agent-harbor.com/install.sh | bash

  # Nix install
  curl -fsSL https://install.agent-harbor.com/install.sh | bash -s -- --nix

  # Native install (FUSE filesystem only)
  curl -fsSL https://install.agent-harbor.com/install.sh | bash -s -- --native --variant agent-harbor-fs

  # Specific version via Nix
  curl -fsSL https://install.agent-harbor.com/install.sh | bash -s -- --nix --version v1.2.3

  # Skip confirmations (for CI/automation)
  curl -fsSL https://install.agent-harbor.com/install.sh | bash -s -- --nix --no-confirm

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
    --with-agents)
      INSTALL_AGENTS="yes"
      shift
      ;;
    --without-agents)
      INSTALL_AGENTS="no"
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

# prompt_install_method() is defined in lib/common.sh and available here
# via the source at the top of this file.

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

  # Offer to self-heal daemon trust before store-path install.
  maybe_offer_nix_trust_self_heal

  # Get embedded store path for current platform
  debug "Getting embedded store path..."
  local store_path=""
  if ! store_path=$(get_store_path); then
    warn "No store path available for this platform"
    return 1
  fi

  # Install from store path
  debug "Installing from store path: $store_path"
  if ! install_from_store_path "$store_path"; then
    warn "Store path installation failed"
    return 1
  fi
  setup_snapshot_daemon_systemd_unit_for_nix_profile "$store_path"

  # tmux is required for dashboard/session management.
  if ! ensure_tmux_installed; then
    warn "tmux installation failed"
    return 1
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

# ============================================================================
# Main entry point
# ============================================================================

main() {
  # Parse arguments
  parse_args "$@"

  # An Intel Mac has nothing to install: stop before the banner, the prompts
  # and any download (PKG-AREQ4).
  require_apple_silicon_on_macos

  # Print banner
  print_banner

  # Show configuration
  info "Version: $VERSION"
  info "Package variant: $PACKAGE_VARIANT"
  info "Confirm: $([[ "${NO_CONFIRM:-false}" == "true" ]] && echo "no" || echo "yes")"
  info "Verbose: $([[ "${VERBOSE:-false}" == "true" ]] && echo "yes" || echo "no")"

  # Enable shell tracing in verbose mode for maximum debugging
  if [[ "${VERBOSE:-false}" == "true" ]]; then
    debug "Verbose mode enabled - shell tracing active"
    set -x
  fi

  # If install mode not specified, prompt user interactively
  if [[ -z "$INSTALL_MODE" ]]; then
    debug "No install mode specified, prompting user..."
    if ! prompt_install_method; then
      die "Installation method selection failed"
    fi
  fi

  info "Install mode: $INSTALL_MODE"

  # Dispatch to appropriate backend
  case "$INSTALL_MODE" in
  nix)
    debug "Dispatching to Nix installation backend..."
    if ! try_nix_install; then
      die "Nix installation failed"
    fi
    # Offer AI coding agent installation (Nix only)
    prompt_agent_install || true
    ;;
  native)
    debug "Dispatching to native installation backend..."
    if ! try_native_install; then
      die "Native installation failed"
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
