#!/bin/sh
# Copyright 2025 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# Agent Harbor Installation Script
#
# This script provides a one-liner installation experience for Agent Harbor,
# similar to Rust's rustup, Homebrew, or nvm. It automatically detects the
# operating system and distribution, then configures the appropriate package
# repository and installs Agent Harbor.
#
# Usage:
#   curl -fsSL https://install.agent-harbor.com | sh
#
#   Or with options:
#   curl -fsSL https://install.agent-harbor.com | sh -s -- [OPTIONS]
#
# Options:
#   --full              Install full suite (agent-harbor) - default
#   --cli-only          Install CLI tools only (agent-harbor-cli)
#   --fs-only           Install FUSE filesystem only (agent-harbor-fs)
#   --with-gui, --gui   Also install the GUI package (agent-harbor-gui)
#   --with-ai-tools     Explicitly install AI tools package (M24)
#   --no-ai-tools       Skip AI tools even with --full (M24)
#   --nix               Install Nix bundler packages (~77MB, self-contained)
#                       instead of lightweight packages (~15-20MB, default)
#   --dry-run           Show what would be done without making changes
#   --no-color          Disable colored output
#   --skip-verify       Skip verification after installation
#   -h, --help          Show this help message
#
# Package Variants:
#   agent-harbor-fs      FUSE filesystem (agentharborfs-fuse binary)
#   agent-harbor-cli     CLI tools (ah, ah-fs-snapshots-daemon)
#   agent-harbor         Full suite (includes fs, cli, and ai-tools)
#   agent-harbor-gui     Desktop application (Electron)
#   agent-harbor-ai-tools AI coding assistants (codex, codex-acp, claude-code-acp)
#
# Supported Platforms:
#   Linux:
#     - Debian, Ubuntu (APT)
#     - Fedora, RHEL, CentOS, Rocky, AlmaLinux, Amazon Linux (YUM/DNF)
#     - Alpine Linux (APK) - experimental
#   macOS:
#     - Homebrew (brew install agent-harbor/tap/agent-harbor)
#
# Security:
#   - All downloads use HTTPS
#   - Packages are GPG-signed
#   - Repository metadata is verified
#   - This script is wrapped in a main() function to prevent partial execution
#     issues when piping from curl
#
# Manual Installation:
#   If you prefer not to pipe to shell, see:
#   https://agent-harbor.com/docs/install
#
# References:
#   - https://gist.github.com/btm/6700524 (curl|sh security considerations)
#   - https://wiki.debian.org/DebianRepository/UseThirdParty
#   - https://dnf.readthedocs.io/en/latest/conf_ref.html

set -eu

# Repository URLs (can be overridden via environment variables for testing)
# These defaults point to the production repositories; CI testing can override
# them to point to temporary/local test repositories.
APT_REPO_URL="${APT_REPO_URL:-https://apt.agent-harbor.com}"
YUM_REPO_URL="${YUM_REPO_URL:-https://yum.agent-harbor.com}"
ARCH_REPO_URL="${ARCH_REPO_URL:-https://arch.agent-harbor.com}"
APK_REPO_URL="${APK_REPO_URL:-https://apk.agent-harbor.com}"
HOMEBREW_TAP="agent-harbor/tap/agent-harbor"

# GitHub repository for release downloads (M5: defaults to public repo)
GITHUB_RELEASE_REPO="${GITHUB_RELEASE_REPO:-agent-harbor/agent-harbor-public}"

# Testing options (for CI verification with unsigned test repositories)
# When SKIP_GPG_CHECK=true, the script will skip GPG verification steps.
# This is useful for testing with unsigned local repositories.
SKIP_GPG_CHECK="${SKIP_GPG_CHECK:-false}"

# Script options (can be overridden via command line)
DRY_RUN="${DRY_RUN:-false}"
NO_COLOR="${NO_COLOR:-false}"
SKIP_VERIFY="${SKIP_VERIFY:-false}"
WITH_GUI="${WITH_GUI:-false}"
USE_NIX="${USE_NIX:-false}" # M18: Use Nix bundler packages instead of lightweight

# M24: AI tools package selection
# - WITH_AI_TOOLS: Explicitly install agent-harbor-ai-tools package
# - NO_AI_TOOLS: Skip AI tools even when using --full (installs agent-harbor-cli instead)
# Default behavior:
# - --full: Installs AI tools (via agent-harbor dependency or explicit)
# - --cli-only: Does NOT install AI tools by default
WITH_AI_TOOLS="${WITH_AI_TOOLS:-false}"
NO_AI_TOOLS="${NO_AI_TOOLS:-false}"

# Package variant selection (mutually exclusive: full, cli-only, fs-only)
# Possible values: "agent-harbor" (full), "agent-harbor-cli", "agent-harbor-fs"
PACKAGE_VARIANT="${PACKAGE_VARIANT:-agent-harbor}"

# Detected system information (populated by detect_os)
OS=""
DISTRO=""
DISTRO_VERSION=""
ARCH=""

# Privilege escalation helper
SUDO=""

# ============================================================================
# Package name helpers (M18)
# ============================================================================

# Get the actual package name to install based on variant and --nix flag.
# Nix bundler packages have -nix suffix (e.g., agent-harbor-nix).
# Lightweight packages have no suffix (e.g., agent-harbor).
get_package_name() {
  _gpn_variant="$1"
  if [ "${USE_NIX}" = "true" ]; then
    # Nix bundler packages: agent-harbor-nix, agent-harbor-cli-nix, agent-harbor-fs-nix
    echo "${_gpn_variant}-nix"
  else
    # Lightweight packages: agent-harbor, agent-harbor-cli, agent-harbor-fs
    echo "${_gpn_variant}"
  fi
}

# Get the GUI package name (no -nix variant exists for GUI)
get_gui_package_name() {
  echo "agent-harbor-gui"
}

# Get the AI tools package name (M24)
# Note: AI tools package does not have a -nix variant
get_ai_tools_package_name() {
  echo "agent-harbor-ai-tools"
}

# Get package type description for log messages
get_package_type_description() {
  if [ "${USE_NIX}" = "true" ]; then
    echo "Nix bundler (~77MB, self-contained)"
  else
    echo "lightweight (~15-20MB)"
  fi
}

# ============================================================================
# Output helpers
# ============================================================================

# Check if colors should be used
should_use_color() {
  # Disable colors if requested or if not a tty
  if [ "${NO_COLOR}" = "true" ]; then
    return 1
  fi
  if [ -t 1 ]; then
    return 0
  fi
  return 1
}

# Color codes (set dynamically based on terminal support)
setup_colors() {
  if should_use_color; then
    RED='\033[0;31m'
    GREEN='\033[0;32m'
    YELLOW='\033[1;33m'
    BLUE='\033[0;34m'
    BOLD='\033[1m'
    NC='\033[0m'
  else
    RED=''
    GREEN=''
    YELLOW=''
    BLUE=''
    BOLD=''
    NC=''
  fi
}

