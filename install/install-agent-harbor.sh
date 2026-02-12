#!/usr/bin/env bash
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

# Install Agent Harbor CLI from Cachix binary cache
# Works across multiple Linux distributions
#
# Usage:
#   curl -fsSL https://install.agent-harbor.com/install.sh | bash
#   # or with GitHub token for private repos:
#   curl -fsSL https://install.agent-harbor.com/install.sh | GITHUB_TOKEN=xxx bash
#   # or to install a specific version:
#   curl -fsSL https://install.agent-harbor.com/install.sh | VERSION=v1.2.3 bash
#
# Supported distros: Ubuntu, Debian, Fedora, RHEL/CentOS/Alma/Rocky, Arch, Alpine, NixOS

set -euo pipefail

# ============================================================================
# Configuration
# ============================================================================

CACHIX_URL="https://agent-harbor.cachix.org"
CACHIX_KEY="agent-harbor.cachix.org-1:2x123W9OUoHUzXoSvPv2CRXPo7rjLKAOd6/MkaHFNRA="
NIXPKGS_KEY="cache.nixos.org-1:6NCHdD59X431o0gWypbMrAURkbJ16ZPMQFGspcDShjY="

# GitHub repository for fetching store paths and as flake fallback
GITHUB_REPO="blocksense-network/agent-harbor"

# Allow overriding the version to install via environment variable
VERSION="${VERSION:-latest}"

# ============================================================================
# Logging utilities
# ============================================================================

info() { echo "[INFO] $*" >&2; }
warn() { echo "[WARN] $*" >&2; }
error() { echo "[ERROR] $*" >&2; }
die() {
  error "$*"
  exit 1
}

# ============================================================================
# OS/Architecture detection
# ============================================================================

detect_platform() {
  local arch os
  arch=$(uname -m)
  os=$(uname -s | tr '[:upper:]' '[:lower:]')

  case "$os" in
  linux)
    case "$arch" in
    x86_64 | amd64) echo "x86_64-linux" ;;
    aarch64 | arm64) echo "aarch64-linux" ;;
    *) die "Unsupported Linux architecture: $arch" ;;
    esac
    ;;
  darwin)
    case "$arch" in
    x86_64 | amd64) echo "x86_64-darwin" ;;
    aarch64 | arm64) echo "aarch64-darwin" ;;
    *) die "Unsupported macOS architecture: $arch" ;;
    esac
    ;;
  *) die "Unsupported operating system: $os" ;;
  esac
}

detect_os() {
  if [[ -f /etc/os-release ]]; then
    # shellcheck source=/dev/null
    source /etc/os-release
    echo "$ID"
  elif command -v uname >/dev/null 2>&1; then
    uname -s | tr '[:upper:]' '[:lower:]'
  else
    echo "unknown"
  fi
}

# ============================================================================
# Store path fetching
# ============================================================================

# Base URL for install script and store paths JSON.
# This is where the install.sh script and store-paths.json are hosted.
INSTALL_BASE_URL="${INSTALL_BASE_URL:-https://install.agent-harbor.com}"

# Extract a value from simple JSON string using sed.
# Usage: json_extract '{"key": "value"}' "key"
json_extract() {
  local json="$1"
  local key="$2"
  # Use sed to extract the value for the given key
  # Handles simple string values only
  echo "$json" | sed -n 's/.*"'$key'": *"\([^"]*\)".*/\1/p'
}

# Fetch store paths from the hosted store-paths.json file.
# This is the primary method - no GitHub API or authentication needed.
# The install script and store-paths.json are hosted on the same domain.
fetch_store_paths() {
  local version="$1"
  local platform
  platform=$(detect_platform)

  info "Fetching store path for $platform from $INSTALL_BASE_URL..."

  # Try version-specific store-paths.json first
  local store_paths_url="$INSTALL_BASE_URL/store-paths.json"
  if [[ "$version" != "latest" ]]; then
    store_paths_url="$INSTALL_BASE_URL/store-paths-$version.json"
  fi

  # Download the store-paths.json
  local store_paths_json
  if ! store_paths_json=$(curl -fsSL "$store_paths_url" 2>/dev/null); then
    warn "Failed to download store-paths.json from $store_paths_url"
    return 1
  fi

  # Extract the store path for this platform from the JSON
  local store_path
  store_path=$(echo "$store_paths_json" | tr ',' '\n' | grep "\"$platform\"" | head -1 | sed 's/.*"'$platform'": *"\([^"]*\)".*/\1/')

  if [[ -z "$store_path" ]]; then
    warn "No store path found for platform: $platform in $store_paths_url"
    return 1
  fi

  info "Found store path: $store_path"
  echo "$store_path"
}

