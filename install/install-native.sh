#!/usr/bin/env bash
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# Agent Harbor native package installation script
# Installs Agent Harbor using system package managers (APT, YUM, DNF, APK, etc.)
#
# Usage:
#   ./install-native.sh [options]
#   PACKAGE_VARIANT=agent-harbor-cli ./install-native.sh

set -euo pipefail

# Get the directory where this script is located
SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"

# Source common utilities
# shellcheck source=lib/common.sh
source "${SCRIPT_DIR}/lib/common.sh"

# ============================================================================
# Configuration
# ============================================================================

# Repository URLs (can be overridden via environment)
APT_REPO_URL="${APT_REPO_URL:-https://apt.agent-harbor.com}"
YUM_REPO_URL="${YUM_REPO_URL:-https://yum.agent-harbor.com}"
ARCH_REPO_URL="${ARCH_REPO_URL:-https://arch.agent-harbor.com}"
APK_REPO_URL="${APK_REPO_URL:-https://apk.agent-harbor.com}"
HOMEBREW_TAP="${HOMEBREW_TAP:-blocksense-network/tap}"

# Package variant (agent-harbor, agent-harbor-cli, agent-harbor-fs)
PACKAGE_VARIANT="${PACKAGE_VARIANT:-agent-harbor}"

# Testing options
SKIP_GPG_CHECK="${SKIP_GPG_CHECK:-false}"

# ============================================================================
# Package manager detection and installation
# ============================================================================

# Detect the package manager based on OS/distro
detect_package_manager() {
  local distro="$1"

  case "$distro" in
  debian | ubuntu) echo "apt" ;;
  fedora) echo "dnf" ;;
  rhel | centos | rocky | almalinux | amzn) echo "yum" ;;
  alpine) echo "apk" ;;
  arch | manjaro) echo "pacman" ;;
  opensuse) echo "zypper" ;;
  macos) echo "brew" ;;
  *) echo "unknown" ;;
  esac
}

# Install using APT (Debian, Ubuntu)
install_apt() {
  step "Installing via APT"

  local SUDO
  SUDO=$(maybe_sudo)

  # GPG and repository configuration
  if [[ "$SKIP_GPG_CHECK" == "true" ]]; then
    warn "GPG check disabled - for testing only"
    local apt_options="[trusted=yes]"
  else
    info "Adding GPG key..."
    ensure_privileges
    mkdir -p /etc/apt/keyrings
    fetch "${APT_REPO_URL}/gpg-key.asc" | ${SUDO} gpg --dearmor >/etc/apt/keyrings/agent-harbor.gpg
    local apt_options="[signed-by=/etc/apt/keyrings/agent-harbor.gpg]"
  fi

  info "Adding APT repository..."
  echo "deb ${apt_options} ${APT_REPO_URL} stable main" | ${SUDO} tee /etc/apt/sources.list.d/agent-harbor.list >/dev/null

  info "Updating package lists..."
  ${SUDO} apt-get update -qq

  info "Installing ${PACKAGE_VARIANT}..."
  ${SUDO} apt-get install -y "$PACKAGE_VARIANT"
}

# Install using DNF (Fedora)
install_dnf() {
  step "Installing via DNF"

  local SUDO
  SUDO=$(maybe_sudo)

  if [[ "$SKIP_GPG_CHECK" == "true" ]]; then
    warn "GPG check disabled - for testing only"
    local gpg_check="0"
    local repo_gpg_check="0"
  else
    local gpg_check="1"
    local repo_gpg_check="1"
  fi

  info "Adding repository configuration..."
  ${SUDO} tee /etc/yum.repos.d/agent-harbor.repo >/dev/null <<EOF
[agent-harbor]
name=Agent Harbor Repository
baseurl=${YUM_REPO_URL}
enabled=1
gpgcheck=${gpg_check}
repo_gpgcheck=${repo_gpg_check}
gpgkey=${YUM_REPO_URL}/gpg-key.asc
metadata_expire=1h
type=rpm-md
EOF

  if [[ "$SKIP_GPG_CHECK" != "true" ]]; then
    info "Importing GPG key..."
    ${SUDO} rpm --import "${YUM_REPO_URL}/gpg-key.asc"
  fi

  info "Installing ${PACKAGE_VARIANT}..."
  ${SUDO} dnf install -y "$PACKAGE_VARIANT"
}

# Install using YUM (RHEL, CentOS, Amazon Linux)
install_yum() {
  step "Installing via YUM"

  local SUDO
  SUDO=$(maybe_sudo)

  if [[ "$SKIP_GPG_CHECK" == "true" ]]; then
    warn "GPG check disabled - for testing only"
    local gpg_check="0"
  else
    local gpg_check="1"
  fi

  info "Adding repository configuration..."
  ${SUDO} tee /etc/yum.repos.d/agent-harbor.repo >/dev/null <<EOF
[agent-harbor]
name=Agent Harbor Repository
baseurl=${YUM_REPO_URL}
enabled=1
gpgcheck=${gpg_check}
gpgkey=${YUM_REPO_URL}/gpg-key.asc
metadata_expire=1h
EOF

  if [[ "$SKIP_GPG_CHECK" != "true" ]]; then
    info "Importing GPG key..."
    ${SUDO} rpm --import "${YUM_REPO_URL}/gpg-key.asc"
  fi

  info "Installing ${PACKAGE_VARIANT}..."
  ${SUDO} yum install -y "$PACKAGE_VARIANT"
}