# Logging functions
log_info() {
  printf "%b[INFO]%b %s\n" "${GREEN}" "${NC}" "$*"
}

log_warn() {
  printf "%b[WARN]%b %s\n" "${YELLOW}" "${NC}" "$*"
}

log_error() {
  printf "%b[ERROR]%b %s\n" "${RED}" "${NC}" "$*" >&2
}

log_step() {
  printf "\n%b==>%b %b%s%b\n" "${BLUE}" "${NC}" "${BOLD}" "$*" "${NC}"
}

log_dry_run() {
  printf "%b[DRY RUN]%b Would execute: %s\n" "${YELLOW}" "${NC}" "$*"
}

# Print the Agent Harbor banner
print_banner() {
  printf "\n"
  printf "%b" "${BOLD}"
  printf "    _                    _     _   _            _               \n"
  printf "   / \\   __ _  ___ _ __ | |_  | | | | __ _ _ __| |__   ___  _ __ \n"
  printf "  / _ \\ / _\` |/ _ \\ '_ \\| __| | |_| |/ _\` | '__| '_ \\ / _ \\| '__|\n"
  printf " / ___ \\ (_| |  __/ | | | |_  |  _  | (_| | |  | |_) | (_) | |   \n"
  printf "/_/   \\_\\__, |\\___|_| |_|\\__| |_| |_|\\__,_|_|  |_.__/ \\___/|_|   \n"
  printf "        |___/                                                    \n"
  printf "%b" "${NC}"
  printf "\n"

  # Build the installation description based on package variant and GUI option
  INSTALL_DESC=""
  case "${PACKAGE_VARIANT}" in
  agent-harbor)
    INSTALL_DESC="Full Suite"
    ;;
  agent-harbor-cli)
    INSTALL_DESC="CLI Tools"
    ;;
  agent-harbor-fs)
    INSTALL_DESC="FUSE Filesystem"
    ;;
  esac

  if [ "${WITH_GUI}" = "true" ]; then
    printf "Agent Harbor Installation Script (%s + GUI)\n" "${INSTALL_DESC}"
  else
    printf "Agent Harbor Installation Script (%s)\n" "${INSTALL_DESC}"
  fi
  printf "https://agent-harbor.com\n"
  printf "\n"
}

# ============================================================================
# Privilege escalation
# ============================================================================

# Set up sudo if needed
# This verifies sudo is available and working before we start making changes
setup_sudo() {
  if [ "$(id -u)" -eq 0 ]; then
    # Already root, no sudo needed
    SUDO=""
    return 0
  fi

  if ! command -v sudo >/dev/null 2>&1; then
    log_error "This script requires root privileges, but sudo is not available."
    log_error "Please run this script as root or install sudo first."
    return 1
  fi

  SUDO="sudo"
  log_info "This script requires root privileges. You may be prompted for your password."

  # Verify sudo works before proceeding
  # Using sudo -v to refresh/validate credentials without running a command
  if [ "${DRY_RUN}" = "false" ]; then
    if ! ${SUDO} -v >/dev/null 2>&1; then
      log_error "sudo authentication failed. Please ensure you have sudo access."
      return 1
    fi
  else
    log_dry_run "${SUDO} -v (validate sudo credentials)"
  fi

  return 0
}

# Execute a command, respecting dry-run mode
# Usage: run_cmd command arg1 arg2 ...
run_cmd() {
  if [ "${DRY_RUN}" = "true" ]; then
    log_dry_run "$*"
    return 0
  fi
  "$@"
}

# Execute a privileged command with sudo
# Usage: run_sudo command arg1 arg2 ...
run_sudo() {
  if [ "${DRY_RUN}" = "true" ]; then
    if [ -n "${SUDO}" ]; then
      log_dry_run "${SUDO} $*"
    else
      log_dry_run "$*"
    fi
    return 0
  fi
  if [ -n "${SUDO}" ]; then
    ${SUDO} "$@"
  else
    "$@"
  fi
}

# ============================================================================
# System detection
# ============================================================================

# Detect the operating system
detect_os() {
  OS="$(uname -s)"
  ARCH="$(uname -m)"

  case "${OS}" in
  Linux)
    detect_linux_distro
    ;;
  Darwin)
    DISTRO="macos"
    DISTRO_VERSION="$(sw_vers -productVersion 2>/dev/null || echo "unknown")"
    ;;
  *)
    log_error "Unsupported operating system: ${OS}"
    return 1
    ;;
  esac

  # Normalize architecture names
  case "${ARCH}" in
  x86_64 | amd64)
    ARCH="x86_64"
    ;;
  aarch64 | arm64)
    ARCH="aarch64"
    ;;
  *)
    log_warn "Uncommon architecture: ${ARCH}. Installation may not work."
    ;;
  esac

  log_info "Detected: ${DISTRO} ${DISTRO_VERSION} (${ARCH}) on ${OS}"
  return 0
}

# Detect Linux distribution from /etc/os-release
detect_linux_distro() {
  if [ -f /etc/os-release ]; then
    # shellcheck disable=SC1091
    . /etc/os-release
    DISTRO="${ID:-unknown}"
    DISTRO_VERSION="${VERSION_ID:-unknown}"

    # Handle derivative distributions by mapping to parent
    case "${DISTRO}" in
    ubuntu | pop | linuxmint | elementary | zorin)
      # Debian derivatives that use APT
      DISTRO="ubuntu"
      ;;
    debian | raspbian | kali)
      DISTRO="debian"
      ;;
    fedora)
      DISTRO="fedora"
      ;;
    rhel | centos | rocky | almalinux | ol | scientific)
      # RHEL and its derivatives
      DISTRO="rhel"
      ;;
    amzn)
      # Amazon Linux
      DISTRO="amzn"
      ;;
    alpine)
      DISTRO="alpine"
      ;;
    arch | manjaro | endeavouros)
      DISTRO="arch"
      ;;
    opensuse* | sles)
      DISTRO="opensuse"
      ;;
    *)
      # Unknown distro, try to detect package manager
      if command -v apt-get >/dev/null 2>&1; then
        DISTRO="debian"
      elif command -v dnf >/dev/null 2>&1; then
        DISTRO="fedora"
      elif command -v yum >/dev/null 2>&1; then
        DISTRO="rhel"
      elif command -v apk >/dev/null 2>&1; then
        DISTRO="alpine"
      else
        log_warn "Unknown Linux distribution: ${DISTRO}"
      fi
      ;;
    esac
  elif [ -f /etc/debian_version ]; then
    DISTRO="debian"
    DISTRO_VERSION="$(cat /etc/debian_version)"
  elif [ -f /etc/redhat-release ]; then
    DISTRO="rhel"
    DISTRO_VERSION="unknown"
  elif [ -f /etc/alpine-release ]; then
    DISTRO="alpine"
    DISTRO_VERSION="$(cat /etc/alpine-release)"
  else
    log_error "Cannot detect Linux distribution. No /etc/os-release found."
    return 1
  fi
}

