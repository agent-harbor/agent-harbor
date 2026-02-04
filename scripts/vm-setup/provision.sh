#!/usr/bin/env bash
# Copyright 2025 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# Manual VM provisioning script for Agent Harbor fleets.
#
# This script performs the same provisioning steps as the Rust ah-vm-provision
# crate, but can be run directly on a target system via SSH or locally.
#
# Usage:
#   ./provision.sh [OPTIONS]
#
# Options:
#   --public-key KEY     SSH public key to add to authorized_keys (required)
#   --workspace PATH     Custom workspace path (default: ~/workspace)
#   --skip-nix           Skip Nix installation
#   --skip-prereqs       Skip build prerequisites installation
#   --skip-ssh-key       Skip SSH key setup
#   --skip-workspace     Skip workspace directory creation
#   --verify             Check current state without making changes
#   --verbose            Enable verbose output
#   --help               Show this help message
#
# Examples:
#   # Full provisioning
#   ./provision.sh --public-key "ssh-ed25519 AAAA... fleet@example.com"
#
#   # Check current state
#   ./provision.sh --public-key "ssh-ed25519 AAAA..." --verify
#
#   # Skip Nix installation
#   ./provision.sh --public-key "ssh-ed25519 AAAA..." --skip-nix

set -euo pipefail

# ===========================================================================
# Configuration
# ===========================================================================

PUBLIC_KEY=""
WORKSPACE_PATH=""
SKIP_NIX=false
SKIP_PREREQS=false
SKIP_SSH_KEY=false
SKIP_WORKSPACE=false
VERIFY_ONLY=false
VERBOSE=false

# Colors for output
RED='\033[0;31m'
GREEN='\033[0;32m'
YELLOW='\033[0;33m'
BLUE='\033[0;34m'
NC='\033[0m' # No Color

# ===========================================================================
# Helper Functions
# ===========================================================================

log_info() {
    echo -e "${BLUE}[INFO]${NC} $1"
}

log_success() {
    echo -e "${GREEN}[OK]${NC} $1"
}

log_warning() {
    echo -e "${YELLOW}[WARN]${NC} $1"
}

log_error() {
    echo -e "${RED}[ERROR]${NC} $1"
}

log_step() {
    echo -e "\n${BLUE}==>${NC} $1"
}

verbose() {
    if [ "$VERBOSE" = true ]; then
        echo -e "${YELLOW}[DEBUG]${NC} $1"
    fi
}

# ===========================================================================
# Argument Parsing
# ===========================================================================

show_help() {
    sed -n '/^# Usage:/,/^# Examples:/p' "$0" | head -n -1 | sed 's/^# //'
    echo ""
    echo "Examples:"
    echo "  # Full provisioning"
    echo '  ./provision.sh --public-key "ssh-ed25519 AAAA... fleet@example.com"'
    echo ""
    echo "  # Check current state"
    echo '  ./provision.sh --public-key "ssh-ed25519 AAAA..." --verify'
}

parse_args() {
    while [[ $# -gt 0 ]]; do
        case $1 in
            --public-key)
                PUBLIC_KEY="$2"
                shift 2
                ;;
            --workspace)
                WORKSPACE_PATH="$2"
                shift 2
                ;;
            --skip-nix)
                SKIP_NIX=true
                shift
                ;;
            --skip-prereqs)
                SKIP_PREREQS=true
                shift
                ;;
            --skip-ssh-key)
                SKIP_SSH_KEY=true
                shift
                ;;
            --skip-workspace)
                SKIP_WORKSPACE=true
                shift
                ;;
            --verify)
                VERIFY_ONLY=true
                shift
                ;;
            --verbose)
                VERBOSE=true
                shift
                ;;
            --help|-h)
                show_help
                exit 0
                ;;
            *)
                log_error "Unknown option: $1"
                show_help
                exit 1
                ;;
        esac
    done

    # Validate required arguments
    if [ -z "$PUBLIC_KEY" ]; then
        log_error "SSH public key is required (--public-key)"
        exit 1
    fi
}

# ===========================================================================
# OS Detection
# ===========================================================================

detect_os() {
    log_step "Detecting operating system..."

    if command -v uname &> /dev/null; then
        local kernel_name
        kernel_name=$(uname -s)

        case "$kernel_name" in
            Linux)
                OS_TYPE="linux"
                OS_NAME="Linux"
                if [ -f /etc/os-release ]; then
                    . /etc/os-release
                    OS_NAME="$NAME"
                fi
                ;;
            Darwin)
                OS_TYPE="macos"
                OS_NAME="macOS"
                ;;
            *)
                OS_TYPE="unix"
                OS_NAME="$kernel_name"
                log_warning "Unknown Unix-like OS: $kernel_name, treating as Linux"
                ;;
        esac

        KERNEL_VERSION=$(uname -r)
        log_success "Detected $OS_NAME (kernel: $KERNEL_VERSION)"
        return 0
    fi

    # Try PowerShell for Windows
    if command -v powershell &> /dev/null; then
        local ps_output
        ps_output=$(powershell -Command "Write-Output Windows" 2>/dev/null || true)

        if [[ "$ps_output" == *"Windows"* ]]; then
            OS_TYPE="windows"
            OS_NAME="Windows"
            KERNEL_VERSION=$(powershell -Command "(Get-WmiObject -Class Win32_OperatingSystem).Version" 2>/dev/null || echo "unknown")
            log_success "Detected Windows (version: $KERNEL_VERSION)"
            return 0
        fi
    fi

    log_error "Failed to detect operating system"
    return 1
}

