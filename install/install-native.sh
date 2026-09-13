#!/usr/bin/env bash
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# Agent Harbor native package installation script
# Installs Agent Harbor using system package managers (APT, YUM, DNF, APK, etc.)
#
# Usage:
#   ./install-native.sh [options]
#   PACKAGE_VARIANT=agent-harbor-fs ./install-native.sh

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
MACOS_DMG_BASE_URL="${MACOS_DMG_BASE_URL:-https://downloads.agent-harbor.com/macos}"

# Package variant (agent-harbor, agent-harbor-fs)
# M2: agent-harbor-cli has been merged into agent-harbor (unified package)
PACKAGE_VARIANT="${PACKAGE_VARIANT:-agent-harbor}"
VERSION="${VERSION:-latest}"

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
  darwin) echo "macos" ;;
  *) echo "unknown" ;;
  esac
}

# Install using APT (Debian, Ubuntu)
install_apt() {
  step "Installing via APT"

  local SUDO
  SUDO=$(maybe_sudo)

  # Check if gpg is available when needed
  if [[ "$SKIP_GPG_CHECK" != "true" ]] && ! has_cmd gpg; then
    warn "gpg command not found - required for GPG key verification"
    warn "Install gpg with: apt-get install gnupg"
    warn "Or set SKIP_GPG_CHECK=true to skip GPG verification (not recommended)"
    return 1
  fi

  # Build command preview for confirmation
  local commands=""
  if [[ "$SKIP_GPG_CHECK" != "true" ]]; then
    commands="mkdir -p /etc/apt/keyrings
fetch ${APT_REPO_URL}/gpg-key.asc | gpg --dearmor > /etc/apt/keyrings/agent-harbor.gpg"
  fi
  commands="${commands}
echo \"deb ${APT_REPO_URL} stable main\" > /etc/apt/sources.list.d/agent-harbor.list
apt-get update -qq
apt-get install -y ${PACKAGE_VARIANT} tmux"

  if ! confirm_package_manager_install "APT" "Debian/Ubuntu package manager" "$commands"; then
    warn "APT installation declined by user"
    return 1
  fi

  # GPG and repository configuration
  if [[ "$SKIP_GPG_CHECK" == "true" ]]; then
    warn "GPG check disabled - for testing only"
    local apt_options="[trusted=yes]"
  else
    info "Adding GPG key..."
    ensure_privileges
    mkdir -p /etc/apt/keyrings
    if ! fetch "${APT_REPO_URL}/gpg-key.asc" 2>/dev/null | ${SUDO} gpg --dearmor >/etc/apt/keyrings/agent-harbor.gpg; then
      warn "Failed to fetch or install GPG key from ${APT_REPO_URL}"
      warn "Repository may not exist yet, or there may be a network issue"
      return 1
    fi
    local apt_options="[signed-by=/etc/apt/keyrings/agent-harbor.gpg]"
  fi

  info "Adding APT repository..."
  if ! echo "deb ${apt_options} ${APT_REPO_URL} stable main" | ${SUDO} tee /etc/apt/sources.list.d/agent-harbor.list >/dev/null; then
    warn "Failed to add APT repository"
    return 1
  fi

  info "Updating package lists..."
  if ! ${SUDO} apt-get update -qq; then
    warn "Failed to update package lists - repository may be unavailable"
    return 1
  fi

  info "Installing ${PACKAGE_VARIANT} and tmux..."
  if ! ${SUDO} apt-get install -y "$PACKAGE_VARIANT" tmux; then
    warn "Failed to install ${PACKAGE_VARIANT} and tmux"
    return 1
  fi
}

# Install using DNF (Fedora)
install_dnf() {
  step "Installing via DNF"

  local SUDO
  SUDO=$(maybe_sudo)

  # Build command preview for confirmation
  local gpg_cmd=""
  if [[ "$SKIP_GPG_CHECK" != "true" ]]; then
    gpg_cmd="rpm --import ${YUM_REPO_URL}/gpg-key.asc
"
  fi

  local commands="tee /etc/yum.repos.d/agent-harbor.repo <<EOF
[agent-harbor]
name=Agent Harbor Repository
baseurl=${YUM_REPO_URL}
enabled=1
gpgcheck=$([[ "$SKIP_GPG_CHECK" == "true" ]] && echo "0" || echo "1")
gpgkey=${YUM_REPO_URL}/gpg-key.asc
metadata_expire=1h
type=rpm-md
EOF
${gpg_cmd}dnf install -y ${PACKAGE_VARIANT} tmux"

  if ! confirm_package_manager_install "DNF" "Fedora package manager" "$commands"; then
    warn "DNF installation declined by user"
    return 1
  fi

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

  info "Installing ${PACKAGE_VARIANT} and tmux..."
  ${SUDO} dnf install -y "$PACKAGE_VARIANT" tmux
}