# ============================================================================
# Prerequisite checks
# ============================================================================

# Check and install prerequisites for the installation
check_prerequisites() {
  log_step "Checking prerequisites"

  # Check for curl (needed to download GPG keys)
  if ! command -v curl >/dev/null 2>&1; then
    log_info "Installing curl..."
    case "${DISTRO}" in
    debian | ubuntu)
      run_sudo apt-get update -qq
      run_sudo apt-get install -y -qq curl
      ;;
    fedora)
      run_sudo dnf install -y -q curl
      ;;
    rhel | amzn)
      run_sudo yum install -y -q curl
      ;;
    alpine)
      run_sudo apk add --quiet curl
      ;;
    macos)
      # curl is always available on macOS
      ;;
    *)
      log_error "Cannot install curl automatically. Please install it manually."
      return 1
      ;;
    esac
  fi

  # Check for gpg (needed for key import on Linux)
  if [ "${OS}" = "Linux" ] && ! command -v gpg >/dev/null 2>&1; then
    log_info "Installing gnupg..."
    case "${DISTRO}" in
    debian | ubuntu)
      run_sudo apt-get update -qq
      run_sudo apt-get install -y -qq gnupg
      ;;
    fedora)
      run_sudo dnf install -y -q gnupg2
      ;;
    rhel | amzn)
      run_sudo yum install -y -q gnupg2
      ;;
    alpine)
      run_sudo apk add --quiet gnupg
      ;;
    esac
  fi

  log_info "Prerequisites satisfied"
  return 0
}

# ============================================================================
# Installation methods
# ============================================================================

# Install on Debian/Ubuntu using APT
install_apt() {
  log_step "Installing Agent Harbor via APT"

  # Configure GPG key and repository signature verification
  # When SKIP_GPG_CHECK=true, we use trusted=yes to skip signature verification
  # This is used for CI testing with unsigned test repositories
  if [ "${SKIP_GPG_CHECK}" = "true" ]; then
    log_warn "GPG check disabled (SKIP_GPG_CHECK=true) - for testing only"
    APT_SIGNED_BY=""
    APT_OPTIONS="[trusted=yes]"
  else
    log_info "Adding GPG key..."
    run_sudo mkdir -p /etc/apt/keyrings

    if [ "${DRY_RUN}" = "true" ]; then
      log_dry_run "curl -fsSL ${APT_REPO_URL}/gpg-key.asc | gpg --dearmor > /etc/apt/keyrings/agent-harbor.gpg"
    else
      curl -fsSL "${APT_REPO_URL}/gpg-key.asc" | run_sudo sh -c 'gpg --dearmor > /etc/apt/keyrings/agent-harbor.gpg'
    fi
    APT_SIGNED_BY="signed-by=/etc/apt/keyrings/agent-harbor.gpg"
    APT_OPTIONS="[${APT_SIGNED_BY}]"
  fi

  log_info "Adding APT repository..."
  SOURCES_LIST="/etc/apt/sources.list.d/agent-harbor.list"
  APT_LINE="deb ${APT_OPTIONS} ${APT_REPO_URL} stable main"

  if [ "${DRY_RUN}" = "true" ]; then
    log_dry_run "echo '${APT_LINE}' > ${SOURCES_LIST}"
  else
    echo "${APT_LINE}" | run_sudo tee "${SOURCES_LIST}" >/dev/null
  fi

  log_info "Updating package lists..."
  run_sudo apt-get update -qq

  # Get the actual package name (with -nix suffix if --nix flag is used)
  INSTALL_PKG_NAME=$(get_package_name "${PACKAGE_VARIANT}")
  PKG_TYPE_DESC=$(get_package_type_description)
  AI_TOOLS_PKG=$(get_ai_tools_package_name)

  # Build the list of packages to install
  PACKAGES_TO_INSTALL="${INSTALL_PKG_NAME}"

  # M24: Add AI tools package if needed (for --cli-only --with-ai-tools or --fs-only --with-ai-tools)
  # Note: For --full (agent-harbor), AI tools come via package dependency, not explicit install
  if [ "${INSTALL_AI_TOOLS}" = "true" ] && [ "${PACKAGE_VARIANT}" != "agent-harbor" ]; then
    PACKAGES_TO_INSTALL="${PACKAGES_TO_INSTALL} ${AI_TOOLS_PKG}"
  fi

  # Add GUI package if requested
  if [ "${WITH_GUI}" = "true" ]; then
    PACKAGES_TO_INSTALL="${PACKAGES_TO_INSTALL} agent-harbor-gui"
  fi

  # Log what we're installing
  log_info "Installing packages (${PKG_TYPE_DESC}):"
  for pkg in ${PACKAGES_TO_INSTALL}; do
    log_info "  - ${pkg}"
  done
  if [ "${WITH_GUI}" = "true" ]; then
    log_info "Note: GUI dependencies (GTK3, libnotify, etc.) will be installed automatically."
  fi

  # shellcheck disable=SC2086
  run_sudo apt-get install -y ${PACKAGES_TO_INSTALL}

  return 0
}

# Install on Fedora using DNF
install_fedora() {
  log_step "Installing Agent Harbor via DNF"

  # Configure GPG check settings
  # When SKIP_GPG_CHECK=true, we disable GPG verification for testing
  if [ "${SKIP_GPG_CHECK}" = "true" ]; then
    log_warn "GPG check disabled (SKIP_GPG_CHECK=true) - for testing only"
    GPG_CHECK_SETTING="0"
    REPO_GPG_CHECK_SETTING="0"
  else
    GPG_CHECK_SETTING="1"
    REPO_GPG_CHECK_SETTING="1"
  fi

  log_info "Adding repository configuration..."
  if [ "${DRY_RUN}" = "true" ]; then
    log_dry_run "Creating /etc/yum.repos.d/agent-harbor.repo"
  else
    # Create repo file with appropriate GPG settings
    run_sudo tee /etc/yum.repos.d/agent-harbor.repo >/dev/null <<EOF
[agent-harbor]
name=Agent Harbor Repository
baseurl=${YUM_REPO_URL}
enabled=1
gpgcheck=${GPG_CHECK_SETTING}
repo_gpgcheck=${REPO_GPG_CHECK_SETTING}
gpgkey=${YUM_REPO_URL}/gpg-key.asc
metadata_expire=1h
type=rpm-md
EOF
  fi

  # Import GPG key only if GPG checking is enabled
  if [ "${SKIP_GPG_CHECK}" != "true" ]; then
    log_info "Importing GPG key..."
    run_sudo rpm --import "${YUM_REPO_URL}/gpg-key.asc"
  fi

  # Get the actual package name (with -nix suffix if --nix flag is used)
  INSTALL_PKG_NAME=$(get_package_name "${PACKAGE_VARIANT}")
  PKG_TYPE_DESC=$(get_package_type_description)
  AI_TOOLS_PKG=$(get_ai_tools_package_name)

  # Build the list of packages to install
  PACKAGES_TO_INSTALL="${INSTALL_PKG_NAME}"

  # M24: Add AI tools package if needed (for --cli-only --with-ai-tools or --fs-only --with-ai-tools)
  if [ "${INSTALL_AI_TOOLS}" = "true" ] && [ "${PACKAGE_VARIANT}" != "agent-harbor" ]; then
    PACKAGES_TO_INSTALL="${PACKAGES_TO_INSTALL} ${AI_TOOLS_PKG}"
  fi

  # Add GUI package if requested
  if [ "${WITH_GUI}" = "true" ]; then
    PACKAGES_TO_INSTALL="${PACKAGES_TO_INSTALL} agent-harbor-gui"
  fi

  # Log what we're installing
  log_info "Installing packages (${PKG_TYPE_DESC}):"
  for pkg in ${PACKAGES_TO_INSTALL}; do
    log_info "  - ${pkg}"
  done
  if [ "${WITH_GUI}" = "true" ]; then
    log_info "Note: GUI dependencies (GTK3, libnotify, etc.) will be installed automatically."
  fi

  # shellcheck disable=SC2086
  run_sudo dnf install -y ${PACKAGES_TO_INSTALL}

  return 0
}