# ===========================================================================
# Nix Installation
# ===========================================================================

is_nix_installed() {
    # Source Nix profile if it exists
    if [ -f /nix/var/nix/profiles/default/etc/profile.d/nix-daemon.sh ]; then
        . /nix/var/nix/profiles/default/etc/profile.d/nix-daemon.sh 2>/dev/null || true
    fi

    if command -v nix &> /dev/null; then
        local version
        version=$(nix --version 2>/dev/null)
        if [[ "$version" == nix* ]]; then
            verbose "Nix is installed: $version"
            return 0
        fi
    fi
    return 1
}

install_nix() {
    log_step "Installing Nix package manager..."

    if [ "$OS_TYPE" = "windows" ]; then
        log_warning "Nix is not supported on Windows - skipping"
        return 0
    fi

    if is_nix_installed; then
        log_success "Nix is already installed"
        return 0
    fi

    if [ "$VERIFY_ONLY" = true ]; then
        log_info "Would install Nix (verify mode)"
        return 0
    fi

    log_info "Downloading and running Nix installer..."

    # Download and run the official Nix installer
    # The --daemon flag enables multi-user mode
    # The --yes flag accepts the license automatically
    if curl -L https://nixos.org/nix/install | sh -s -- --daemon --yes; then
        log_success "Nix installation completed"

        # Source the profile for immediate use
        if [ -f /nix/var/nix/profiles/default/etc/profile.d/nix-daemon.sh ]; then
            . /nix/var/nix/profiles/default/etc/profile.d/nix-daemon.sh
        fi

        # Verify installation
        if is_nix_installed; then
            log_success "Nix verified: $(nix --version)"
        else
            log_error "Nix installation verification failed"
            return 1
        fi
    else
        log_error "Nix installation failed"
        return 1
    fi
}

# ===========================================================================
# Build Prerequisites
# ===========================================================================

is_tool_installed() {
    local tool=$1
    command -v "$tool" &> /dev/null
}

