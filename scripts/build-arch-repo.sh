#!/usr/bin/env bash
# Copyright 2025 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# Build an Arch Linux repository from .pkg.tar.zst packages using repo-add.
#
# This script generates a complete Arch Linux repository structure that can be
# hosted on any static file server (Cloudflare Pages, R2, S3, nginx, etc.).
# The repository follows Arch Linux repository conventions and is signed with
# GPG for package authenticity verification.
#
# =============================================================================
# PACKAGE MODEL (Nix Bundler Approach)
# =============================================================================
#
# Agent Harbor uses NixOS bundlers to create self-contained .pkg.tar.zst packages.
# Each package bundles ALL dependencies from the Nix store, making them
# fully portable across Linux distributions without requiring system packages.
#
# This differs from traditional Arch packaging where packages declare
# dependencies (e.g., "depends: fuse3") that must be installed separately.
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
# Note: Unlike traditional meta packages (empty packages with just depends),
# the agent-harbor package is a COMBINED package that physically includes
# all binaries. This is because Nix bundlers create self-contained archives.
#
# =============================================================================
#
# The script automatically discovers and includes all .pkg.tar.zst files found
# in the input directory, regardless of package name. All packages will be
# available in the same repository for user convenience.
#
# Usage:
#   ./scripts/build-arch-repo.sh [OPTIONS]
#
# Options:
#   -i, --input-dir DIR       Directory containing .pkg.tar.zst files (default: dist/packages)
#   -o, --output-dir DIR      Output directory for repository (default: dist/arch-repo)
#   -n, --repo-name NAME      Repository name (default: agent-harbor)
#   -k, --gpg-key-id ID       GPG key ID for signing (default: $GPG_KEY_ID env var)
#   --unsigned                Skip GPG signing (for local testing)
#   -h, --help                Show this help message
#
# Environment Variables:
#   GPG_KEY_ID                GPG key fingerprint or ID for signing packages
#   GPG_PASSPHRASE            Optional GPG passphrase (if key requires it)
#
# Prerequisites:
#   - pacman (repo-add command, available in Arch or via package)
#   - gnupg (for signing)
#   - .pkg.tar.zst files must exist in the input directory
#
# Repository Structure (output):
#   dist/arch-repo/
#     x86_64/                     Architecture directory
#       agent-harbor.db           Repository database, the file pacman fetches
#                                 (a copy of agent-harbor.db.tar.gz, not repo-add's symlink)
#       agent-harbor.db.tar.gz    Repository database
#       agent-harbor.db.tar.gz.sig GPG signature (if signed)
#       agent-harbor.files        Files database, a copy of agent-harbor.files.tar.gz
#       agent-harbor.files.tar.gz Files database
#       agent-harbor.files.tar.gz.sig GPG signature (if signed)
#       *.pkg.tar.zst             Package files
#       *.pkg.tar.zst.sig         Package signatures (if signed)
#     gpg-key.asc                 Public GPG key
#     agent-harbor.conf           Pacman repository configuration
#     README.md                   Repository documentation
#
# Example:
#   # Build repository with GPG signing
#   GPG_KEY_ID=ABC123 ./scripts/build-arch-repo.sh -i dist/packages -o dist/arch-repo
#
#   # Build repository without signing (local testing)
#   ./scripts/build-arch-repo.sh --unsigned
#
# References:
#   - https://wiki.archlinux.org/title/Pacman/Tips_and_tricks#Custom_local_repository
#   - https://man.archlinux.org/man/repo-add.8
#   - https://wiki.archlinux.org/title/DeveloperWiki:Package_signing

set -euo pipefail

# Default values
INPUT_DIR="dist/packages"
OUTPUT_DIR="dist/arch-repo"
REPO_NAME="agent-harbor"
GPG_KEY_ID="${GPG_KEY_ID:-}"
UNSIGNED=false

# Repository metadata
REPO_BASEURL="https://arch.agent-harbor.com"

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

Build an Arch Linux repository from .pkg.tar.zst packages.