# Install on RHEL/CentOS using YUM
install_rhel() {
  log_step "Installing Agent Harbor via YUM"

  # Configure GPG check settings
  # When SKIP_GPG_CHECK=true, we disable GPG verification for testing
  if [ "${SKIP_GPG_CHECK}" = "true" ]; then
    log_warn "GPG check disabled (SKIP_GPG_CHECK=true) - for testing only"
    GPG_CHECK_SETTING="0"
    REPO_GPG_CHECK_SETTING="0"
  else
    GPG_CHECK_SETTING="1"
    REPO_GPG_CHECK_SETTING="1"
  fi

  log_info "Adding repository configuration..."
  if [ "${DRY_RUN}" = "true" ]; then
    log_dry_run "Creating /etc/yum.repos.d/agent-harbor.repo"
  else
    # Create repo file with appropriate GPG settings
    run_sudo tee /etc/yum.repos.d/agent-harbor.repo >/dev/null <<EOF
[agent-harbor]
name=Agent Harbor Repository
baseurl=${YUM_REPO_URL}
enabled=1
gpgcheck=${GPG_CHECK_SETTING}
repo_gpgcheck=${REPO_GPG_CHECK_SETTING}
gpgkey=${YUM_REPO_URL}/gpg-key.asc
metadata_expire=1h
type=rpm-md
EOF
  fi

  # Import GPG key only if GPG checking is enabled
  if [ "${SKIP_GPG_CHECK}" != "true" ]; then
    log_info "Importing GPG key..."
    run_sudo rpm --import "${YUM_REPO_URL}/gpg-key.asc"
  fi

  # Get the actual package name (with -nix suffix if --nix flag is used)
  INSTALL_PKG_NAME=$(get_package_name "${PACKAGE_VARIANT}")
  PKG_TYPE_DESC=$(get_package_type_description)
  AI_TOOLS_PKG=$(get_ai_tools_package_name)

  # Build the list of packages to install
  PACKAGES_TO_INSTALL="${INSTALL_PKG_NAME}"

  # M24: Add AI tools package if needed (for --cli-only --with-ai-tools or --fs-only --with-ai-tools)
  if [ "${INSTALL_AI_TOOLS}" = "true" ] && [ "${PACKAGE_VARIANT}" != "agent-harbor" ]; then
    PACKAGES_TO_INSTALL="${PACKAGES_TO_INSTALL} ${AI_TOOLS_PKG}"
  fi

  # Add GUI package if requested
  if [ "${WITH_GUI}" = "true" ]; then
    PACKAGES_TO_INSTALL="${PACKAGES_TO_INSTALL} agent-harbor-gui"
  fi

  # Log what we're installing
  log_info "Installing packages (${PKG_TYPE_DESC}):"
  for pkg in ${PACKAGES_TO_INSTALL}; do
    log_info "  - ${pkg}"
  done
  if [ "${WITH_GUI}" = "true" ]; then
    log_info "Note: GUI dependencies (GTK3, libnotify, etc.) will be installed automatically."
  fi

  # Use dnf if available (RHEL 8+), otherwise yum
  # shellcheck disable=SC2086
  if command -v dnf >/dev/null 2>&1; then
    run_sudo dnf install -y ${PACKAGES_TO_INSTALL}
  else
    run_sudo yum install -y ${PACKAGES_TO_INSTALL}
  fi

  return 0
}

# Install on Alpine Linux using APK
install_alpine() {
  log_step "Installing Agent Harbor via APK"

  log_warn "Alpine Linux support is experimental."
  log_info "Repository: ${APK_REPO_URL}"

  # Add the Agent Harbor repository
  log_info "Adding Agent Harbor APK repository..."
  REPO_LINE="${APK_REPO_URL}/packages/main"

  if [ "${DRY_RUN}" = "true" ]; then
    log_dry_run "echo '${REPO_LINE}' >> /etc/apk/repositories"
  else
    echo "${REPO_LINE}" | run_sudo tee -a /etc/apk/repositories >/dev/null
  fi

  # Configure APK install options based on GPG check setting
  # When SKIP_GPG_CHECK=true, use --allow-untrusted to skip signature verification
  APK_INSTALL_OPTS=""
  if [ "${SKIP_GPG_CHECK}" = "true" ]; then
    log_warn "GPG check disabled (SKIP_GPG_CHECK=true) - for testing only"
    APK_INSTALL_OPTS="--allow-untrusted"
  else
    # Download and install the repository public key
    log_info "Downloading repository public key..."
    if [ "${DRY_RUN}" = "true" ]; then
      log_dry_run "curl -fsSL ${APK_REPO_URL}/agent-harbor.rsa.pub > /etc/apk/keys/agent-harbor.rsa.pub"
    else
      run_sudo mkdir -p /etc/apk/keys
      curl -fsSL "${APK_REPO_URL}/agent-harbor.rsa.pub" | run_sudo tee /etc/apk/keys/agent-harbor.rsa.pub >/dev/null
    fi
  fi

  log_info "Updating package index..."
  run_sudo apk update

  # Get the actual package name (with -nix suffix if --nix flag is used)
  INSTALL_PKG_NAME=$(get_package_name "${PACKAGE_VARIANT}")
  PKG_TYPE_DESC=$(get_package_type_description)
  AI_TOOLS_PKG=$(get_ai_tools_package_name)

  # Build the list of packages to install
  PACKAGES_TO_INSTALL="${INSTALL_PKG_NAME}"

  # M24: Add AI tools package if needed (for --cli-only --with-ai-tools or --fs-only --with-ai-tools)
  if [ "${INSTALL_AI_TOOLS}" = "true" ] && [ "${PACKAGE_VARIANT}" != "agent-harbor" ]; then
    PACKAGES_TO_INSTALL="${PACKAGES_TO_INSTALL} ${AI_TOOLS_PKG}"
  fi

  # Add GUI package if requested
  if [ "${WITH_GUI}" = "true" ]; then
    PACKAGES_TO_INSTALL="${PACKAGES_TO_INSTALL} agent-harbor-gui"
  fi

  # Log what we're installing
  log_info "Installing packages (${PKG_TYPE_DESC}):"
  for pkg in ${PACKAGES_TO_INSTALL}; do
    log_info "  - ${pkg}"
  done
  if [ "${WITH_GUI}" = "true" ]; then
    log_warn "Note: GUI packages may have limited support on Alpine Linux."
  fi

  # shellcheck disable=SC2086
  run_sudo apk add ${APK_INSTALL_OPTS} ${PACKAGES_TO_INSTALL}

  return 0
}