# Fetch store paths from the GitHub release API (fallback).
# This requires a GitHub token for private repositories.
# Only used when the hosted store-paths.json is unavailable.
fetch_store_paths_from_github() {
  local version="$1"
  local platform
  platform=$(detect_platform)

  # Determine the release API URL
  local api_url
  if [[ "$version" == "latest" ]]; then
    api_url="https://api.github.com/repos/${GITHUB_REPO}/releases/latest"
  else
    api_url="https://api.github.com/repos/${GITHUB_REPO}/releases/tags/${version}"
  fi

  # Set up curl authentication if GitHub token is provided
  local curl_auth=()
  if [[ -n "${GITHUB_TOKEN:-}" ]]; then
    curl_auth=(-H "Authorization: Bearer ${GITHUB_TOKEN}")
  fi

  # Fetch the release information
  local release_json
  if ! release_json=$(curl -fsSL "${curl_auth[@]}" "$api_url" 2>/dev/null); then
    warn "Failed to fetch release info from GitHub API (set GITHUB_TOKEN for private repos)"
    return 1
  fi

  # Find the store-paths.json asset URL
  local asset_url
  # Parse the assets array to find store-paths.json
  # The GitHub API returns assets in a JSON array
  asset_url=$(echo "$release_json" | tr ',' '\n' | grep '"browser_download_url"' | grep 'store-paths\.json' | head -1 | sed 's/.*"browser_download_url": *"\([^"]*\)".*/\1/')

  if [[ -z "$asset_url" ]]; then
    warn "store-paths.json not found in release assets"
    return 1
  fi

  # Download the store-paths.json
  local store_paths_json
  if ! store_paths_json=$(curl -fsSL "${curl_auth[@]}" "$asset_url" 2>/dev/null); then
    warn "Failed to download store-paths.json"
    return 1
  fi

  # Extract the store path for this platform from store_paths object
  local store_path
  # First extract from the store_paths object which contains platform mappings
  store_path=$(echo "$store_paths_json" | tr ',' '\n' | grep "\"$platform\"" | head -1 | sed 's/.*"'$platform'": *"\([^"]*\)".*/\1/')

  if [[ -z "$store_path" ]]; then
    warn "No store path found for platform: $platform"
    return 1
  fi

  echo "$store_path"
}

# ============================================================================
# Package manager abstraction
# ============================================================================

install_native_deps() {
  local os=$1
  local deps="curl git xz-utils"

  # NixOS uses nix for package management, no native package manager needed
  case "$os" in
  nixos)
    info "Detected NixOS - using nix for dependencies"
    return 0
    ;;
  esac

  # macOS doesn't need native package manager setup for Nix
  case "$os" in
  darwin | macos)
    info "Detected macOS - skipping native package manager setup"
    return 0
    ;;
  esac

  info "Installing native dependencies for $os..."

  case "$os" in
  ubuntu | debian)
    apt-get update
    apt-get install -y --no-install-recommends $deps ca-certificates
    ;;
  fedora | rhel | centos | almalinux | rocky)
    if command -v dnf >/dev/null 2>&1; then
      dnf install -y $deps ca-certificates
    elif command -v yum >/dev/null 2>&1; then
      yum install -y $deps ca-certificates
    else
      die "No supported package manager found (dnf/yum)"
    fi
    ;;
  arch | manjaro)
    pacman -Sy --noconfirm $deps ca-certificates-utils
    ;;
  alpine)
    apk add --no-cache $deps ca-certificates
    ;;
  opensuse* | suse*)
    zypper install -y $deps ca-certificates
    ;;
  *)
    warn "Unknown distribution: $os"
    warn "Please manually install: $deps"
    read -rp "Continue anyway? [y/N] " response
    [[ "$response" =~ ^[Yy]$ ]] || die "Aborted by user"
    ;;
  esac
}