# Install using YUM (RHEL, CentOS, Amazon Linux)
install_yum() {
  step "Installing via YUM"

  local SUDO
  SUDO=$(maybe_sudo)

  # Build command preview for confirmation
  local gpg_cmd=""
  if [[ "$SKIP_GPG_CHECK" != "true" ]]; then
    gpg_cmd="rpm --import ${YUM_REPO_URL}/gpg-key.asc
"
  fi

  local commands="tee /etc/yum.repos.d/agent-harbor.repo <<EOF
[agent-harbor]
name=Agent Harbor Repository
baseurl=${YUM_REPO_URL}
enabled=1
gpgcheck=$([[ "$SKIP_GPG_CHECK" == "true" ]] && echo "0" || echo "1")
gpgkey=${YUM_REPO_URL}/gpg-key.asc
metadata_expire=1h
EOF
${gpg_cmd}yum install -y ${PACKAGE_VARIANT} tmux"

  if ! confirm_package_manager_install "YUM" "RHEL/CentOS package manager" "$commands"; then
    warn "YUM installation declined by user"
    return 1
  fi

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

  info "Installing ${PACKAGE_VARIANT} and tmux..."
  ${SUDO} yum install -y "$PACKAGE_VARIANT" tmux
}

# Install using APK (Alpine Linux)
install_apk() {
  step "Installing via APK"

  local SUDO
  SUDO=$(maybe_sudo)

  # Build command preview for confirmation
  local commands="echo \"${APK_REPO_URL}/@agent-harbor\" >> /etc/apk/repositories"
  if [[ "$SKIP_GPG_CHECK" != "true" ]]; then
    commands="${commands}
fetch ${APK_REPO_URL}/gpg-key.asc > /etc/apk/keys/agent-harbor@gpg-key.asc"
  fi
  commands="${commands}
apk update
apk add ${PACKAGE_VARIANT} tmux"

  if ! confirm_package_manager_install "APK" "Alpine Linux package manager" "$commands"; then
    warn "APK installation declined by user"
    return 1
  fi

  info "Adding APK repository..."
  echo "${APK_REPO_URL}/@agent-harbor" | ${SUDO} tee -a /etc/apk/repositories >/dev/null

  if [[ "$SKIP_GPG_CHECK" != "true" ]]; then
    info "Adding GPG key..."
    fetch "${APK_REPO_URL}/gpg-key.asc" | ${SUDO} tee /etc/apk/keys/agent-harbor@gpg-key.asc >/dev/null
  fi

  info "Updating package index..."
  ${SUDO} apk update

  info "Installing ${PACKAGE_VARIANT} and tmux..."
  ${SUDO} apk add "$PACKAGE_VARIANT" tmux
}

# Install using Pacman (Arch Linux)
install_pacman() {
  step "Installing via Pacman"

  local SUDO
  SUDO=$(maybe_sudo)

  # Build command preview for confirmation
  # Note: -Syu performs full system upgrade to avoid partial upgrade conflicts
  local commands="echo \"[agent-harbor]\\nSigLevel = Optional TrustAll\\nServer = ${ARCH_REPO_URL}/\$arch/\$repo\" >> /etc/pacman.conf
pacman -Syu
pacman -S --noconfirm ${PACKAGE_VARIANT} tmux"

  if ! confirm_package_manager_install "Pacman" "Arch Linux package manager" "$commands"; then
    warn "Pacman installation declined by user"
    return 1
  fi

  info "Adding repository configuration..."
  # Add to pacman.conf if not already present
  if ! grep -q "^\[agent-harbor\]" /etc/pacman.conf; then
    echo -e "\n[agent-harbor]\nSigLevel = Optional TrustAll\nServer = ${ARCH_REPO_URL}/\$arch/\$repo" | ${SUDO} tee -a /etc/pacman.conf >/dev/null
  fi

  info "Updating package database and upgrading system..."
  # Use -Syu to avoid partial upgrade conflicts (libgcc/libstdc++ vs gcc-libs)
  ${SUDO} pacman -Syu --noconfirm

  info "Installing ${PACKAGE_VARIANT} and tmux..."
  ${SUDO} pacman -S --noconfirm "$PACKAGE_VARIANT" tmux
}

