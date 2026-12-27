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
# PACKAGE MODEL (nFPM packages; specs/Packaging.md § Linux Packaging)
# =============================================================================
#
# The repository serves the release's nFPM packages, each declaring its
# Debian dependencies (Depends):
#
#   Package                | Contents
#   -----------------------|---------------------------------------------------
#   agent-harbor           | The one Agent Harbor package: ah, oq, the snapshot
#                          | daemon, llm-api-proxy, ah-lib and the Electron app.
#                          | Depends on the two below at its own version.
#   agent-harbor-fs        | AgentHarborFS (agentharborfs-fuse, -daemon, shim)
#   agent-harbor-ai-tools  | codex, codex-acp, claude-code-acp
#
#   The desktop-automation stack (sway, wtype, grim, wf-recorder, ffmpeg,
#   tesseract-ocr), nodejs and chromium are Recommends: apt installs them
#   unless --no-install-recommends is given.
#
# The CLI-only agent-harbor-cli (up to v0.6.17) is retired, and electron-builder
# builds no Linux package besides the AppImage (BPP-M2p, PKG-AREQ10): the
# release's scripts/check-repo-package-names.py refuses an input that holds a
# package no packaging/nfpm/*.yaml declares, or two files of one name, version
# and architecture, before this script runs.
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
#   --keys-dir DIR            The trusted keys (default: packaging/keys)
#   --skip-signing            Skip GPG signing (for local testing)
#   -h, --help                Show this help message
#
# Signing keys (specs/Packaging.md § "The release key and its keyring
# package"): the script refuses to sign unless the key GPG_KEY_ID names is one
# of the trusted keys in --keys-dir. The repository root serves the keyring
# built from that directory, agent-harbor-archive-keyring.pgp (binary, the
# file `signed-by=` names on a host) and agent-harbor-archive-keyring.asc
# (armoured), and InRelease and Release.gpg are verified against it with gpgv
# before the script succeeds. scripts/lib/repo-signing-keys.sh has the rules.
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
#         a/agent-harbor/          Agent Harbor (CLI core and desktop app)
#           *.deb
#         a/agent-harbor-fs/       AgentHarborFS
#           *.deb
#         a/agent-harbor-ai-tools/ The bundled AI coding agents
#           *.deb
#     agent-harbor-archive-keyring.pgp  the trusted keys, a binary keyring
#     agent-harbor-archive-keyring.asc  the same keys, armoured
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

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
# shellcheck source=lib/repo-signing-keys.sh
source "${SCRIPT_DIR}/lib/repo-signing-keys.sh"

# Default values
INPUT_DIR="dist/packages"
OUTPUT_DIR="dist/apt-repo"
CODENAME="stable"
GPG_KEY_ID="${GPG_KEY_ID:-}"
KEYS_DIR="${REPO_DEFAULT_KEYS_DIR}"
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
  --keys-dir DIR            The trusted keys; signing with any other key is refused
                            (default: packaging/keys)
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
  --keys-dir)
    KEYS_DIR="$2"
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
  # Only a trusted key signs: hosts verify with the keyring of KEYS_DIR.
  if ! repo_require_trusted_signing_key "${KEYS_DIR}" "${GPG_KEY_ID}"; then
    log_error "Refusing to sign with ${GPG_KEY_ID}: it is not a trusted key in ${KEYS_DIR}"
    exit 1
  fi
  log_info "Using GPG key: ${GPG_KEY_ID} (trusted in ${KEYS_DIR})"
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

# Serve the trusted keys at the repository root, and check that what reprepro
# signed verifies against them alone: the keyring a host gets from the
# agent-harbor-archive-keyring package, not an export of the signing key.
if [[ "${SKIP_SIGNING}" == "false" ]]; then
  log_info "Writing the archive keyring of ${KEYS_DIR} to ${OUTPUT_DIR}"
  repo_write_served_keyring "${KEYS_DIR}" "${OUTPUT_DIR}"
  served_keyring="${OUTPUT_DIR}/${REPO_KEYRING_NAME}.pgp"
  dists="${OUTPUT_DIR}/dists/${CODENAME}"
  log_info "Verifying InRelease and Release.gpg against ${served_keyring}..."
  if ! repo_verify_signature "${served_keyring}" "${dists}/InRelease" ||
    ! repo_verify_signature "${served_keyring}" "${dists}/Release.gpg" "${dists}/Release"; then
    log_error "The repository's signatures do not verify against the archive keyring of ${KEYS_DIR}"
    exit 1
  fi
fi

# Create a README for the repository
cat >"${OUTPUT_DIR}/README.md" <<'EOF'
# Agent Harbor APT Repository

This is the official APT repository for Agent Harbor.

## Quick Setup

```bash
# Install the signing key
sudo curl -fsSL https://apt.agent-harbor.com/agent-harbor-archive-keyring.pgp -o /usr/share/keyrings/agent-harbor-archive-keyring.pgp
sudo chmod 0644 /usr/share/keyrings/agent-harbor-archive-keyring.pgp

# Add the repository (Ubuntu/Debian)
echo "deb [signed-by=/usr/share/keyrings/agent-harbor-archive-keyring.pgp] https://apt.agent-harbor.com stable main" | sudo tee /etc/apt/sources.list.d/agent-harbor.list

# Update and install
sudo apt update
sudo apt install agent-harbor-archive-keyring agent-harbor
```

## Available Packages

| Package | Contents | Use Case |
|---------|----------|----------|
| `agent-harbor` | `ah`, `oq`, the snapshot daemon, ah-lib and the desktop app | Agent Harbor: the package to install |
| `agent-harbor-fs` | AgentHarborFS (`agentharborfs-fuse`, `agentharborfs-daemon`) | Installed with `agent-harbor`; alone for filesystem mounts only |
| `agent-harbor-ai-tools` | `codex`, `codex-acp`, `claude-code-acp` | Installed with `agent-harbor` |

`agent-harbor` installs the other two at its own version. The CLI-only `agent-harbor-cli` of
v0.6.17 and earlier is retired.

### Install Options

```bash
# Agent Harbor (recommended)
sudo apt install agent-harbor

# On a host without a display, without the recommended desktop stack
sudo apt install --no-install-recommends agent-harbor

# AgentHarborFS alone
sudo apt install agent-harbor-fs
```

## Manual GPG Key Installation

If you prefer to verify the key manually:

```bash
# Download the key
curl -fsSL https://apt.agent-harbor.com/agent-harbor-archive-keyring.pgp -o agent-harbor-archive-keyring.pgp

# Compare the fingerprint with https://docs.agent-harbor.com/getting-started/installation
gpg --show-keys agent-harbor-archive-keyring.pgp

# Install the key
sudo install -m 0644 agent-harbor-archive-keyring.pgp /usr/share/keyrings/agent-harbor-archive-keyring.pgp
```

## Supported Distributions

- Ubuntu 22.04 LTS (Jammy Jellyfish)
- Ubuntu 24.04 LTS (Noble Numbat)
- Debian 12 (Bookworm)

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
  echo "Archive keyring: ${OUTPUT_DIR}/${REPO_KEYRING_NAME}.pgp (and .asc)"
fi

echo ""
echo "To test locally with Docker:"
echo "  ./scripts/verify-apt-repo.sh ${OUTPUT_DIR}"
echo ""