# ============================================================================
# Nix installation
# ============================================================================

install_nix() {
  if command -v nix >/dev/null 2>&1; then
    info "Nix already installed: $(nix --version)"
    return 0
  fi

  # NixOS already has nix installed system-wide
  local os
  os=$(detect_os)
  if [[ "$os" == "nixos" ]]; then
    die "NixOS detected but nix command not found - this should not happen"
  fi

  info "Installing Nix package manager..."

  # Detect platform for correct installer
  local platform
  platform=$(uname -s | tr '[:upper:]' '[:lower:]')

  case "$platform" in
  linux)
    curl -sSfL https://artifacts.nixos.org/nix-installer | sh -s -- install linux --no-confirm --init none
    ;;
  darwin)
    curl -sSfL https://artifacts.nixos.org/nix-installer | sh -s -- install macos --no-confirm
    ;;
  *)
    die "Unsupported platform for Nix installation: $platform"
    ;;
  esac

  # Source the Nix environment (Linux only - macOS uses different paths)
  if [[ "$platform" == "linux" ]]; then
    # shellcheck source=/dev/null
    if [[ -f /nix/var/nix/profiles/default/etc/profile.d/nix-daemon.sh ]]; then
      . /nix/var/nix/profiles/default/etc/profile.d/nix-daemon.sh
    fi
  fi

  # Configure Nix
  mkdir -p ~/.config/nix

  # Add GitHub token if provided (for private repos)
  if [[ -n "${GITHUB_TOKEN:-}" ]]; then
    echo "access-tokens = github.com=$GITHUB_TOKEN" >>~/.config/nix/nix.conf
    info "GitHub token configured for Nix"
  fi

  # Add experimental features and substituters
  cat >>~/.config/nix/nix.conf <<EOF
experimental-features = nix-command flakes
extra-substituters = $CACHIX_URL
extra-trusted-public-keys = $NIXPKGS_KEY $CACHIX_KEY
narinfo-cache-negative-ttl = 0
EOF

  info "Nix installed and configured"
}

# ============================================================================
# Nix profile installation helper
# ============================================================================

# Try different nix profile commands in order of preference:
# 1. nix profile add (preferred, non-deprecated)
# 2. nix profile install (deprecated alias for add)
# 3. nix-env -i (legacy, always works)
nix_profile_install() {
  local target="$1"
  local extra_args=("${@:2}")

  # Try nix profile add first (preferred, non-deprecated)
  if nix profile add --help >/dev/null 2>&1; then
    info "Using 'nix profile add' (modern nix)"
    nix profile add "$target" "${extra_args[@]}"
    return 0
  fi

  # Fall back to nix profile install (deprecated alias)
  if nix profile install --help >/dev/null 2>&1; then
    info "Using 'nix profile install' (deprecated alias)"
    nix profile install "$target" "${extra_args[@]}"
    return 0
  fi

  # Fall back to nix-env (legacy, always available)
  info "Using 'nix-env -i' (legacy nix-env)"
  # nix-env doesn't support the same --option syntax, so we filter those out
  nix-env -i "$target"
  return 0
}

# ============================================================================
# Agent Harbor installation
# ============================================================================

