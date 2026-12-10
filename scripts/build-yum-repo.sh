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
# PACKAGE MODEL (nFPM packages; specs/Packaging.md § Linux Packaging)
# =============================================================================
#
# The repository serves the release's nFPM packages, each declaring its
# RPM dependencies (Requires):
#
#   Package                | Contents
#   -----------------------|---------------------------------------------------
#   agent-harbor           | The one Agent Harbor package: ah, oq, the snapshot
#                          | daemon, llm-api-proxy, ah-lib and the Electron app.
#                          | Depends on the two below at its own version.
#   agent-harbor-fs        | AgentHarborFS (agentharborfs-fuse, -daemon, shim)
#   agent-harbor-ai-tools  | codex, codex-acp, claude-code-acp
#
#   The desktop-automation stack (sway, wtype, grim, wf-recorder, ffmpeg-free,
#   tesseract), nodejs and chromium are weak dependencies (Recommends): dnf
#   installs them unless install_weak_deps=False.
#
# The CLI-only agent-harbor-cli (up to v0.6.17) is retired, and electron-builder
# builds no Linux package besides the AppImage (BPP-M2p, PKG-AREQ10): the
# release's scripts/check-repo-package-names.py refuses an input that holds a
# package no packaging/nfpm/*.yaml declares, or two files of one name, version
# and architecture, before this script runs.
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
#       agent-harbor*.rpm         agent-harbor, agent-harbor-fs, agent-harbor-ai-tools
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

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"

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

# Sign each package, then refuse the build unless every one verifies against
# the public key this repository publishes (specs/Packaging.md § "RPM package
# signatures"). This runs before createrepo_c, so the checksums in
# primary.xml are those of the signed files. SHA-256, because RHEL 9 rejects
# SHA-1 signatures. rpmsign asks gpg-agent for the passphrase, which the
# release job presets (GPG_PASSPHRASE) as it does for reprepro.
if [[ "${SKIP_SIGNING}" == "false" ]]; then
  log_info "Exporting public GPG key to ${OUTPUT_DIR}/gpg-key.asc"
  gpg --armor --export "${GPG_KEY_ID}" >"${OUTPUT_DIR}/gpg-key.asc"

  log_info "Signing packages with ${GPG_KEY_ID}..."
  for rpm_file in "${OUTPUT_DIR}"/packages/*.rpm; do
    log_info "  Signing: $(basename "${rpm_file}")"
    rpmsign --addsign \
      --define "_gpg_name ${GPG_KEY_ID}" \
      --define "_gpg_digest_algo sha256" \
      "${rpm_file}"
  done

  log_info "Verifying package signatures against ${OUTPUT_DIR}/gpg-key.asc..."
  "${SCRIPT_DIR}/check-rpm-signatures.sh" "${OUTPUT_DIR}/gpg-key.asc" "${OUTPUT_DIR}"/packages/*.rpm
fi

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
fi

# A signed repository checks both its metadata and each package; an unsigned
# local test repository (--skip-signing) can pass neither check.
if [[ "${SKIP_SIGNING}" == "false" ]]; then
  GPG_CHECK=1
else
  GPG_CHECK=0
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
# gpgcheck verifies each package's own signature, repo_gpgcheck the signature
# of the repository metadata (repodata/repomd.xml.asc). Both are made with the
# key at gpgkey=; import it first with
#   sudo rpm --import ${REPO_BASEURL}/gpg-key.asc
gpgcheck=${GPG_CHECK}
repo_gpgcheck=${GPG_CHECK}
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
sudo dnf install agent-harbor

# On a host without a display, without the recommended desktop stack
sudo dnf install --setopt=install_weak_deps=False agent-harbor

# AgentHarborFS alone
sudo dnf install agent-harbor-fs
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
gpgcheck=1
repo_gpgcheck=1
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
rpm -K agent-harbor-*.rpm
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
