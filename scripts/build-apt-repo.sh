#!/usr/bin/env bash
# Copyright 2025 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# Build an APT repository from .deb packages using reprepro.
#
# This script generates a complete APT repository structure that can be
# hosted on any static file server (Cloudflare Pages, R2, S3, nginx, etc.).
# The repository follows Debian repository conventions and is signed with
# GPG for package authenticity verification.
#
# =============================================================================
# PACKAGE MODEL (Nix Bundler Approach)
# =============================================================================
#
# Agent Harbor uses NixOS bundlers to create self-contained .deb packages.
# Each package bundles ALL dependencies from the Nix store, making them
# fully portable across Linux distributions without requiring system packages.
#
# This differs from traditional Debian packaging where packages declare
# dependencies (e.g., "Depends: fuse3") that must be installed separately.
# With Nix bundlers, fuse3 and all other dependencies are bundled INTO
# the package itself.
#
# Available Packages:
#
#   Package                | Description                              | Contents
#   -----------------------|------------------------------------------|----------------------------------
#   agent-harbor-fs        | FUSE filesystem host only                | agentharborfs-fuse binary (self-contained)
#   agent-harbor-cli       | CLI tools                                | ah, ah-fs-snapshots-daemon
#   agent-harbor-ai-tools  | AI coding agents (M20)                   | codex, codex-acp, claude-code-acp
#   agent-harbor           | Full suite (combined package)            | Everything from fs + cli + ai-tools
#   agent-harbor-gui       | Desktop GUI (Electron, separate build)   | Electron app with bundled Chromium
#
# Installation Recommendations:
#
#   - Just filesystem operations: Install agent-harbor-fs
#   - CLI tools for development: Install agent-harbor-cli
#   - AI coding assistants only: Install agent-harbor-ai-tools
#   - Complete CLI suite: Install agent-harbor (includes ai-tools)
#   - Desktop GUI: Install agent-harbor-gui (works standalone or with CLI)
#
# Note: Unlike traditional meta packages (empty packages with just Depends),
# the agent-harbor package is a COMBINED package that physically includes
# all binaries. This is because Nix bundlers create self-contained archives.
#
# =============================================================================
#
# The script automatically discovers and includes all .deb files found in
# the input directory, regardless of package name. All packages will be
# available in the same repository for user convenience.
#
# Usage:
#   ./scripts/build-apt-repo.sh [OPTIONS]
#
# Options:
#   -i, --input-dir DIR       Directory containing .deb files (default: dist/packages)
#   -o, --output-dir DIR      Output directory for repository (default: dist/apt-repo)
#   -c, --codename NAME       Distribution codename (default: stable)
#   -k, --gpg-key-id ID       GPG key ID for signing (default: $GPG_KEY_ID env var)
#   --skip-signing            Skip GPG signing (for local testing)
#   -h, --help                Show this help message
#
# Environment Variables:
#   GPG_KEY_ID                GPG key fingerprint or ID for signing packages
#   GPG_PASSPHRASE            Optional GPG passphrase (if key requires it)
#
# Prerequisites:
#   - reprepro (available in Nix devshell)
#   - gnupg (for signing)
#   - .deb files must exist in the input directory
#
# Repository Structure (output):
#   dist/apt-repo/
#     conf/                     reprepro configuration
#       distributions           codename/component definitions
#       options                 reprepro settings
#     db/                       reprepro internal database
#     dists/
#       stable/                 distribution codename
#         InRelease             signed release metadata (inline GPG)
#         Release               unsigned release metadata
#         Release.gpg           detached GPG signature
#         main/
#           binary-amd64/
#             Packages          package metadata
#             Packages.gz       compressed package metadata
#           binary-arm64/
#             Packages
#             Packages.gz
#     pool/
#       main/
#         a/agent-harbor/          Combined CLI package
#           *.deb
#         a/agent-harbor-fs/       FUSE filesystem host package
#           *.deb
#         a/agent-harbor-cli/      CLI tools package
#           *.deb
#         a/agent-harbor-gui/      Desktop GUI package
#           *.deb
#     gpg-key.asc               public GPG key for users to import
#
# Example:
#   # Build repository with GPG signing
#   GPG_KEY_ID=ABC123 ./scripts/build-apt-repo.sh -i dist/packages -o dist/apt-repo
#
#   # Build repository without signing (local testing)
#   ./scripts/build-apt-repo.sh --skip-signing
#
# References:
#   - https://wiki.debian.org/DebianRepository/Format
#   - https://blog.packagecloud.io/how-to-create-debian-repository-with-reprepro/
#   - https://manpages.debian.org/reprepro

