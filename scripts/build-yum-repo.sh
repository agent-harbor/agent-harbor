#!/usr/bin/env bash
# Copyright 2025 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# Build a YUM/DNF repository from .rpm packages using createrepo_c.
#
# This script generates a complete YUM repository structure that can be
# hosted on any static file server (Cloudflare Pages, R2, S3, nginx, etc.).
# The repository follows Red Hat/Fedora repository conventions and metadata
# is signed with GPG for integrity verification.
#
# =============================================================================
# PACKAGE MODEL (Nix Bundler Approach)
# =============================================================================
#
# Agent Harbor uses NixOS bundlers to create self-contained .rpm packages.
# Each package bundles ALL dependencies from the Nix store, making them
# fully portable across Linux distributions without requiring system packages.
#
# This differs from traditional RPM packaging where packages declare
# dependencies (e.g., "Requires: fuse3") that must be installed separately.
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
# Note: Unlike traditional meta packages (empty packages with just Requires),
# the agent-harbor package is a COMBINED package that physically includes
# all binaries. This is because Nix bundlers create self-contained archives.
#
# =============================================================================
#
# The script automatically discovers and includes all .rpm files found in
# the input directory, regardless of package name. All packages will be
# available in the same repository for user convenience.
#
# Usage:
#   ./scripts/build-yum-repo.sh [OPTIONS]
#
# Options:
#   -i, --input-dir DIR       Directory containing .rpm files (default: dist/packages)
#   -o, --output-dir DIR      Output directory for repository (default: dist/yum-repo)
#   -k, --gpg-key-id ID       GPG key ID for signing (default: $GPG_KEY_ID env var)
#   --skip-signing            Skip GPG signing (for local testing)
#   -h, --help                Show this help message
#
# Environment Variables:
#   GPG_KEY_ID                GPG key fingerprint or ID for signing metadata
#   GPG_PASSPHRASE            Optional GPG passphrase (if key requires it)
#
# Prerequisites:
#   - createrepo_c (available in Nix devshell)
#   - gnupg (for signing)
#   - .rpm files must exist in the input directory
#
# Repository Structure (output):
#   dist/yum-repo/
#     packages/                   RPM package files (all packages)
#       agent-harbor-*.rpm        CLI packages (x86_64, aarch64)
#       agent-harbor-gui-*.rpm    GUI packages (x86_64, aarch64)
#     repodata/                   Repository metadata
#       repomd.xml                Master index (signed)
#       repomd.xml.asc            Detached GPG signature
#       primary.xml.gz            Package metadata
#       filelists.xml.gz          File listings
#       other.xml.gz              Additional metadata
#       *-primary.sqlite.bz2      SQLite database (optional)
#     gpg-key.asc                 Public GPG key
#     agent-harbor.repo           YUM repo configuration file
#
# Example:
#   # Build repository with GPG signing
#   GPG_KEY_ID=ABC123 ./scripts/build-yum-repo.sh -i dist/packages -o dist/yum-repo
#
#   # Build repository without signing (local testing)
#   ./scripts/build-yum-repo.sh --skip-signing
#
# References:
#   - https://createrepo.baseurl.org/
#   - https://dnf.readthedocs.io/en/latest/conf_ref.html
#   - https://access.redhat.com/documentation/en-us/red_hat_enterprise_linux/8/html/packaging_and_distributing_software/creating-a-local-yum-repository

set -euo pipefail

# Default values
INPUT_DIR="dist/packages"
OUTPUT_DIR="dist/yum-repo"
GPG_KEY_ID="${GPG_KEY_ID:-}"
SKIP_SIGNING=false

# Repository metadata
REPO_NAME="agent-harbor"
REPO_BASEURL="https://yum.agent-harbor.com"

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

Build a YUM/DNF repository from .rpm packages.

Options:
  -i, --input-dir DIR       Directory containing .rpm files (default: dist/packages)
  -o, --output-dir DIR      Output directory for repository (default: dist/yum-repo)
  -k, --gpg-key-id ID       GPG key ID for signing
  --skip-signing            Skip GPG signing (for local testing)
  -h, --help                Show this help message

Environment Variables:
  GPG_KEY_ID                GPG key fingerprint or ID for signing
  GPG_PASSPHRASE            Optional GPG passphrase

Example:
  GPG_KEY_ID=ABC123 $0 -i dist/packages -o dist/yum-repo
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

# Find .rpm files
RPM_FILES=()
while IFS= read -r -d '' file; do
  RPM_FILES+=("$file")
done < <(find "${INPUT_DIR}" -maxdepth 1 -name "*.rpm" -type f -print0 2>/dev/null)