# Install using Zypper (openSUSE)
install_zypper() {
  step "Installing via Zypper"

  local SUDO
  SUDO=$(maybe_sudo)

  # Build command preview for confirmation
  local commands="zypper addrepo -f ${YUM_REPO_URL} agent-harbor
zypper refresh
zypper install -y ${PACKAGE_VARIANT} tmux"

  if ! confirm_package_manager_install "Zypper" "openSUSE package manager" "$commands"; then
    warn "Zypper installation declined by user"
    return 1
  fi

  info "Adding repository..."
  ${SUDO} zypper addrepo -f "${YUM_REPO_URL}" agent-harbor

  info "Refreshing repositories..."
  ${SUDO} zypper refresh

  info "Installing ${PACKAGE_VARIANT} and tmux..."
  ${SUDO} zypper install -y "$PACKAGE_VARIANT" tmux
}

# Build the public macOS DMG URL for the selected architecture.
get_macos_dmg_url() {
  local arch="$1"
  local base_url="${MACOS_DMG_BASE_URL%/}"

  if [[ "${VERSION}" == "latest" ]]; then
    echo "${base_url}/latest/AgentHarbor-latest-${arch}.dmg"
  else
    local v="${VERSION#v}"
    echo "${base_url}/v${v}/AgentHarbor-${v}-${arch}.dmg"
  fi
}

# Install on macOS by downloading the signed/notarized DMG and deploying the
# .app bundle to /Applications. Homebrew is still used for tmux.
install_macos() {
  step "Installing on macOS (DMG app bundle)"

  # Homebrew is still used to install tmux dependency.
  if ! has_cmd brew; then
    die "Homebrew is required to install tmux on macOS. Please install it first:\n  /bin/bash -c \"\$(curl -fsSL https://raw.githubusercontent.com/Homebrew/install/HEAD/install.sh)\""
  fi

  local arch
  arch=$(uname -m)
  case "$arch" in
  arm64 | aarch64) arch="arm64" ;;
  x86_64 | amd64) arch="x86_64" ;;
  *) die "Unsupported macOS architecture: ${arch}" ;;
  esac

  local dmg_url
  dmg_url=$(get_macos_dmg_url "$arch")

  local commands="brew install tmux