set -euo pipefail

# Default values
INPUT_DIR="dist/packages"
OUTPUT_DIR="dist/apt-repo"
CODENAME="stable"
GPG_KEY_ID="${GPG_KEY_ID:-}"
SKIP_SIGNING=false

# Color output helpers (disabled in CI or when not a tty)
if [[ -t 1 ]] && [[ "${CI:-}" != "true" ]]; then
  RED='\033[0;31m'
  GREEN='\033[0;32m'
  YELLOW='\033[1;33m'
  NC='\033[0m' # No Color
else
  RED=''
  GREEN=''
  YELLOW=''
  NC=''
fi

log_info() { echo -e "${GREEN}[INFO]${NC} $*"; }
log_warn() { echo -e "${YELLOW}[WARN]${NC} $*"; }
log_error() { echo -e "${RED}[ERROR]${NC} $*" >&2; }

usage() {
  cat <<EOF
Usage: $0 [OPTIONS]

Build an APT repository from .deb packages.

Options:
  -i, --input-dir DIR       Directory containing .deb files (default: dist/packages)
  -o, --output-dir DIR      Output directory for repository (default: dist/apt-repo)
  -c, --codename NAME       Distribution codename (default: stable)
  -k, --gpg-key-id ID       GPG key ID for signing
  --skip-signing            Skip GPG signing (for local testing)
  -h, --help                Show this help message

Environment Variables:
  GPG_KEY_ID                GPG key fingerprint or ID for signing
  GPG_PASSPHRASE            Optional GPG passphrase

Example:
  GPG_KEY_ID=ABC123 $0 -i dist/packages -o dist/apt-repo
EOF
}

# Parse command line arguments
while [[ $# -gt 0 ]]; do
  case $1 in
  -i | --input-dir)
    INPUT_DIR="$2"
    shift 2
    ;;
  -o | --output-dir)
    OUTPUT_DIR="$2"
    shift 2
    ;;
  -c | --codename)
    CODENAME="$2"
    shift 2
    ;;
  -k | --gpg-key-id)
    GPG_KEY_ID="$2"
    shift 2
    ;;
  --skip-signing)
    SKIP_SIGNING=true
    shift
    ;;
  -h | --help)
    usage
    exit 0
    ;;
  *)
    log_error "Unknown option: $1"
    usage
    exit 1
    ;;
  esac
done

# Validate input directory
if [[ ! -d "${INPUT_DIR}" ]]; then
  log_error "Input directory does not exist: ${INPUT_DIR}"
  exit 1
fi

# Find .deb files
DEB_FILES=()
while IFS= read -r -d '' file; do
  DEB_FILES+=("$file")
done < <(find "${INPUT_DIR}" -maxdepth 1 -name "*.deb" -type f -print0 2>/dev/null)