# Install on Arch Linux
install_arch() {
  log_step "Installing Agent Harbor via pacman"

  log_warn "Arch Linux support is experimental."
  log_info "Repository: ${ARCH_REPO_URL}"

  # Configure signature level based on GPG check setting
  # When SKIP_GPG_CHECK=true, use Never to skip all signature verification
  if [ "${SKIP_GPG_CHECK}" = "true" ]; then
    log_warn "GPG check disabled (SKIP_GPG_CHECK=true) - for testing only"
    SIG_LEVEL="Never"
  else
    # Optional TrustAll allows installation without strict key verification
    # For production, this might need to be more restrictive with proper key setup
    SIG_LEVEL="Optional TrustAll"
  fi

  # Add the Agent Harbor repository to pacman.conf
  log_info "Adding Agent Harbor repository to pacman.conf..."
  REPO_CONFIG="[agent-harbor]
SigLevel = ${SIG_LEVEL}
Server = ${ARCH_REPO_URL}/\$arch"

  if [ "${DRY_RUN}" = "true" ]; then
    log_dry_run "Adding repository config to /etc/pacman.conf"
  else
    # Check if repository already exists
    if ! grep -q "\[agent-harbor\]" /etc/pacman.conf 2>/dev/null; then
      echo "" | run_sudo tee -a /etc/pacman.conf >/dev/null
      echo "${REPO_CONFIG}" | run_sudo tee -a /etc/pacman.conf >/dev/null
    else
      log_info "Repository already configured in pacman.conf"
    fi
  fi

  log_info "Updating package database..."
  run_sudo pacman -Sy

  # Get the actual package name (with -nix suffix if --nix flag is used)
  INSTALL_PKG_NAME=$(get_package_name "${PACKAGE_VARIANT}")
  PKG_TYPE_DESC=$(get_package_type_description)
  AI_TOOLS_PKG=$(get_ai_tools_package_name)

  # Build the list of packages to install
  PACKAGES_TO_INSTALL="${INSTALL_PKG_NAME}"

  # M24: Add AI tools package if needed (for --cli-only --with-ai-tools or --fs-only --with-ai-tools)
  if [ "${INSTALL_AI_TOOLS}" = "true" ] && [ "${PACKAGE_VARIANT}" != "agent-harbor" ]; then
    PACKAGES_TO_INSTALL="${PACKAGES_TO_INSTALL} ${AI_TOOLS_PKG}"
  fi

  # Add GUI package if requested
  if [ "${WITH_GUI}" = "true" ]; then
    PACKAGES_TO_INSTALL="${PACKAGES_TO_INSTALL} agent-harbor-gui"
  fi

  # Log what we're installing
  log_info "Installing packages (${PKG_TYPE_DESC}):"
  for pkg in ${PACKAGES_TO_INSTALL}; do
    log_info "  - ${pkg}"
  done

  # shellcheck disable=SC2086
  run_sudo pacman -S --noconfirm ${PACKAGES_TO_INSTALL}

  return 0
}

# Install on openSUSE
install_opensuse() {
  log_step "Installing Agent Harbor on openSUSE"

  log_warn "openSUSE packages are not yet available."
  log_warn "Please use the portable tarball, the AppImage or the Docker image instead."

  print_manual_instructions
  return 1
}

# Install on macOS using Homebrew
install_macos() {
  log_step "Installing Agent Harbor via Homebrew"

  # Check if Homebrew is installed
  if ! command -v brew >/dev/null 2>&1; then
    log_error "Homebrew is not installed."
    log_info "Please install Homebrew first:"
    log_info "  /bin/bash -c \"\$(curl -fsSL https://raw.githubusercontent.com/Homebrew/install/HEAD/install.sh)\""
    log_info ""
    log_info "Then run this installer again, or install directly with:"
    log_info "  brew install agent-harbor/tap/${PACKAGE_VARIANT}"
    return 1
  fi

  # Build the list of packages to install
  BREW_PACKAGE="agent-harbor/tap/${PACKAGE_VARIANT}"

  log_info "Installing packages via Homebrew:"
  log_info "  - ${PACKAGE_VARIANT}"

  # M24: Add AI tools package if needed (for --cli-only --with-ai-tools or --fs-only --with-ai-tools)
  if [ "${INSTALL_AI_TOOLS}" = "true" ] && [ "${PACKAGE_VARIANT}" != "agent-harbor" ]; then
    log_info "  - agent-harbor-ai-tools"
  fi

  if [ "${WITH_GUI}" = "true" ]; then
    log_info "  - agent-harbor-gui (cask)"
  fi

  # Install main package
  run_cmd brew install "${BREW_PACKAGE}"

  # Install AI tools if needed
  if [ "${INSTALL_AI_TOOLS}" = "true" ] && [ "${PACKAGE_VARIANT}" != "agent-harbor" ]; then
    run_cmd brew install agent-harbor/tap/agent-harbor-ai-tools
  fi

  # Install GUI cask if requested
  if [ "${WITH_GUI}" = "true" ]; then
    run_cmd brew install --cask agent-harbor/tap/agent-harbor-gui
  fi

  return 0
}

# ============================================================================
# Post-installation
# ============================================================================

