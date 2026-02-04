#!/usr/bin/env bash
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

# Install Agent Harbor CLI from Cachix binary cache
# Works across multiple Linux distributions
#
# Usage:
#   curl -fsSL https://your-domain.com/install.sh | bash
#   # or with GitHub token for private repos:
#   curl -fsSL https://your-domain.com/install.sh | GITHUB_TOKEN=xxx bash
#
# Supported distros: Ubuntu, Debian, Fedora, RHEL/CentOS/Alma/Rocky, Arch, Alpine

set -euo pipefail

# ============================================================================
# Configuration
# ============================================================================

CACHIX_URL="https://agent-harbor.cachix.org"
CACHIX_KEY="agent-harbor.cachix.org-1:2x123W9OUoHUzXoSvPv2CRXPo7rjLKAOd6/MkaHFNRA="
NIXPKGS_KEY="cache.nixos.org-1:6NCHdD59X431o0gWypbMrAURkbJ16ZPMQFGspcDShjY="

# Store path for agent-harbor-cli (update this when releasing new versions)
# These are the pre-built store paths - update for each release
declare -A STORE_PATHS=(
  ["x86_64-linux"]="/nix/store/zvg8if66s3w9kybf7zds0iyvspccffws-agent-harbor-cli-0.1.0"
  # Add more architectures as needed:
  # ["aarch64-linux"]="/nix/store/..."
  # ["x86_64-darwin"]="/nix/store/..."
  # ["aarch64-darwin"]="/nix/store/..."
)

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

detect_arch() {
  local arch
  arch=$(uname -m)
  case "$arch" in
  x86_64 | amd64) echo "x86_64-linux" ;;
  aarch64 | arm64) echo "aarch64-linux" ;;
  *) die "Unsupported architecture: $arch" ;;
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
# Package manager abstraction
# ============================================================================

install_native_deps() {
  local os=$1
  local deps="curl git xz-utils"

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

  info "Installing Nix package manager..."

  # Use the official installer
  curl -sSfL https://artifacts.nixos.org/nix-installer | sh -s -- install linux --no-confirm --init none

  # Source the Nix environment
  # shellcheck source=/dev/null
  if [[ -f /nix/var/nix/profiles/default/etc/profile.d/nix-daemon.sh ]]; then
    . /nix/var/nix/profiles/default/etc/profile.d/nix-daemon.sh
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
# Agent Harbor installation
# ============================================================================

install_agent_harbor() {
  local arch store_path

  arch=$(detect_arch)
  store_path="${STORE_PATHS[$arch]:-}"

  if [[ -z "$store_path" ]]; then
    die "No pre-built package available for architecture: $arch"
  fi

  info "Installing Agent Harbor CLI ($arch)..."
  info "Store path: $store_path"

  # Method 1: Try nix-store -r (fastest, directly pulls from cache)
  if nix-store -r "$store_path" \
    --option extra-substituters "$CACHIX_URL" \
    --option trusted-public-keys "$NIXPKGS_KEY $CACHIX_KEY" \
    --option narinfo-cache-negative-ttl 0 2>/dev/null; then

    # Add to user profile
    nix profile add "$store_path" 2>/dev/null || {
      # Fallback for older nix - use nix-env
      nix-env -i "$store_path" 2>/dev/null || true
    }

  else
    # Method 2: Fallback to building from flake (slower but works)
    warn "Binary cache fetch failed, trying flake installation..."

    local flake_url="github:blocksense-network/agent-harbor"
    if [[ -n "${GITHUB_TOKEN:-}" ]]; then
      # Use token-authenticated access
      flake_url="git+https://oauth2:$GITHUB_TOKEN@github.com/blocksense-network/agent-harbor"
    fi

    nix profile install "$flake_url#ah" \
      --option extra-substituters "$CACHIX_URL" \
      --option trusted-public-keys "$NIXPKGS_KEY $CACHIX_KEY" ||
      die "Failed to install Agent Harbor CLI"
  fi

  # Verify installation
  if command -v ah >/dev/null 2>&1; then
    info "Agent Harbor CLI installed successfully!"
    ah --version
  else
    # Try to find the binary in the store path
    local ah_binary="$store_path/bin/ah"
    if [[ -x "$ah_binary" ]]; then
      warn "'ah' not in PATH, but available at: $ah_binary"
      warn "Add the following to your shell profile:"
      warn "  export PATH=\"$store_path/bin:\$PATH\""
    else
      die "Installation verification failed - 'ah' command not found"
    fi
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
      echo "experimental-features = nix-command flakes" >>/etc/nix/nix.conf 2>/dev/null || true
      echo "extra-substituters = $CACHIX_URL" >>/etc/nix/nix.conf 2>/dev/null || true
      echo "extra-trusted-public-keys = $NIXPKGS_KEY $CACHIX_KEY" >>/etc/nix/nix.conf 2>/dev/null || true
    fi
  fi
}

# ============================================================================
# Main
# ============================================================================

main() {
  info "Agent Harbor Installer"
  info "======================"

  local os
  os=$(detect_os)
  info "Detected OS: $os"
  info "Architecture: $(uname -m)"

  # Handle environment variables
  [[ -n "${GITHUB_TOKEN:-}" ]] && info "GitHub token provided"

  setup_docker_env
  install_native_deps "$os"
  install_nix
  install_agent_harbor

  info ""
  info "Installation complete! 🎉"
  info "Run 'ah --help' to get started"
}

# Run main if executed directly
if [[ "${BASH_SOURCE[0]}" == "${0}" ]]; then
  main "$@"
fi