install_agent_harbor() {
  local platform store_path

  platform=$(detect_platform)

  # Try to fetch the store path from the hosted store-paths.json
  info "Resolving store path for $platform..."
  if ! store_path=$(fetch_store_paths "$VERSION"); then
    warn "Could not fetch store path from $INSTALL_BASE_URL, trying GitHub API fallback..."
    if ! store_path=$(fetch_store_paths_from_github "$VERSION"); then
      warn "Could not fetch store path dynamically, will use fallback installation"
      store_path=""
    fi
  fi

  if [[ -n "$store_path" ]]; then
    info "Installing Agent Harbor CLI ($platform) from store path..."

    # Method 1: Try nix-store -r (fastest, directly pulls from cache)
    info "Attempting to fetch from binary cache..."
    if nix-store -r "$store_path" \
      --option extra-substituters "$CACHIX_URL" \
      --option trusted-public-keys "$NIXPKGS_KEY $CACHIX_KEY" \
      --option narinfo-cache-negative-ttl 0; then

      # Add to user profile using appropriate method for installed nix version
      nix_profile_install "$store_path" \
        --option extra-substituters "$CACHIX_URL" \
        --option trusted-public-keys "$NIXPKGS_KEY $CACHIX_KEY" || {
        warn "Profile install failed, binary is still available at: $store_path"
      }

    else
      warn "Binary cache fetch failed, falling back to flake installation..."
      store_path="" # Clear store_path to trigger fallback
    fi
  fi

  # Fallback: Build from flake if store path method failed or was unavailable
  if [[ -z "$store_path" ]]; then
    warn "Installing from flake (this may take longer)..."

    local flake_ref="github:${GITHUB_REPO}"
    if [[ "$VERSION" != "latest" ]]; then
      flake_ref="github:${GITHUB_REPO}/${VERSION}"
    fi

    if [[ -n "${GITHUB_TOKEN:-}" ]]; then
      # Use token-authenticated access
      flake_ref="git+https://oauth2:$GITHUB_TOKEN@github.com/${GITHUB_REPO}"
      if [[ "$VERSION" != "latest" ]]; then
        flake_ref="git+https://oauth2:$GITHUB_TOKEN@github.com/${GITHUB_REPO}?ref=${VERSION}"
      fi
    fi

    nix profile install "${flake_ref}#ah" \
      --option extra-substituters "$CACHIX_URL" \
      --option trusted-public-keys "$NIXPKGS_KEY $CACHIX_KEY" ||
      die "Failed to install Agent Harbor CLI"
  fi

  # Verify installation
  if command -v ah >/dev/null 2>&1; then
    info "Agent Harbor CLI installed successfully!"
    ah --version
  else
    # Try to find the binary in the store path (if we have one)
    if [[ -n "${store_path:-}" ]]; then
      local ah_binary="$store_path/bin/ah"
      if [[ -x "$ah_binary" ]]; then
        warn "'ah' not in PATH, but available at: $ah_binary"
        warn "Add the following to your shell profile:"
        warn "  export PATH=\"$store_path/bin:\$PATH\""
        return 0
      fi
    fi
    die "Installation verification failed - 'ah' command not found"
  fi
}

# ============================================================================
# Docker-specific setup (for testing)
# ============================================================================

setup_docker_env() {
  # In Docker containers, we need to ensure proper environment setup
  if [[ -f /.dockerenv ]] || [[ -f /run/.containerenv ]]; then
    info "Detected container environment, applying optimizations..."

    # Ensure /root/.config directory exists
    mkdir -p /root/.config/nix

    # Set up global Nix config in container
    if [[ -d /etc/nix ]]; then
      echo "experimental-features = nix-command flakes" >>/etc/nix/nix.conf || true
      echo "extra-substituters = $CACHIX_URL" >>/etc/nix/nix.conf || true
      echo "extra-trusted-public-keys = $NIXPKGS_KEY $CACHIX_KEY" >>/etc/nix/nix.conf || true
    fi
  fi
}

# ============================================================================
# Main
# ============================================================================

main() {
  info "Agent Harbor Installer"
  info "======================"

  local os platform
  os=$(detect_os)
  platform=$(detect_platform)
  info "Detected OS: $os"
  info "Platform: $platform"

  # Handle environment variables
  [[ -n "${VERSION:-}" ]] && [[ "$VERSION" != "latest" ]] && info "Version: $VERSION"
  [[ -n "${GITHUB_TOKEN:-}" ]] && info "GitHub token provided"

  setup_docker_env
  install_native_deps "$os"
  install_nix
  install_agent_harbor

  info ""
  info "Installation complete! 🎉"
  info "Run 'ah --help' to get started"
}

# Run main if executed directly (works with both file execution and pipe from curl)
if [[ -z "${BASH_SOURCE[0]:-}" ]] || [[ "${BASH_SOURCE[0]}" == "${0}" ]]; then
  main "$@"
fi