# Verify the installation worked
verify_installation() {
  if [ "${SKIP_VERIFY}" = "true" ]; then
    log_info "Skipping verification (--skip-verify)"
    return 0
  fi

  log_step "Verifying installation"

  # Determine which command to check based on package variant
  # - agent-harbor-fs: only has agentharborfs-fuse
  # - agent-harbor-cli: has ah command
  # - agent-harbor: has ah command (full suite)
  if [ "${PACKAGE_VARIANT}" = "agent-harbor-fs" ]; then
    VERIFY_CMD="agentharborfs-fuse"
    VERIFY_FLAG="--help"
  else
    VERIFY_CMD="ah"
    VERIFY_FLAG="--version"
  fi

  if [ "${DRY_RUN}" = "true" ]; then
    log_dry_run "${VERIFY_CMD} ${VERIFY_FLAG}"
    # M24: Also show AI tools verification in dry-run
    if [ "${INSTALL_AI_TOOLS}" = "true" ]; then
      log_dry_run "codex --version"
      log_dry_run "codex-acp --version"
      log_dry_run "claude-code-acp --version"
    fi
    return 0
  fi

  if ! command -v "${VERIFY_CMD}" >/dev/null 2>&1; then
    log_error "Installation completed but '${VERIFY_CMD}' command not found in PATH."
    log_error "You may need to restart your shell or add the install location to PATH."
    return 1
  fi

  VERSION_OUTPUT=$("${VERIFY_CMD}" ${VERIFY_FLAG} 2>&1) || {
    log_error "Installation completed but '${VERIFY_CMD} ${VERIFY_FLAG}' failed."
    return 1
  }

  if [ "${PACKAGE_VARIANT}" = "agent-harbor-fs" ]; then
    log_info "Installation verified: agentharborfs-fuse is available"
  else
    log_info "Installation verified: ${VERSION_OUTPUT}"
  fi

  # M24: Verify AI tools binaries when installed
  if [ "${INSTALL_AI_TOOLS}" = "true" ]; then
    log_info "Verifying AI tools installation..."

    # Check codex binary
    if ! command -v codex >/dev/null 2>&1; then
      log_warn "AI tools: 'codex' command not found in PATH"
    else
      log_info "AI tools: codex is available"
    fi

    # Check codex-acp binary
    if ! command -v codex-acp >/dev/null 2>&1; then
      log_warn "AI tools: 'codex-acp' command not found in PATH"
    else
      log_info "AI tools: codex-acp is available"
    fi

    # Check claude-code-acp binary (requires Node.js)
    if ! command -v claude-code-acp >/dev/null 2>&1; then
      log_warn "AI tools: 'claude-code-acp' command not found in PATH"
    else
      # Try to verify it works (may fail if Node.js is not installed)
      if claude-code-acp --version >/dev/null 2>&1; then
        log_info "AI tools: claude-code-acp is available"
      else
        log_warn "AI tools: 'claude-code-acp' found but may require Node.js to run"
      fi
    fi
  fi

  return 0
}

# Print success message and next steps
print_success() {
  printf "\n"
  printf "%b==============================================================================%b\n" "${GREEN}" "${NC}"

  # Build success message based on package variant, GUI option, and AI tools
  SUCCESS_MSG=""
  case "${PACKAGE_VARIANT}" in
  agent-harbor)
    SUCCESS_MSG="Agent Harbor (Full Suite)"
    ;;
  agent-harbor-cli)
    SUCCESS_MSG="Agent Harbor CLI"
    ;;
  agent-harbor-fs)
    SUCCESS_MSG="Agent Harbor FS"
    ;;
  esac

  # M24: Add AI tools and GUI suffixes to success message
  SUCCESS_EXTRAS=""
  if [ "${INSTALL_AI_TOOLS}" = "true" ] && [ "${PACKAGE_VARIANT}" != "agent-harbor" ]; then
    SUCCESS_EXTRAS=" + AI Tools"
  fi
  if [ "${WITH_GUI}" = "true" ]; then
    SUCCESS_EXTRAS="${SUCCESS_EXTRAS} + GUI"
  fi

  printf "%b  %s%s has been installed successfully!%b\n" "${GREEN}" "${SUCCESS_MSG}" "${SUCCESS_EXTRAS}" "${NC}"
  printf "%b==============================================================================%b\n" "${GREEN}" "${NC}"
  printf "\n"

  # Show package contents summary
  printf "Installed package: %s\n" "${PACKAGE_VARIANT}"
  case "${PACKAGE_VARIANT}" in
  agent-harbor)
    printf "  Contents: Full suite (ah CLI, ah-fs-snapshots-daemon, agentharborfs-fuse)\n"
    printf "  + AI tools: codex, codex-acp, claude-code-acp (via dependency)\n"
    ;;
  agent-harbor-cli)
    printf "  Contents: CLI tools (ah, ah-fs-snapshots-daemon)\n"
    ;;
  agent-harbor-fs)
    printf "  Contents: FUSE filesystem (agentharborfs-fuse)\n"
    ;;
  esac
  # M24: Show AI tools when installed separately
  if [ "${INSTALL_AI_TOOLS}" = "true" ] && [ "${PACKAGE_VARIANT}" != "agent-harbor" ]; then
    printf "  + AI tools: codex, codex-acp, claude-code-acp\n"
  fi
  if [ "${WITH_GUI}" = "true" ]; then
    printf "  + GUI:    Desktop application (agent-harbor-gui)\n"
  fi
  printf "\n"

  printf "Get started:\n"
  # Show appropriate commands based on package variant
  case "${PACKAGE_VARIANT}" in
  agent-harbor | agent-harbor-cli)
    printf "  ah --help              Show available commands\n"
    printf "  ah status              Check agent status\n"
    printf "  ah webui               Start the web interface\n"
    ;;
  agent-harbor-fs)
    printf "  agentharborfs-fuse --help    Show FUSE filesystem options\n"
    ;;
  esac
  # M24: Show AI tools commands when installed
  if [ "${INSTALL_AI_TOOLS}" = "true" ]; then
    printf "\n"
    printf "AI coding assistants:\n"
    printf "  codex --help           OpenAI Codex CLI\n"
    printf "  codex-acp --help       Codex with ACP support\n"
    printf "  claude-code-acp --help Claude Code with ACP support\n"
  fi
  if [ "${WITH_GUI}" = "true" ]; then
    printf "  agent-harbor-gui       Launch the desktop GUI application\n"
  fi
  printf "\n"
  printf "Documentation:\n"
  printf "  https://agent-harbor.com/docs\n"
  printf "\n"
  printf "Support:\n"
  printf "  https://github.com/%s/issues\n" "${GITHUB_RELEASE_REPO}"
  printf "\n"
}