install_prerequisites() {
    log_step "Installing build prerequisites..."

    local tools=("git" "curl" "rsync")
    local missing=()

    for tool in "${tools[@]}"; do
        if is_tool_installed "$tool"; then
            verbose "$tool is installed"
        else
            missing+=("$tool")
        fi
    done

    if [ ${#missing[@]} -eq 0 ]; then
        log_success "All build prerequisites are already installed"
        return 0
    fi

    log_info "Missing prerequisites: ${missing[*]}"

    if [ "$VERIFY_ONLY" = true ]; then
        log_info "Would install: ${missing[*]} (verify mode)"
        return 0
    fi

    # Install via Nix (Linux/macOS) or winget (Windows)
    if [ "$OS_TYPE" = "windows" ]; then
        for tool in "${missing[@]}"; do
            case $tool in
                git)
                    log_info "Installing Git via winget..."
                    winget install --id Git.Git --accept-package-agreements --accept-source-agreements || true
                    ;;
                curl)
                    log_info "Installing curl via winget..."
                    winget install --id cURL.cURL --accept-package-agreements --accept-source-agreements || true
                    ;;
                rsync)
                    log_warning "rsync is not available via winget - skipping"
                    ;;
            esac
        done
    else
        # Use Nix if available
        if is_nix_installed; then
            # Source Nix profile
            if [ -f /nix/var/nix/profiles/default/etc/profile.d/nix-daemon.sh ]; then
                . /nix/var/nix/profiles/default/etc/profile.d/nix-daemon.sh 2>/dev/null || true
            fi

            local nix_packages=()
            for tool in "${missing[@]}"; do
                nix_packages+=("nixpkgs#$tool")
            done

            log_info "Installing via Nix: ${nix_packages[*]}"
            nix profile install "${nix_packages[@]}"
            log_success "Prerequisites installed via Nix"
        else
            log_error "Nix is not available and required for installing prerequisites"
            log_info "Install Nix first or install prerequisites manually"
            return 1
        fi
    fi

    # Verify installation
    local still_missing=()
    for tool in "${missing[@]}"; do
        if ! is_tool_installed "$tool"; then
            still_missing+=("$tool")
        fi
    done

    if [ ${#still_missing[@]} -gt 0 ]; then
        log_warning "Some tools could not be installed: ${still_missing[*]}"
    else
        log_success "All prerequisites installed successfully"
    fi
}

# ===========================================================================
# SSH Key Setup
# ===========================================================================

setup_ssh_key() {
    log_step "Setting up SSH authorized key..."

    local ssh_dir
    local auth_keys

    if [ "$OS_TYPE" = "windows" ]; then
        ssh_dir="$HOME\\.ssh"
        auth_keys="$HOME\\.ssh\\authorized_keys"
    else
        ssh_dir="$HOME/.ssh"
        auth_keys="$HOME/.ssh/authorized_keys"
    fi

    # Extract key identifier (type + key data without comment)
    local key_type key_data
    key_type=$(echo "$PUBLIC_KEY" | awk '{print $1}')
    key_data=$(echo "$PUBLIC_KEY" | awk '{print $2}')
    local key_id="$key_type $key_data"

    # Check if key is already present
    if [ -f "$auth_keys" ] && grep -qF "$key_id" "$auth_keys" 2>/dev/null; then
        log_success "SSH public key is already in authorized_keys"
        return 0
    fi

    if [ "$VERIFY_ONLY" = true ]; then
        log_info "Would add SSH key to authorized_keys (verify mode)"
        return 0
    fi

    # Create .ssh directory with correct permissions
    if [ ! -d "$ssh_dir" ]; then
        log_info "Creating $ssh_dir directory..."
        mkdir -p "$ssh_dir"
    fi

    if [ "$OS_TYPE" != "windows" ]; then
        chmod 700 "$ssh_dir"
    fi

    # Append key to authorized_keys
    log_info "Adding public key to authorized_keys..."
    echo "$PUBLIC_KEY" >> "$auth_keys"

    if [ "$OS_TYPE" != "windows" ]; then
        chmod 600 "$auth_keys"
    fi

    # Verify
    if grep -qF "$key_id" "$auth_keys" 2>/dev/null; then
        log_success "SSH public key added successfully"
    else
        log_error "Failed to add SSH public key"
        return 1
    fi
}

# ===========================================================================
# Workspace Setup
# ===========================================================================

setup_workspace() {
    log_step "Setting up workspace directory..."

    local workspace_dir

    if [ -n "$WORKSPACE_PATH" ]; then
        workspace_dir="$WORKSPACE_PATH"
    elif [ "$OS_TYPE" = "windows" ]; then
        workspace_dir="C:\\workspace"
    else
        workspace_dir="$HOME/workspace"
    fi

    # Expand ~ if present
    workspace_dir="${workspace_dir/#\~/$HOME}"

    if [ -d "$workspace_dir" ]; then
        log_success "Workspace directory already exists: $workspace_dir"
        return 0
    fi

    if [ "$VERIFY_ONLY" = true ]; then
        log_info "Would create workspace directory: $workspace_dir (verify mode)"
        return 0
    fi

    log_info "Creating workspace directory: $workspace_dir"
    mkdir -p "$workspace_dir"

    if [ -d "$workspace_dir" ]; then
        log_success "Workspace directory created: $workspace_dir"
    else
        log_error "Failed to create workspace directory"
        return 1
    fi
}

# ===========================================================================
# Main
# ===========================================================================

main() {
    parse_args "$@"

    echo "=========================================="
    echo "Agent Harbor VM Provisioning Script"
    echo "=========================================="

    if [ "$VERIFY_ONLY" = true ]; then
        log_info "Running in VERIFY mode (no changes will be made)"
    fi

    # Step 1: OS Detection
    if ! detect_os; then
        log_error "OS detection failed - cannot continue"
        exit 1
    fi

    # Step 2: Nix Installation
    if [ "$SKIP_NIX" = true ]; then
        log_info "Skipping Nix installation (--skip-nix)"
    elif [ "$OS_TYPE" != "windows" ]; then
        if ! install_nix; then
            log_error "Nix installation failed"
            exit 1
        fi
    fi

    # Step 3: Build Prerequisites
    if [ "$SKIP_PREREQS" = true ]; then
        log_info "Skipping prerequisites installation (--skip-prereqs)"
    else
        if ! install_prerequisites; then
            log_warning "Some prerequisites could not be installed"
        fi
    fi

    # Step 4: SSH Key Setup
    if [ "$SKIP_SSH_KEY" = true ]; then
        log_info "Skipping SSH key setup (--skip-ssh-key)"
    else
        if ! setup_ssh_key; then
            log_error "SSH key setup failed"
            exit 1
        fi
    fi

    # Step 5: Workspace Setup
    if [ "$SKIP_WORKSPACE" = true ]; then
        log_info "Skipping workspace setup (--skip-workspace)"
    else
        if ! setup_workspace; then
            log_error "Workspace setup failed"
            exit 1
        fi
    fi

    echo ""
    echo "=========================================="
    if [ "$VERIFY_ONLY" = true ]; then
        log_success "Verification completed"
    else
        log_success "Provisioning completed successfully!"
    fi
    echo "=========================================="
}

main "$@"