Options:
  -i, --input-dir DIR       Directory containing .pkg.tar.zst files (default: dist/packages)
  -o, --output-dir DIR      Output directory for repository (default: dist/arch-repo)
  -n, --repo-name NAME      Repository name (default: agent-harbor)
  -k, --gpg-key-id ID       GPG key ID for signing
  --unsigned                Skip GPG signing (for local testing)
  -h, --help                Show this help message

Environment Variables:
  GPG_KEY_ID                GPG key fingerprint or ID for signing
  GPG_PASSPHRASE            Optional GPG passphrase

Example:
  GPG_KEY_ID=ABC123 $0 -i dist/packages -o dist/arch-repo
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
  -n | --repo-name)
    REPO_NAME="$2"
    shift 2
    ;;
  -k | --gpg-key-id)
    GPG_KEY_ID="$2"
    shift 2
    ;;
  --unsigned)
    UNSIGNED=true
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

# Find .pkg.tar.zst files (standard Arch package format)
# Also support .pkg.tar.xz for older packages
PKG_FILES=()
while IFS= read -r -d '' file; do
  PKG_FILES+=("$file")
done < <(find "${INPUT_DIR}" -maxdepth 1 \( -name "*.pkg.tar.zst" -o -name "*.pkg.tar.xz" \) -type f -print0 2>/dev/null)

if [[ ${#PKG_FILES[@]} -eq 0 ]]; then
  log_error "No .pkg.tar.zst or .pkg.tar.xz files found in ${INPUT_DIR}"
  exit 1
fi

log_info "Found ${#PKG_FILES[@]} package file(s) in ${INPUT_DIR}"

# Validate GPG key if signing is enabled
if [[ "${UNSIGNED}" == "false" ]]; then
  if [[ -z "${GPG_KEY_ID}" ]]; then
    log_error "GPG_KEY_ID not set. Either set the environment variable, use --gpg-key-id, or use --unsigned"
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

# Check for repo-add (from pacman package)
if ! command -v repo-add >/dev/null 2>&1; then
  log_error "repo-add not found. Please install pacman/pacman-contrib or enter the Nix dev shell."
  exit 1
fi

# Group packages by architecture
# Arch package filenames follow: name-version-rel-arch.pkg.tar.zst
declare -A ARCH_PACKAGES

for pkg_file in "${PKG_FILES[@]}"; do
  # Extract architecture from filename
  # Format: package-name-version-release-arch.pkg.tar.zst
  BASENAME=$(basename "${pkg_file}")

  # Architecture is the segment before .pkg.tar.*
  # Remove the extension first
  NAME_VER_ARCH="${BASENAME%.pkg.tar.*}"

  # Architecture is the last segment separated by dash
  ARCH="${NAME_VER_ARCH##*-}"

  # Normalize architecture names
  case "${ARCH}" in
  x86_64 | amd64)
    ARCH="x86_64"
    ;;
  aarch64 | arm64)
    ARCH="aarch64"
    ;;
  any)
    # 'any' architecture packages work on all architectures
    ARCH="any"
    ;;
  *)
    log_warn "Unknown architecture '${ARCH}' for ${BASENAME}, defaulting to x86_64"
    ARCH="x86_64"
    ;;
  esac

  # Add to architecture group
  if [[ -z "${ARCH_PACKAGES[$ARCH]:-}" ]]; then
    ARCH_PACKAGES[$ARCH]="${pkg_file}"
  else
    ARCH_PACKAGES[$ARCH]="${ARCH_PACKAGES[$ARCH]}:${pkg_file}"
  fi

  log_info "  ${BASENAME}: ${ARCH}"
done

# Create output directory structure
log_info "Creating repository structure in ${OUTPUT_DIR}"