# Print manual installation instructions for unsupported systems
print_manual_instructions() {
  printf "\n"
  printf "%b==============================================================================%b\n" "${YELLOW}" "${NC}"
  printf "%b  Manual Installation Options                                                %b\n" "${YELLOW}" "${NC}"
  printf "%b==============================================================================%b\n" "${YELLOW}" "${NC}"
  printf "\n"
  printf "1. Docker:\n"
  printf "   docker pull ghcr.io/agent-harbor/agent-harbor-public:latest\n"
  printf "   docker run --rm ghcr.io/agent-harbor/agent-harbor-public:latest ah --version\n"
  printf "\n"
  printf "2. Portable CLI (Linux, no root):\n"
  printf "   Download agent-harbor-portable-<version>-x86_64-linux.tar.gz from: https://github.com/%s/releases\n" "${GITHUB_RELEASE_REPO}"
  printf "   tar xzf agent-harbor-portable-*-x86_64-linux.tar.gz\n"
  printf "   ./agent-harbor-portable-x86_64-linux/bin/ah --version\n"
  printf "\n"
  printf "3. Desktop app AppImage (Linux):\n"
  printf "   Download Agent.Harbor-<version>.AppImage from: https://github.com/%s/releases\n" "${GITHUB_RELEASE_REPO}"
  printf "   chmod +x Agent.Harbor-*.AppImage && ./Agent.Harbor-*.AppImage\n"
  printf "\n"
  printf "4. Direct package download:\n"
  printf "   .deb: https://github.com/%s/releases\n" "${GITHUB_RELEASE_REPO}"
  printf "   .rpm: https://github.com/%s/releases\n" "${GITHUB_RELEASE_REPO}"
  printf "\n"
  printf "5. Nix:\n"
  printf "   nix run github:%s -- --version\n" "${GITHUB_RELEASE_REPO}"
  printf "\n"
  printf "Documentation: https://agent-harbor.com/docs/install\n"
  printf "\n"
}

# ============================================================================
# Main installation logic
# ============================================================================

# Route to the appropriate installer based on detected OS/distro
install_agent_harbor() {
  case "${DISTRO}" in
  debian | ubuntu)
    install_apt
    ;;
  fedora)
    install_fedora
    ;;
  rhel | amzn)
    install_rhel
    ;;
  alpine)
    install_alpine
    ;;
  arch)
    install_arch
    ;;
  opensuse)
    install_opensuse
    ;;
  macos)
    install_macos
    ;;
  *)
    log_error "Unsupported distribution: ${DISTRO}"
    print_manual_instructions
    return 1
    ;;
  esac
}

# Print usage information
usage() {
  cat <<EOF
Agent Harbor Installation Script

Usage:
  curl -fsSL https://install.agent-harbor.com | sh
  curl -fsSL https://install.agent-harbor.com | sh -s -- [OPTIONS]

Package Selection (mutually exclusive):
  --full              Install full suite (agent-harbor) - default
  --cli-only          Install CLI tools only (agent-harbor-cli)
  --fs-only           Install FUSE filesystem only (agent-harbor-fs)

Additional Options:
  --with-gui, --gui   Also install the GUI package (agent-harbor-gui)
  --with-ai-tools     Explicitly install AI tools package (codex, codex-acp, claude-code-acp)
  --no-ai-tools       Skip AI tools even with --full (installs agent-harbor-cli instead)
  --nix               Install Nix bundler packages (~77MB, self-contained) instead
                      of lightweight packages (~15-20MB). Use for offline/air-gapped
                      environments or systems without fuse3 available.
  --dry-run           Show what would be done without making changes
  --no-color          Disable colored output
  --skip-verify       Skip verification after installation
  -h, --help          Show this help message

AI Tools Selection (M24):
  By default:
    - --full:     Includes AI tools (via agent-harbor package dependency)
    - --cli-only: Does NOT include AI tools (add --with-ai-tools to include)
    - --fs-only:  Does NOT include AI tools (add --with-ai-tools to include)

  The --with-ai-tools and --no-ai-tools flags are mutually exclusive.

Package Variants:
  Lightweight (default): Small packages (~15-20MB) that use system dynamic linker
                         and declare proper dependencies (e.g., fuse3).
  Nix bundler (--nix):   Self-contained packages (~77MB) with bundled Nix store
                         closure. No external dependencies required.

Package Contents:
  agent-harbor-fs       FUSE filesystem (agentharborfs-fuse binary)
  agent-harbor-cli      CLI tools (ah, ah-fs-snapshots-daemon)
  agent-harbor          Full suite (includes fs, cli, and ai-tools)
  agent-harbor-gui      Desktop application (Electron)
  agent-harbor-ai-tools AI coding assistants (codex, codex-acp, claude-code-acp)

Environment Variables:
  PACKAGE_VARIANT     Package to install (agent-harbor, agent-harbor-cli, agent-harbor-fs)
  DRY_RUN=true        Same as --dry-run
  NO_COLOR=true       Same as --no-color
  SKIP_VERIFY=true    Same as --skip-verify
  WITH_GUI=true       Same as --with-gui
  WITH_AI_TOOLS=true  Same as --with-ai-tools
  NO_AI_TOOLS=true    Same as --no-ai-tools
  USE_NIX=true        Same as --nix (install Nix bundler packages)

  Repository URL Overrides (for CI testing):
  APT_REPO_URL        Override APT repository URL (default: https://apt.agent-harbor.com)
  YUM_REPO_URL        Override YUM/DNF repository URL (default: https://yum.agent-harbor.com)
  APK_REPO_URL        Override Alpine APK repository URL (default: https://apk.agent-harbor.com)
  ARCH_REPO_URL       Override Arch Linux repository URL (default: https://arch.agent-harbor.com)
  SKIP_GPG_CHECK=true Skip GPG/signature verification (for testing unsigned repos)

Supported Platforms:
  Linux:
    - Debian, Ubuntu, Pop!_OS, Linux Mint, elementary OS (APT)
    - Fedora (DNF)
    - RHEL, CentOS, Rocky Linux, AlmaLinux, Amazon Linux (YUM/DNF)
  macOS:
    - Homebrew (Intel and Apple Silicon)

Manual Installation:
  See https://agent-harbor.com/docs/install for manual instructions.

Examples:
  # Install full suite (default, includes AI tools)
  curl -fsSL https://install.agent-harbor.com | sh

  # Install CLI tools only (smaller footprint, no AI tools)
  curl -fsSL https://install.agent-harbor.com | sh -s -- --cli-only

  # Install CLI tools with AI tools
  curl -fsSL https://install.agent-harbor.com | sh -s -- --cli-only --with-ai-tools

  # Install full suite without AI tools
  curl -fsSL https://install.agent-harbor.com | sh -s -- --no-ai-tools

  # Install FUSE filesystem only (minimal)
  curl -fsSL https://install.agent-harbor.com | sh -s -- --fs-only

  # Install full suite with GUI
  curl -fsSL https://install.agent-harbor.com | sh -s -- --with-gui

  # Install CLI tools with GUI
  curl -fsSL https://install.agent-harbor.com | sh -s -- --cli-only --with-gui

  # Dry run to see what would happen
  curl -fsSL https://install.agent-harbor.com | sh -s -- --dry-run

  # Dry run with specific variant
  curl -fsSL https://install.agent-harbor.com | sh -s -- --dry-run --cli-only

  # Install without verification
  curl -fsSL https://install.agent-harbor.com | sh -s -- --skip-verify

  # Install Nix bundler package (self-contained, for offline environments)
  curl -fsSL https://install.agent-harbor.com | sh -s -- --nix

  # Install Nix bundler CLI-only package
  curl -fsSL https://install.agent-harbor.com | sh -s -- --nix --cli-only
EOF
}

# Parse command line arguments
# Note: This runs before colors are set up, so we use printf directly for errors
parse_args() {
  # Track if a package variant was explicitly set (for mutual exclusivity check)
  VARIANT_SET="false"

  while [ $# -gt 0 ]; do
    case "$1" in
    --full)
      if [ "${VARIANT_SET}" = "true" ]; then
        printf "[ERROR] Options --full, --cli-only, and --fs-only are mutually exclusive\n" >&2
        exit 1
      fi
      PACKAGE_VARIANT="agent-harbor"
      VARIANT_SET="true"
      shift
      ;;
    --cli-only)
      if [ "${VARIANT_SET}" = "true" ]; then
        printf "[ERROR] Options --full, --cli-only, and --fs-only are mutually exclusive\n" >&2
        exit 1
      fi
      PACKAGE_VARIANT="agent-harbor-cli"
      VARIANT_SET="true"
      shift
      ;;
    --fs-only)
      if [ "${VARIANT_SET}" = "true" ]; then
        printf "[ERROR] Options --full, --cli-only, and --fs-only are mutually exclusive\n" >&2
        exit 1
      fi
      PACKAGE_VARIANT="agent-harbor-fs"
      VARIANT_SET="true"
      shift
      ;;
    --dry-run)
      DRY_RUN="true"
      shift
      ;;
    --no-color)
      NO_COLOR="true"
      shift
      ;;
    --skip-verify)
      SKIP_VERIFY="true"
      shift
      ;;
    --with-gui | --gui)
      WITH_GUI="true"
      shift
      ;;
    --nix)
      USE_NIX="true"
      shift
      ;;
    --with-ai-tools)
      WITH_AI_TOOLS="true"
      shift
      ;;
    --no-ai-tools)
      NO_AI_TOOLS="true"
      shift
      ;;
    -h | --help)
      usage
      exit 0
      ;;
    *)
      printf "[ERROR] Unknown option: %s\n" "$1" >&2
      usage
      exit 1
      ;;
    esac
  done
}