curl -fsSL ${dmg_url} -o /tmp/AgentHarbor.dmg
hdiutil attach /tmp/AgentHarbor.dmg
cp -R 'Agent Harbor.app' '/Applications/Agent Harbor.app.new'
mv '/Applications/Agent Harbor.app' '/Applications/Agent Harbor.app.previous.<timestamp>' || true
mv '/Applications/Agent Harbor.app.new' '/Applications/Agent Harbor.app'
ln -sf '/Applications/Agent Harbor.app/Contents/Resources/cli/ah-launcher' /usr/local/bin/ah"

  if ! confirm_package_manager_install "macOS" "macOS native installer (DMG app bundle + Homebrew tmux)" "$commands"; then
    warn "macOS installation declined by user"
    return 1
  fi

  if brew list tmux >/dev/null 2>&1; then
    info "tmux already installed"
  else
    info "Installing tmux with Homebrew..."
    brew install tmux
  fi

  local tmpdir cleanup_cmd
  tmpdir=$(mktemp -d)
  cleanup_cmd=$(printf 'rm -rf %q' "$tmpdir")
  trap "$cleanup_cmd" RETURN

  local dmg_path="${tmpdir}/AgentHarbor.dmg"

  info "Downloading Agent Harbor DMG..."
  if ! fetch_to "$dmg_url" "$dmg_path"; then
    warn "Failed to download DMG: ${dmg_url}"
    return 1
  fi

  info "Mounting DMG..."
  local mount_point
  mount_point=$(hdiutil attach "$dmg_path" -nobrowse -readonly 2>/dev/null |
    awk -F'\t' '/Apple_HFS/ {print $NF}')

  if [[ -z "$mount_point" ]]; then
    warn "Failed to mount DMG"
    return 1
  fi

  # Find the .app bundle inside the mounted volume
  local app_path
  app_path=$(find "$mount_point" -maxdepth 1 -name "*.app" -type d | head -1)
  if [[ -z "$app_path" ]]; then
    hdiutil detach "$mount_point" -quiet || true
    warn "No .app bundle found in DMG"
    return 1
  fi

  local app_name
  app_name=$(basename "$app_path")
  local dest="/Applications/${app_name}"
  local staged_dest="${dest}.new.$$"
  local previous_dest="${dest}.previous.$(date +%Y%m%d%H%M%S)"

  info "Installing ${app_name} to /Applications/..."
  [[ -d "$dest" ]] && info "Moving existing app bundle aside for deferred cleanup..."

  local SUDO
  SUDO=$(maybe_sudo)
  if [[ -w "/Applications" ]]; then
    rm -rf "$staged_dest"
    cp -R "$app_path" "$staged_dest"
    if [[ -d "$dest" ]]; then
      mv "$dest" "$previous_dest"
    fi
    mv "$staged_dest" "$dest"
  else
    ensure_privileges
    ${SUDO} rm -rf "$staged_dest"
    ${SUDO} cp -R "$app_path" "$staged_dest"
    if [[ -d "$dest" ]]; then
      ${SUDO} mv "$dest" "$previous_dest"
    fi
    ${SUDO} mv "$staged_dest" "$dest"
  fi

  info "Unmounting DMG..."
  hdiutil detach "$mount_point" -quiet || true

  # Create CLI symlink
  local cli_bin="${dest}/Contents/Resources/cli/ah-launcher"
  local symlink_dir="/usr/local/bin"

  if [[ -f "$cli_bin" ]]; then
    info "Creating CLI symlink..."
    if [[ ! -d "$symlink_dir" ]]; then
      if [[ -w "$(dirname "$symlink_dir")" ]]; then
        mkdir -p "$symlink_dir"
      else
        ensure_privileges
        ${SUDO} mkdir -p "$symlink_dir"
      fi
    fi

    if [[ -w "$symlink_dir" ]]; then
      ln -sf "$cli_bin" "${symlink_dir}/ah"
    else
      ensure_privileges
      ${SUDO} ln -sf "$cli_bin" "${symlink_dir}/ah"
    fi
    info "Symlinked ah to stable launcher at ${cli_bin}"
  else
    warn "CLI binary not found at ${cli_bin} — skipping symlink"
  fi

  info "Agent Harbor.app installed to /Applications/"

  # Print FSKit extension activation instructions
  echo ""
  info "To enable the AgentHarborFS filesystem extension:"
  info "  1. Open System Settings → General → Login Items & Extensions"
  info "  2. Click the ⓘ next to \"File System Extensions\""
  info "  3. Enable \"AgentHarborFSKitExtension\""
  echo ""

  # Offer to open System Settings
  if [[ -t 0 ]]; then
    printf '  Open System Settings now? [y/N] '
    read -r answer
    if [[ "$answer" =~ ^[Yy] ]]; then
      open "x-apple.systempreferences:com.apple.LoginItems-Settings.extension"
    fi
  fi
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
  darwin)
    install_macos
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

  debug "Detected platform: $platform"
  debug "Detected distribution: $distro"

  info "Platform: $platform"
  info "Distribution: $distro"
  info "Package variant: $PACKAGE_VARIANT"

  # macOS doesn't need sudo for brew
  if [[ "$distro" != "darwin" ]]; then
    debug "Ensuring root privileges for non-macOS system..."
    ensure_privileges
  fi

  # Install
  debug "Starting native package installation..."
  if ! install_native; then
    error "Native installation failed"
    return 1
  fi

  # Return success - verification is handled by caller (dispatcher or main)
  return 0
}

# Standalone entry point (when script is executed directly)
main() {
  # Check if already installed (skips install if true)
  check_existing_installation || return 0

  if ! run_native_install_internal; then
    return 1
  fi

  verify_installation || true # Don't fail if ah not immediately in PATH
  return 0
}

# Run if executed directly (not sourced)
if [[ "${BASH_SOURCE[0]}" == "${0}" ]]; then
  main "$@"
fi