# Process each architecture
for ARCH in "${!ARCH_PACKAGES[@]}"; do
  if [[ "${ARCH}" == "any" ]]; then
    # 'any' architecture packages go in each architecture directory
    TARGET_ARCHS=("x86_64" "aarch64")
  else
    TARGET_ARCHS=("${ARCH}")
  fi

  for TARGET_ARCH in "${TARGET_ARCHS[@]}"; do
    ARCH_DIR="${OUTPUT_DIR}/${TARGET_ARCH}"
    mkdir -p "${ARCH_DIR}"

    log_info "Processing ${TARGET_ARCH} packages..."

    # Copy packages to architecture directory
    IFS=':' read -ra FILES <<<"${ARCH_PACKAGES[$ARCH]}"
    for pkg_file in "${FILES[@]}"; do
      log_info "  Copying: $(basename "${pkg_file}")"
      cp "${pkg_file}" "${ARCH_DIR}/"

      # Sign the package if signing is enabled
      if [[ "${UNSIGNED}" == "false" ]]; then
        DEST_FILE="${ARCH_DIR}/$(basename "${pkg_file}")"
        log_info "  Signing: $(basename "${pkg_file}")"
        gpg --batch --yes \
          --default-key "${GPG_KEY_ID}" \
          --detach-sign \
          --output "${DEST_FILE}.sig" \
          "${DEST_FILE}"
      fi
    done
  done
done