# Main entry point
# Wrapped in a function to prevent partial execution when piping from curl
main() {
  # Parse arguments first (before setting up colors)
  parse_args "$@"

  # Set up colors based on terminal support and options
  setup_colors

  # Validate AI tools flags (mutual exclusivity)
  if [ "${WITH_AI_TOOLS}" = "true" ] && [ "${NO_AI_TOOLS}" = "true" ]; then
    log_error "Options --with-ai-tools and --no-ai-tools are mutually exclusive"
    exit 1
  fi

  # M24: Determine effective AI tools installation based on flags and package variant
  # Logic:
  # - --full (default): Installs AI tools by default (unless --no-ai-tools)
  # - --full --no-ai-tools: Use agent-harbor-cli instead of combined package, no AI tools
  # - --cli-only: No AI tools by default
  # - --cli-only --with-ai-tools: Install CLI + AI tools package
  # - --fs-only: No AI tools (fs-only doesn't include CLI functionality)
  # - --fs-only --with-ai-tools: Install FS + AI tools package
  INSTALL_AI_TOOLS="false"
  if [ "${WITH_AI_TOOLS}" = "true" ]; then
    INSTALL_AI_TOOLS="true"
  elif [ "${NO_AI_TOOLS}" = "true" ]; then
    INSTALL_AI_TOOLS="false"
    # If --full --no-ai-tools, switch to agent-harbor-cli to avoid the combined package
    # which depends on ai-tools
    if [ "${PACKAGE_VARIANT}" = "agent-harbor" ]; then
      PACKAGE_VARIANT="agent-harbor-cli"
    fi
  elif [ "${PACKAGE_VARIANT}" = "agent-harbor" ]; then
    # Default: --full includes AI tools (via the combined package dependency)
    INSTALL_AI_TOOLS="true"
  fi

  # Print banner
  print_banner

  # Show dry-run notice if enabled
  if [ "${DRY_RUN}" = "true" ]; then
    log_warn "DRY RUN MODE: No changes will be made"
    printf "\n"
  fi

  # Show package variant selection and type
  log_info "Package variant: ${PACKAGE_VARIANT}"
  if [ "${USE_NIX}" = "true" ]; then
    log_info "Package type: Nix bundler (~77MB, self-contained)"
  else
    log_info "Package type: lightweight (~15-20MB)"
  fi

  # Show AI tools installation notice (M24)
  if [ "${INSTALL_AI_TOOLS}" = "true" ]; then
    if [ "${PACKAGE_VARIANT}" = "agent-harbor" ]; then
      log_info "AI tools: included (via agent-harbor package dependency)"
    else
      log_info "AI tools: Will also install agent-harbor-ai-tools package"
    fi
  else
    log_info "AI tools: not included"
  fi

  # Show GUI installation notice if enabled
  if [ "${WITH_GUI}" = "true" ]; then
    log_info "GUI mode enabled: Will also install the agent-harbor-gui package"
  fi
  printf "\n"

  # Detect the operating system and distribution
  if ! detect_os; then
    log_error "Failed to detect operating system"
    exit 1
  fi

  # Set up privilege escalation (skip for macOS which doesn't need sudo for brew)
  if [ "${DISTRO}" != "macos" ]; then
    if ! setup_sudo; then
      log_error "Failed to set up sudo"
      exit 1
    fi
  fi

  # Check and install prerequisites
  if ! check_prerequisites; then
    log_error "Failed to satisfy prerequisites"
    exit 1
  fi

  # Install Agent Harbor
  if ! install_agent_harbor; then
    log_error "Installation failed"
    exit 1
  fi

  # macOS: Enable FSKit extension if the GUI app was installed.
  # The extension lives inside the app bundle at Contents/Extensions/ and must
  # be explicitly activated via the SystemExtensions framework. The `ah` CLI
  # provides a convenience command that handles this.
  if [ "${DISTRO}" = "macos" ] && [ -d "/Applications/Agent Harbor.app" ]; then
    AH_CLI="/Applications/Agent Harbor.app/Contents/Resources/cli/ah"
    if [ -x "$AH_CLI" ]; then
      log_step "Enabling FSKit extension..."
      if "$AH_CLI" system enable-extensions 2>/dev/null; then
        log_info "FSKit extension enabled"
      else
        log_warn "Could not enable FSKit extension automatically."
        log_warn "You can enable it manually later via: ah system enable-extensions"
        log_warn "Or activate it in System Settings → General → Login Items & Extensions"
      fi
    fi
  fi

  # Verify the installation
  if ! verify_installation; then
    log_error "Installation verification failed"
    exit 1
  fi

  # Print success message
  print_success

  return 0
}

# Execute main with all arguments
# This ensures the entire script is downloaded before execution begins
main "$@"