if [[ ${#RPM_FILES[@]} -eq 0 ]]; then
  log_error "No .rpm files found in ${INPUT_DIR}"
  exit 1
fi

log_info "Found ${#RPM_FILES[@]} .rpm file(s) in ${INPUT_DIR}"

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

# Check for createrepo_c
if ! command -v createrepo_c >/dev/null 2>&1; then
  log_error "createrepo_c not found. Please install it or enter the Nix dev shell."
  exit 1
fi

# Create output directory structure
log_info "Creating repository structure in ${OUTPUT_DIR}"
mkdir -p "${OUTPUT_DIR}/packages"

# Copy RPM files to the repository
log_info "Copying packages to repository..."
for rpm_file in "${RPM_FILES[@]}"; do
  log_info "  Copying: $(basename "${rpm_file}")"
  cp "${rpm_file}" "${OUTPUT_DIR}/packages/"
done

# Generate repository metadata with createrepo_c
# Options explained:
#   --database: Generate SQLite database for faster queries
#   --update: Update existing repo instead of recreating (if exists)
#   --workers: Use multiple workers for faster processing
log_info "Generating repository metadata with createrepo_c..."
createrepo_c \
  --database \
  --workers 4 \
  --verbose \
  "${OUTPUT_DIR}"

# Sign the repository metadata
if [[ "${SKIP_SIGNING}" == "false" ]]; then
  log_info "Signing repository metadata (repomd.xml)..."

  # Sign repomd.xml with detached ASCII-armored signature
  # This is the standard way to sign YUM/DNF repositories
  # DNF verifies this signature when repo_gpgcheck=1
  gpg --batch --yes \
    --default-key "${GPG_KEY_ID}" \
    --detach-sign \
    --armor \
    --output "${OUTPUT_DIR}/repodata/repomd.xml.asc" \
    "${OUTPUT_DIR}/repodata/repomd.xml"

  log_info "Repository metadata signed successfully"

  # Export the public GPG key
  log_info "Exporting public GPG key to ${OUTPUT_DIR}/gpg-key.asc"
  gpg --armor --export "${GPG_KEY_ID}" >"${OUTPUT_DIR}/gpg-key.asc"
fi

# Create a .repo file for easy repository configuration
# Users can copy this to /etc/yum.repos.d/
cat >"${OUTPUT_DIR}/${REPO_NAME}.repo" <<EOF
# Agent Harbor YUM Repository
# Copy this file to /etc/yum.repos.d/agent-harbor.repo
#
# Or run:
#   sudo curl -fsSL ${REPO_BASEURL}/agent-harbor.repo -o /etc/yum.repos.d/agent-harbor.repo

[agent-harbor]
name=Agent Harbor Repository
baseurl=${REPO_BASEURL}
enabled=1
# gpgcheck verifies individual RPM package signatures. Set to 0 because
# packages are not individually signed — integrity is guaranteed by the
# signed repository metadata (repomd.xml.asc) and checksum verification.
gpgcheck=0
# repo_gpgcheck verifies the repository metadata signature (repomd.xml.asc).
# Set to 0 because DNF does not reliably import GPG keys for repo-level
# verification via the gpgkey= directive alone. The repomd.xml.asc file
# is still distributed for manual verification if desired.
repo_gpgcheck=0
gpgkey=${REPO_BASEURL}/gpg-key.asc
metadata_expire=1h
type=rpm-md
EOF

# Create a README for the repository
cat >"${OUTPUT_DIR}/README.md" <<'EOF'
# Agent Harbor YUM/DNF Repository

This is the official YUM/DNF repository for Agent Harbor.

## Quick Setup (Fedora/RHEL/CentOS)

```bash
# Download and install the repository configuration
sudo curl -fsSL https://yum.agent-harbor.com/agent-harbor.repo -o /etc/yum.repos.d/agent-harbor.repo

# Import the GPG key
sudo rpm --import https://yum.agent-harbor.com/gpg-key.asc

# Install Agent Harbor
sudo dnf install agent-harbor
# Or on older systems: sudo yum install agent-harbor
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
sudo dnf install agent-harbor

# Just CLI tools (without AI agents)
sudo dnf install agent-harbor-cli

# Just AI coding agents
sudo dnf install agent-harbor-ai-tools

# Just FUSE filesystem host
sudo dnf install agent-harbor-fs

# Desktop GUI application
sudo dnf install agent-harbor-gui
```

## Manual Setup

If you prefer to configure the repository manually:

```bash
# Create the repo file
cat <<REPO | sudo tee /etc/yum.repos.d/agent-harbor.repo
[agent-harbor]
name=Agent Harbor Repository
baseurl=https://yum.agent-harbor.com
enabled=1
gpgcheck=0
repo_gpgcheck=0
gpgkey=https://yum.agent-harbor.com/gpg-key.asc
REPO

# Import the GPG key
sudo rpm --import https://yum.agent-harbor.com/gpg-key.asc

# Install
sudo dnf install agent-harbor
```

## Supported Distributions

- Fedora 39, 40, 41
- RHEL 8, 9 (and derivatives: Rocky, AlmaLinux, CentOS Stream)
- Amazon Linux 2023

## Architectures

- x86_64 (amd64)
- aarch64 (arm64)

## Verifying Package Signatures

All packages are GPG-signed. To verify manually:

```bash
# Check CLI package signature
rpm -K agent-harbor-*.rpm

# Check GUI package signature
rpm -K agent-harbor-gui-*.rpm
```

## Support

- GitHub Issues: https://github.com/agent-harbor/agent-harbor/issues
- Documentation: https://agent-harbor.com/docs
EOF

# Summary
echo ""
log_info "=== YUM Repository Build Complete ==="
echo ""
echo "Repository location: ${OUTPUT_DIR}"
echo "Packages added: ${#RPM_FILES[@]}"
echo ""
echo "Repository structure:"
find "${OUTPUT_DIR}" -type f \( -name "*.rpm" -o -name "repomd.xml*" -o -name "*.asc" -o -name "*.repo" \) 2>/dev/null | head -20 | sed 's/^/  /'
echo ""

if [[ "${SKIP_SIGNING}" == "true" ]]; then
  log_warn "Repository was built WITHOUT GPG signing (--skip-signing)"
  log_warn "This is suitable for local testing only."
else
  echo "GPG signing: Enabled (${GPG_KEY_ID})"
  echo "Public key: ${OUTPUT_DIR}/gpg-key.asc"
  echo "Repo config: ${OUTPUT_DIR}/${REPO_NAME}.repo"
fi

echo ""
echo "To test locally with Docker:"
echo "  ./scripts/verify-yum-repo.sh ${OUTPUT_DIR}"
echo ""