# Generate repository database for each architecture
for ARCH_DIR in "${OUTPUT_DIR}"/*/; do
  if [[ ! -d "${ARCH_DIR}" ]]; then
    continue
  fi

  ARCH=$(basename "${ARCH_DIR}")
  log_info "Generating repository database for ${ARCH}..."

  # Build the repo-add command
  REPO_ADD_ARGS=()

  if [[ "${UNSIGNED}" == "false" ]]; then
    # Sign the database
    REPO_ADD_ARGS+=("--sign" "--key" "${GPG_KEY_ID}")
  fi

  # repo-add creates/updates the database
  # It creates both .db and .files databases
  (
    cd "${ARCH_DIR}"

    # Remove any existing database files to start fresh
    rm -f "${REPO_NAME:?}.db"* "${REPO_NAME:?}.files"*

    # Add all packages to the repository
    # repo-add automatically handles versioning and creates symlinks
    # Use nullglob to handle no matches gracefully
    shopt -s nullglob
    PKG_LIST=(./*.pkg.tar.zst ./*.pkg.tar.xz)
    shopt -u nullglob

    if [[ ${#PKG_LIST[@]} -gt 0 ]]; then
      repo-add "${REPO_ADD_ARGS[@]}" "${REPO_NAME}.db.tar.gz" "${PKG_LIST[@]}"
    fi

    # pacman fetches <repo>.db and <repo>.files (and their .sig when the
    # database is signed; https://man.archlinux.org/man/pacman.conf.5), which
    # repo-add makes symlinks to the .tar.gz files. The upload (rclone sync,
    # scripts/upload-repo-cloudflare.sh) skips symlinks, so each is replaced
    # by a regular copy of its target here, before upload.
    for link in "${REPO_NAME}.db" "${REPO_NAME}.db.sig" "${REPO_NAME}.files" "${REPO_NAME}.files.sig"; do
      [[ -L "${link}" ]] || continue
      target="$(readlink "${link}")"
      rm -f "${link:?}"
      cp "${target}" "${link}"
    done
  )

  log_info "  Database created: ${ARCH_DIR}/${REPO_NAME}.db.tar.gz"
done

# Export the public GPG key for users to import
if [[ "${UNSIGNED}" == "false" ]]; then
  log_info "Exporting public GPG key to ${OUTPUT_DIR}/gpg-key.asc"
  gpg --armor --export "${GPG_KEY_ID}" >"${OUTPUT_DIR}/gpg-key.asc"
fi

# Create a pacman.conf snippet for the repository
cat >"${OUTPUT_DIR}/${REPO_NAME}.conf" <<EOF
# Agent Harbor Arch Linux Repository
# Add this to /etc/pacman.conf
#
# [agent-harbor]
# SigLevel = Required DatabaseOptional
# Server = ${REPO_BASEURL}/\$arch

[${REPO_NAME}]
SigLevel = $(if [[ "${UNSIGNED}" == "true" ]]; then echo "Never"; else echo "Required DatabaseOptional"; fi)
Server = ${REPO_BASEURL}/\$arch
EOF

# Create a README for the repository
cat >"${OUTPUT_DIR}/README.md" <<'EOF'
# Agent Harbor Arch Linux Repository

This is the official Arch Linux repository for Agent Harbor.

## Quick Setup

```bash
# Import the GPG key
sudo pacman-key --recv-keys <KEY_ID>
sudo pacman-key --lsign-key <KEY_ID>

# Or import from URL
curl -fsSL https://arch.agent-harbor.com/gpg-key.asc | sudo pacman-key --add -
sudo pacman-key --lsign-key <KEY_ID>

# Add the repository to /etc/pacman.conf
cat << 'REPO' | sudo tee -a /etc/pacman.conf

[agent-harbor]
SigLevel = Required DatabaseOptional
Server = https://arch.agent-harbor.com/$arch
REPO

# Update and install
sudo pacman -Sy
sudo pacman -S agent-harbor
```

## Available Packages

Agent Harbor uses Nix bundlers to create fully self-contained packages. Each package
bundles ALL dependencies internally (including fuse3, glibc, etc.), making them
portable without requiring system packages.

### CLI Packages

| Package | Description | Use Case |
|---------|-------------|----------|
| `agent-harbor-fs` | FUSE filesystem host only | Minimal install for just the filesystem |
| `agent-harbor-cli` | CLI tools (ah, ah-fs-snapshots-daemon, sandbox-tools) | Development and automation |
| `agent-harbor` | Complete CLI suite (combined) | Recommended for most users |

### GUI Packages

| Package | Description | Use Case |
|---------|-------------|----------|
| `agent-harbor-gui` | Desktop application (Electron) | GUI users, works standalone or with CLI |

> **Note:** Unlike traditional Arch packages, these do NOT have inter-package
> dependencies. Each package is self-contained and can be installed independently.

### Install Options

```bash
# Complete CLI suite (recommended for most users)
sudo pacman -S agent-harbor

# Just CLI tools
sudo pacman -S agent-harbor-cli

# Just FUSE filesystem host
sudo pacman -S agent-harbor-fs

# Desktop GUI application
sudo pacman -S agent-harbor-gui
```

## Supported Distributions

- Arch Linux (rolling release)
- Manjaro
- EndeavourOS
- Other Arch-based distributions

## Architectures

- x86_64 (amd64)
- aarch64 (arm64)

## Verifying Package Signatures

All packages are GPG-signed. Pacman will automatically verify signatures
when `SigLevel = Required` is set.

To manually verify:

```bash
# Verify a package signature
gpg --verify agent-harbor-*.pkg.tar.zst.sig agent-harbor-*.pkg.tar.zst

# Verify database signature
gpg --verify agent-harbor.db.tar.gz.sig agent-harbor.db.tar.gz
```

## Updating

Once installed from the repository, Agent Harbor updates with pacman:

```bash
sudo pacman -Syu
```

## Uninstalling

```bash
sudo pacman -R agent-harbor
# Remove the repository section from /etc/pacman.conf
# Optionally remove the signing key:
# sudo pacman-key --delete <KEY_ID>
```

## Support

- GitHub Issues: https://github.com/agent-harbor/agent-harbor/issues
- Documentation: https://agent-harbor.com/docs
EOF

# Summary
echo ""
log_info "=== Arch Linux Repository Build Complete ==="
echo ""
echo "Repository location: ${OUTPUT_DIR}"
echo "Repository name: ${REPO_NAME}"
echo "Packages added: ${#PKG_FILES[@]}"
echo ""
echo "Repository structure:"
find "${OUTPUT_DIR}" -type f \( -name "*.pkg.tar.*" -o -name "*.db*" -o -name "*.files*" -o -name "*.asc" -o -name "*.conf" \) 2>/dev/null | head -25 | sed 's/^/  /'
echo ""

if [[ "${UNSIGNED}" == "true" ]]; then
  log_warn "Repository was built WITHOUT GPG signing (--unsigned)"
  log_warn "This is suitable for local testing only."
else
  echo "GPG signing: Enabled (${GPG_KEY_ID})"
  echo "Public key: ${OUTPUT_DIR}/gpg-key.asc"
fi

echo ""
echo "To test locally with Docker:"
echo "  ./scripts/verify-arch-repo.sh ${OUTPUT_DIR}"
echo ""