# Install using APK (Alpine Linux)
install_apk() {
  step "Installing via APK"

  local SUDO
  SUDO=$(maybe_sudo)

  info "Adding APK repository..."
  echo "${APK_REPO_URL}/@agent-harbor" | ${SUDO} tee -a /etc/apk/repositories >/dev/null

  if [[ "$SKIP_GPG_CHECK" != "true" ]]; then
    info "Adding GPG key..."
    fetch "${APK_REPO_URL}/gpg-key.asc" | ${SUDO} tee /etc/apk/keys/agent-harbor@gpg-key.asc >/dev/null
  fi

  info "Updating package index..."
  ${SUDO} apk update

  info "Installing ${PACKAGE_VARIANT}..."
  ${SUDO} apk add "$PACKAGE_VARIANT"
}

# Install using Pacman (Arch Linux)
install_pacman() {
  step "Installing via Pacman"

  local SUDO
  SUDO=$(maybe_sudo)

  info "Adding repository configuration..."
  # Add to pacman.conf if not already present
  if ! grep -q "^\[agent-harbor\]" /etc/pacman.conf; then
    echo -e "\n[agent-harbor]\nSigLevel = Optional TrustAll\nServer = ${ARCH_REPO_URL}/\$arch/\$repo" | ${SUDO} tee -a /etc/pacman.conf >/dev/null
  fi

  info "Updating package database..."
  ${SUDO} pacman -Sy

  info "Installing ${PACKAGE_VARIANT}..."
  ${SUDO} pacman -S --noconfirm "$PACKAGE_VARIANT"
}

# Install using Zypper (openSUSE)
install_zypper() {
  step "Installing via Zypper"

  local SUDO
  SUDO=$(maybe_sudo)

  info "Adding repository..."
  ${SUDO} zypper addrepo -f "${YUM_REPO_URL}" agent-harbor

  info "Refreshing repositories..."
  ${SUDO} zypper refresh

  info "Installing ${PACKAGE_VARIANT}..."
  ${SUDO} zypper install -y "$PACKAGE_VARIANT"
}

# Install using Homebrew (macOS)
install_brew() {
  step "Installing via Homebrew"

  # Check if brew is installed
  if ! has_cmd brew; then
    die "Homebrew is not installed. Please install it first:\n  /bin/bash -c \"\$(curl -fsSL https://raw.githubusercontent.com/Homebrew/install/HEAD/install.sh)\""
  fi

  info "Tapping ${HOMEBREW_TAP}..."
  brew tap "$HOMEBREW_TAP"

  info "Installing ${PACKAGE_VARIANT}..."
  brew install "$PACKAGE_VARIANT"
}

# ============================================================================
# Main installation dispatcher
# ============================================================================

install_native() {
  local distro
  distro=$(detect_os)

  case "$distro" in
  debian | ubuntu)
    install_apt
    ;;
  fedora)
    install_dnf
    ;;
  rhel | centos | rocky | almalinux | amzn)
    install_yum
    ;;
  alpine)
    install_apk
    ;;
  arch | manjaro)
    install_pacman
    ;;
  opensuse)
    install_zypper
    ;;
  darwin | macos)
    install_brew
    ;;
  *)
    die "Unsupported distribution: $distro"
    ;;
  esac
}

# ============================================================================
# Internal installation function (can be called directly or used standalone)
# ============================================================================

# Run the native installation process. Can be called directly when sourced,
# or via main() when run standalone.
# Returns 0 on success, 1 on failure.
run_native_install_internal() {
  info "Agent Harbor Native Installer"
  info "============================="

  local platform distro
  platform=$(detect_platform)
  distro=$(detect_os)

  info "Platform: $platform"
  info "Distribution: $distro"
  info "Package variant: $PACKAGE_VARIANT"

  # macOS doesn't need sudo for brew
  if [[ "$distro" != "darwin" && "$distro" != "macos" ]]; then
    ensure_privileges
  fi

  # Install
  if ! install_native; then
    error "Native installation failed"
    return 1
  fi

  # Verify
  if command -v ah >/dev/null 2>&1; then
    info "Agent Harbor CLI installed successfully!"
    ah --version
  else
    warn "'ah' command not found in PATH after installation"
    return 1
  fi

  info ""
  info "Installation complete! 🎉"
  info "Run 'ah --help' to get started"
}

# Standalone entry point (when script is executed directly)
main() {
  run_native_install_internal
}

# Run if executed directly (not sourced)
if [[ "${BASH_SOURCE[0]}" == "${0}" ]]; then
  main "$@"
fi