if [[ ${#DEB_FILES[@]} -eq 0 ]]; then
  log_error "No .deb files found in ${INPUT_DIR}"
  exit 1
fi

log_info "Found ${#DEB_FILES[@]} .deb file(s) in ${INPUT_DIR}"

# Validate GPG key if signing is enabled
if [[ "${SKIP_SIGNING}" == "false" ]]; then
  if [[ -z "${GPG_KEY_ID}" ]]; then
    log_error "GPG_KEY_ID not set. Either set the environment variable, use --gpg-key-id, or use --skip-signing"
    exit 1
  fi

  # Verify the GPG key exists
  if ! gpg --list-keys "${GPG_KEY_ID}" >/dev/null 2>&1; then
    log_error "GPG key not found in keyring: ${GPG_KEY_ID}"
    log_error "Available keys:"
    gpg --list-keys --keyid-format long 2>/dev/null | grep -E "^pub|^uid" || true
    exit 1
  fi
  log_info "Using GPG key: ${GPG_KEY_ID}"
fi

# Check for reprepro
if ! command -v reprepro >/dev/null 2>&1; then
  log_error "reprepro not found. Please install it or enter the Nix dev shell."
  exit 1
fi

# Create output directory structure
log_info "Creating repository structure in ${OUTPUT_DIR}"
mkdir -p "${OUTPUT_DIR}/conf"
mkdir -p "${OUTPUT_DIR}/pool"
mkdir -p "${OUTPUT_DIR}/dists"

# Determine signing configuration for reprepro
# reprepro uses 'SignWith' directive in distributions file
if [[ "${SKIP_SIGNING}" == "true" ]]; then
  SIGN_CONFIG=""
else
  SIGN_CONFIG="SignWith: ${GPG_KEY_ID}"
fi

# Generate reprepro distributions configuration
# This defines the repository structure and components
cat >"${OUTPUT_DIR}/conf/distributions" <<EOF
# APT Repository Configuration for Agent Harbor
# Generated by build-apt-repo.sh
#
# This file defines the repository structure for reprepro.
# See: https://manpages.debian.org/reprepro

Origin: Agent Harbor
Label: Agent Harbor
Suite: ${CODENAME}
Codename: ${CODENAME}
Architectures: amd64 arm64 source
Components: main
Description: Agent Harbor APT Repository - AI agent runtime and orchestration tools
${SIGN_CONFIG}
EOF

# Generate reprepro options file
cat >"${OUTPUT_DIR}/conf/options" <<EOF
# reprepro options
# See: https://manpages.debian.org/reprepro

# Verbose output during operations
verbose

# Ask for confirmation on removals (disabled for automation)
# ask-passphrase
EOF

# If GPG passphrase is provided via environment, configure gpg-agent or use batch mode
if [[ -n "${GPG_PASSPHRASE:-}" ]] && [[ "${SKIP_SIGNING}" == "false" ]]; then
  log_info "Using GPG passphrase from environment"
  # Export passphrase for gpg-agent (if using gpg2)
  export GPG_TTY=$(tty 2>/dev/null || echo "/dev/tty")
fi

# Add each .deb file to the repository
# reprepro detects architecture from the .deb metadata
log_info "Adding packages to repository..."
for deb_file in "${DEB_FILES[@]}"; do
  log_info "  Adding: $(basename "${deb_file}")"

  # Extract architecture from filename or package metadata for logging
  # Format: package_version_arch.deb
  ARCH=$(dpkg-deb --field "${deb_file}" Architecture 2>/dev/null || echo "unknown")
  log_info "    Architecture: ${ARCH}"

  # Add to repository
  # reprepro automatically:
  # - Extracts package metadata
  # - Places .deb in pool/main/
  # - Updates Packages files
  # - Signs Release files (if SignWith is configured)
  reprepro -b "${OUTPUT_DIR}" includedeb "${CODENAME}" "${deb_file}"
done

# Export the public GPG key for users to import
if [[ "${SKIP_SIGNING}" == "false" ]]; then
  log_info "Exporting public GPG key to ${OUTPUT_DIR}/gpg-key.asc"
  gpg --armor --export "${GPG_KEY_ID}" >"${OUTPUT_DIR}/gpg-key.asc"

  # Also create a copy at the repo root for easy discovery
  # Users can add the key with:
  # curl -fsSL https://apt.agent-harbor.com/gpg-key.asc | sudo gpg --dearmor -o /etc/apt/keyrings/agent-harbor.gpg
  log_info "Public key exported successfully"
fi

# Create a README for the repository
cat >"${OUTPUT_DIR}/README.md" <<'EOF'
# Agent Harbor APT Repository

This is the official APT repository for Agent Harbor.

## Quick Setup

```bash
# Download and install the GPG key
curl -fsSL https://apt.agent-harbor.com/gpg-key.asc | sudo gpg --dearmor -o /etc/apt/keyrings/agent-harbor.gpg

# Add the repository (Ubuntu/Debian)
echo "deb [signed-by=/etc/apt/keyrings/agent-harbor.gpg] https://apt.agent-harbor.com stable main" | sudo tee /etc/apt/sources.list.d/agent-harbor.list

# Update and install
sudo apt update
sudo apt install agent-harbor
```

## Available Packages

Agent Harbor uses Nix bundlers to create fully self-contained packages. Each package
bundles ALL dependencies internally (including fuse3, glibc, etc.), making them
portable across Linux distributions without requiring system packages.

### CLI Packages

| Package | Description | Use Case |
|---------|-------------|----------|
| `agent-harbor-fs` | FUSE filesystem host only | Minimal install for just the filesystem |
| `agent-harbor-cli` | CLI tools (ah, ah-fs-snapshots-daemon) | Development and automation |
| `agent-harbor-ai-tools` | AI coding agents (codex, codex-acp, claude-code-acp) | AI-assisted development |
| `agent-harbor` | Complete CLI suite (combined) | Recommended for most users |

### GUI Packages

| Package | Description | Use Case |
|---------|-------------|----------|
| `agent-harbor-gui` | Desktop application (Electron) | GUI users, works standalone or with CLI |

> **Note:** The `agent-harbor` package depends on `agent-harbor-ai-tools`.
> Other packages can be installed independently.

### Install Options

```bash
# Complete CLI suite with AI tools (recommended for most users)
sudo apt install agent-harbor

# Just CLI tools (without AI agents)
sudo apt install agent-harbor-cli

# Just AI coding agents
sudo apt install agent-harbor-ai-tools

# Just FUSE filesystem host
sudo apt install agent-harbor-fs

# Desktop GUI application
sudo apt install agent-harbor-gui
```

## Manual GPG Key Installation

If you prefer to verify the key manually:

```bash
# Download the key
curl -fsSL https://apt.agent-harbor.com/gpg-key.asc -o agent-harbor.asc

# Verify the key fingerprint (replace with actual fingerprint)
gpg --show-keys agent-harbor.asc

# Import the key
sudo gpg --dearmor -o /etc/apt/keyrings/agent-harbor.gpg agent-harbor.asc
```

## Supported Distributions

- Ubuntu 22.04 LTS (Jammy Jellyfish)
- Ubuntu 24.04 LTS (Noble Numbat)
- Debian 12 (Bookworm)
- Debian 11 (Bullseye)

## Architectures

- amd64 (x86_64)
- arm64 (aarch64)

## Support

- GitHub Issues: https://github.com/agent-harbor/agent-harbor/issues
- Documentation: https://agent-harbor.com/docs
EOF

# Summary
echo ""
log_info "=== APT Repository Build Complete ==="
echo ""
echo "Repository location: ${OUTPUT_DIR}"
echo "Codename: ${CODENAME}"
echo "Packages added: ${#DEB_FILES[@]}"
echo ""
echo "Repository structure:"
find "${OUTPUT_DIR}" -type f -name "*.deb" -o -name "Packages*" -o -name "Release*" -o -name "InRelease" -o -name "*.asc" 2>/dev/null | head -20 | sed 's/^/  /'
echo ""

if [[ "${SKIP_SIGNING}" == "true" ]]; then
  log_warn "Repository was built WITHOUT GPG signing (--skip-signing)"
  log_warn "This is suitable for local testing only."
else
  echo "GPG signing: Enabled (${GPG_KEY_ID})"
  echo "Public key: ${OUTPUT_DIR}/gpg-key.asc"
fi

echo ""
echo "To test locally with Docker:"
echo "  ./scripts/verify-apt-repo.sh ${OUTPUT_DIR}"
echo ""
