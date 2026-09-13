#!/usr/bin/env bash
# Copyright 2025 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# Build an Alpine APK repository from .apk packages.
#
# This script generates a complete Alpine repository structure that can be
# hosted on any static file server (Cloudflare Pages, R2, S3, nginx, etc.).
# The repository follows Alpine Linux repository conventions and can be
# signed with RSA keys for package authenticity verification.
#
# =============================================================================
# PACKAGE MODEL (Nix Bundler Approach)
# =============================================================================
#
# Agent Harbor uses NixOS bundlers to create self-contained .apk packages.
# Each package bundles ALL dependencies from the Nix store, making them
# fully portable across Linux distributions without requiring system packages.
#
# This differs from traditional Alpine packaging where packages declare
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
# The script automatically discovers and includes all .apk files found in
# the input directory, regardless of package name. All packages will be
# available in the same repository for user convenience.
#
# Usage:
#   ./scripts/build-alpine-repo.sh [OPTIONS]
#
# Options:
#   -i, --input-dir DIR       Directory containing .apk files (default: dist/packages)
#   -o, --output-dir DIR      Output directory for repository (default: dist/apk-repo)
#   -v, --alpine-version VER  Alpine version for repository (default: v3.19)
#   -k, --rsa-key PATH        RSA private key for signing (default: $APK_RSA_KEY env var)
#   --unsigned                Skip signing (for local testing)
#   -h, --help                Show this help message
#
# Environment Variables:
#   APK_RSA_KEY               Path to RSA private key file for signing
#   APK_RSA_KEY_CONTENT       RSA private key content (alternative to file)
#
# Prerequisites:
#   - apk-tools (available in Nix devshell or Alpine)
#   - openssl (for key generation and signing)
#   - .apk files must exist in the input directory
#
# Repository Structure (output):
#   dist/apk-repo/
#     v3.19/                    Alpine version
#       main/                   Repository component
#         x86_64/               Architecture directory
#           APKINDEX.tar.gz     Package index (signed if key provided)
#           *.apk               APK packages
#         aarch64/              ARM64 architecture
#           APKINDEX.tar.gz
#           *.apk
#     keys/                     Public keys directory
#       agent-harbor.rsa.pub    Public RSA key
#     README.md                 Repository documentation
#
# Example:
#   # Build repository with RSA signing
#   APK_RSA_KEY=/path/to/key.rsa ./scripts/build-alpine-repo.sh -i dist/packages
#
#   # Build repository without signing (local testing)
#   ./scripts/build-alpine-repo.sh --unsigned
#
# References:
#   - https://wiki.alpinelinux.org/wiki/Apk_spec
#   - https://wiki.alpinelinux.org/wiki/Creating_an_Alpine_package
#   - https://wiki.alpinelinux.org/wiki/Alpine_local_backup#Repository

set -euo pipefail

# Default values
INPUT_DIR="dist/packages"
OUTPUT_DIR="dist/apk-repo"
ALPINE_VERSION="v3.19"
RSA_KEY="${APK_RSA_KEY:-}"
UNSIGNED=false
REPO_PATH="" # If empty, uses ${ALPINE_VERSION}/main; can be overridden for test repos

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

Build an Alpine APK repository from .apk packages.

Options:
  -i, --input-dir DIR       Directory containing .apk files (default: dist/packages)
  -o, --output-dir DIR      Output directory for repository (default: dist/apk-repo)
  -v, --alpine-version VER  Alpine version (default: v3.19)
  -k, --rsa-key PATH        RSA private key for signing
  --unsigned                Skip signing (for local testing)
  --repo-path PATH          Repository path structure (default: \${ALPINE_VERSION}/main)
                            Use 'packages/main' for install.sh test compatibility
  -h, --help                Show this help message

Environment Variables:
  APK_RSA_KEY               Path to RSA private key file
  APK_RSA_KEY_CONTENT       RSA private key content (base64)

Example:
  APK_RSA_KEY=/path/to/key.rsa $0 -i dist/packages -o dist/apk-repo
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
  -v | --alpine-version)
    ALPINE_VERSION="$2"
    shift 2
    ;;
  -k | --rsa-key)
    RSA_KEY="$2"
    shift 2
    ;;
  --unsigned)
    UNSIGNED=true
    shift
    ;;
  --repo-path)
    REPO_PATH="$2"
    shift 2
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

# Find .apk files
APK_FILES=()
while IFS= read -r -d '' file; do
  APK_FILES+=("$file")
done < <(find "${INPUT_DIR}" -maxdepth 1 -name "*.apk" -type f -print0 2>/dev/null)

if [[ ${#APK_FILES[@]} -eq 0 ]]; then
  log_error "No .apk files found in ${INPUT_DIR}"
  exit 1
fi

log_info "Found ${#APK_FILES[@]} .apk file(s) in ${INPUT_DIR}"

# Validate RSA key if signing is enabled
if [[ "${UNSIGNED}" == "false" ]]; then
  # Check for key from environment content (CI use case)
  if [[ -n "${APK_RSA_KEY_CONTENT:-}" ]] && [[ -z "${RSA_KEY}" ]]; then
    log_info "Using RSA key from APK_RSA_KEY_CONTENT environment variable"
    RSA_KEY_TMP=$(mktemp)
    echo "${APK_RSA_KEY_CONTENT}" | base64 -d >"${RSA_KEY_TMP}"
    RSA_KEY="${RSA_KEY_TMP}"
    trap 'rm -f "${RSA_KEY_TMP}"' EXIT
  fi

  if [[ -z "${RSA_KEY}" ]]; then
    log_error "RSA key not specified. Either set APK_RSA_KEY, use --rsa-key, or use --unsigned"
    exit 1
  fi

  if [[ ! -f "${RSA_KEY}" ]]; then
    log_error "RSA key file not found: ${RSA_KEY}"
    exit 1
  fi

  log_info "Using RSA key: ${RSA_KEY}"
fi

# Check for required tools
# apk-tools provides `apk index` command
# If not available, we will use a fallback approach
HAVE_APK_TOOLS=false
if command -v apk >/dev/null 2>&1; then
  HAVE_APK_TOOLS=true
  log_info "Using apk-tools for index generation"
else
  log_warn "apk-tools not found - will generate index manually with tar"
  # Ensure we have tar and gzip
  if ! command -v tar >/dev/null 2>&1; then
    log_error "tar not found. Please install tar."
    exit 1
  fi
fi

# Check for openssl (needed for signing)
if [[ "${UNSIGNED}" == "false" ]] && ! command -v openssl >/dev/null 2>&1; then
  log_error "openssl not found. Please install it or use --unsigned"
  exit 1
fi

# Group packages by architecture
# Alpine APK filenames follow: package-version-release.apk
# We need to check the Architecture field from each package
declare -A ARCH_PACKAGES

for apk_file in "${APK_FILES[@]}"; do
  # Extract architecture from package metadata
  # APK files are gzipped tarballs with a .PKGINFO file
  ARCH=$(tar -xzf "${apk_file}" -O .PKGINFO 2>/dev/null | grep "^arch = " | cut -d' ' -f3 || echo "x86_64")

  # Normalize architecture names
  case "${ARCH}" in
  x86_64 | amd64)
    ARCH="x86_64"
    ;;
  aarch64 | arm64)
    ARCH="aarch64"
    ;;
  noarch)
    # noarch packages go in all architecture directories
    ARCH="noarch"
    ;;
  *)
    log_warn "Unknown architecture '${ARCH}' for $(basename "${apk_file}"), defaulting to x86_64"
    ARCH="x86_64"
    ;;
  esac

  # Add to architecture group
  if [[ -z "${ARCH_PACKAGES[$ARCH]:-}" ]]; then
    ARCH_PACKAGES[$ARCH]="${apk_file}"
  else
    ARCH_PACKAGES[$ARCH]="${ARCH_PACKAGES[$ARCH]}:${apk_file}"
  fi

  log_info "  $(basename "${apk_file}"): ${ARCH}"
done

# Set default repo path if not specified
if [[ -z "${REPO_PATH}" ]]; then
  REPO_PATH="${ALPINE_VERSION}/main"
fi

# Create output directory structure
log_info "Creating repository structure in ${OUTPUT_DIR}"
log_info "Repository path: ${REPO_PATH}"
mkdir -p "${OUTPUT_DIR}/${REPO_PATH}"
mkdir -p "${OUTPUT_DIR}/keys"

# Process each architecture
for ARCH in "${!ARCH_PACKAGES[@]}"; do
  if [[ "${ARCH}" == "noarch" ]]; then
    # noarch packages should be copied to all architectures
    # For now, we put them in x86_64
    TARGET_ARCH="x86_64"
  else
    TARGET_ARCH="${ARCH}"
  fi

  ARCH_DIR="${OUTPUT_DIR}/${REPO_PATH}/${TARGET_ARCH}"
  mkdir -p "${ARCH_DIR}"

  log_info "Processing ${TARGET_ARCH} packages..."

  # Copy packages to architecture directory
  # Alpine APK expects filenames in the format: {name}-{version}.apk
  # But nfpm generates: {name}_{version}_{arch}.apk
  # We need to rename during copy to match Alpine's expected naming
  IFS=':' read -ra FILES <<<"${ARCH_PACKAGES[$ARCH]}"
  for apk_file in "${FILES[@]}"; do
    # Extract package name and version from .PKGINFO inside the APK
    PKGINFO=$(tar -xzf "${apk_file}" -O .PKGINFO 2>/dev/null || true)
    PKG_NAME=$(echo "${PKGINFO}" | grep "^pkgname = " | cut -d' ' -f3)
    PKG_VER=$(echo "${PKGINFO}" | grep "^pkgver = " | cut -d' ' -f3)

    if [[ -n "${PKG_NAME}" ]] && [[ -n "${PKG_VER}" ]]; then
      # Use Alpine's expected naming convention: {name}-{version}.apk
      DEST_NAME="${PKG_NAME}-${PKG_VER}.apk"
      log_info "  Copying: $(basename "${apk_file}") -> ${DEST_NAME}"
      cp "${apk_file}" "${ARCH_DIR}/${DEST_NAME}"
    else
      # Fallback: copy as-is if we can't extract metadata
      log_warn "  Could not extract metadata from $(basename "${apk_file}"), copying as-is"
      cp "${apk_file}" "${ARCH_DIR}/"
    fi
  done
done

# Also copy noarch packages to aarch64 if we have aarch64 packages
if [[ -n "${ARCH_PACKAGES[noarch]:-}" ]] && [[ -n "${ARCH_PACKAGES[aarch64]:-}" ]]; then
  AARCH64_DIR="${OUTPUT_DIR}/${REPO_PATH}/aarch64"
  mkdir -p "${AARCH64_DIR}"
  IFS=':' read -ra FILES <<<"${ARCH_PACKAGES[noarch]}"
  for apk_file in "${FILES[@]}"; do
    # Extract package name and version for proper naming
    PKGINFO=$(tar -xzf "${apk_file}" -O .PKGINFO 2>/dev/null || true)
    PKG_NAME=$(echo "${PKGINFO}" | grep "^pkgname = " | cut -d' ' -f3)
    PKG_VER=$(echo "${PKGINFO}" | grep "^pkgver = " | cut -d' ' -f3)

    if [[ -n "${PKG_NAME}" ]] && [[ -n "${PKG_VER}" ]]; then
      DEST_NAME="${PKG_NAME}-${PKG_VER}.apk"
      cp "${apk_file}" "${AARCH64_DIR}/${DEST_NAME}"
    else
      cp "${apk_file}" "${AARCH64_DIR}/"
    fi
  done
fi

# Generate APKINDEX for each architecture directory
for ARCH_DIR in "${OUTPUT_DIR}/${REPO_PATH}"/*/; do
  if [[ ! -d "${ARCH_DIR}" ]]; then
    continue
  fi

  ARCH=$(basename "${ARCH_DIR}")
  log_info "Generating APKINDEX for ${ARCH}..."

  # Generate the index
  if [[ "${HAVE_APK_TOOLS}" == "true" ]]; then
    # Use apk-tools native index generation
    # Note: apk index requires the packages to be in the current directory or uses absolute paths
    # --allow-untrusted is needed because nfpm-built packages may have embedded signatures
    # that are not trusted by the apk tools in the build environment
    (
      cd "${ARCH_DIR}"
      apk index --allow-untrusted -o APKINDEX.unsigned.tar.gz ./*.apk
    )
  else
    # Manual index generation using tar
    # APKINDEX format: plain text file with package metadata blocks separated by blank lines
    # Then gzipped and tarred as APKINDEX.tar.gz
    log_info "  Generating index manually..."

    APKINDEX_FILE="${ARCH_DIR}/APKINDEX"
    : >"${APKINDEX_FILE}"

    for apk_file in "${ARCH_DIR}"/*.apk; do
      if [[ ! -f "${apk_file}" ]]; then
        continue
      fi

      # Extract PKGINFO from package
      PKGINFO=$(tar -xzf "${apk_file}" -O .PKGINFO 2>/dev/null || true)

      if [[ -z "${PKGINFO}" ]]; then
        log_warn "  Could not extract .PKGINFO from $(basename "${apk_file}")"
        continue
      fi

      # Get checksum (SHA1) of the package
      CHECKSUM=$(sha1sum "${apk_file}" | cut -d' ' -f1)

      # Get file size
      SIZE=$(stat -c%s "${apk_file}")

      # Convert PKGINFO to APKINDEX format
      # APKINDEX uses single-letter prefixes:
      # C: checksum, P: package name, V: version, A: architecture
      # S: installed size, I: installed size, T: description
      # U: URL, L: license, o: origin, m: maintainer
      # t: timestamp, c: commit, D: depends, p: provides
      {
        # Checksum (Q: is for old-style, C: is for new-style SHA256)
        echo "C:Q1${CHECKSUM}"

        # Parse PKGINFO and convert to APKINDEX format
        PKG_NAME=$(echo "${PKGINFO}" | grep "^pkgname = " | cut -d' ' -f3)
        PKG_VER=$(echo "${PKGINFO}" | grep "^pkgver = " | cut -d' ' -f3)
        PKG_ARCH=$(echo "${PKGINFO}" | grep "^arch = " | cut -d' ' -f3)
        PKG_DESC=$(echo "${PKGINFO}" | grep "^pkgdesc = " | cut -d' ' -f3-)
        PKG_URL=$(echo "${PKGINFO}" | grep "^url = " | cut -d' ' -f3)
        PKG_LICENSE=$(echo "${PKGINFO}" | grep "^license = " | cut -d' ' -f3)
        PKG_SIZE=$(echo "${PKGINFO}" | grep "^size = " | cut -d' ' -f3)
        PKG_DEPENDS=$(echo "${PKGINFO}" | grep "^depend = " | cut -d' ' -f3 | tr '\n' ' ')
        PKG_PROVIDES=$(echo "${PKGINFO}" | grep "^provides = " | cut -d' ' -f3 | tr '\n' ' ')

        echo "P:${PKG_NAME:-unknown}"
        echo "V:${PKG_VER:-0}"
        echo "A:${PKG_ARCH:-x86_64}"
        echo "S:${SIZE}"
        echo "I:${PKG_SIZE:-${SIZE}}"
        [[ -n "${PKG_DESC}" ]] && echo "T:${PKG_DESC}"
        [[ -n "${PKG_URL}" ]] && echo "U:${PKG_URL}"
        [[ -n "${PKG_LICENSE}" ]] && echo "L:${PKG_LICENSE}"
        [[ -n "${PKG_DEPENDS}" ]] && echo "D:${PKG_DEPENDS}"
        [[ -n "${PKG_PROVIDES}" ]] && echo "p:${PKG_PROVIDES}"

        # Empty line to separate packages
        echo ""
      } >>"${APKINDEX_FILE}"
    done

    # Create the tarball
    (
      cd "${ARCH_DIR}"
      tar -czf APKINDEX.unsigned.tar.gz APKINDEX
      rm -f APKINDEX
    )
  fi

  # Sign the index if signing is enabled
  if [[ "${UNSIGNED}" == "false" ]]; then
    log_info "  Signing APKINDEX..."

    # Sign with RSA key using abuild-sign if available, otherwise openssl
    if command -v abuild-sign >/dev/null 2>&1; then
      # abuild-sign is the standard Alpine signing tool
      abuild-sign -k "${RSA_KEY}" "${ARCH_DIR}/APKINDEX.unsigned.tar.gz"
      mv "${ARCH_DIR}/APKINDEX.unsigned.tar.gz" "${ARCH_DIR}/APKINDEX.tar.gz"
    else
      # Manual signing with openssl
      # APK signature format: .SIGN.RSA.<keyname>.rsa.pub prepended to tar
      KEY_NAME=$(basename "${RSA_KEY}" .rsa)
      KEY_NAME="${KEY_NAME:-agent-harbor}"

      # Create signature file
      openssl dgst -sha1 -sign "${RSA_KEY}" \
        -out "${ARCH_DIR}/.SIGN.RSA.${KEY_NAME}.rsa.pub" \
        "${ARCH_DIR}/APKINDEX.unsigned.tar.gz"

      # Create signed tarball: signature file + unsigned tarball content
      # The signature goes in a separate control section
      (
        cd "${ARCH_DIR}"
        # Extract the unsigned tarball
        gunzip -c APKINDEX.unsigned.tar.gz >APKINDEX.unsigned.tar

        # Create a new tarball with the signature prepended
        tar -cf APKINDEX.tar ".SIGN.RSA.${KEY_NAME}.rsa.pub"
        cat APKINDEX.unsigned.tar >>APKINDEX.tar
        gzip -9 APKINDEX.tar
        mv APKINDEX.tar.gz APKINDEX.tar.gz.new

        # Clean up
        rm -f APKINDEX.unsigned.tar APKINDEX.unsigned.tar.gz ".SIGN.RSA.${KEY_NAME}.rsa.pub"
        mv APKINDEX.tar.gz.new APKINDEX.tar.gz
      )
    fi
  else
    # Just rename the unsigned index
    mv "${ARCH_DIR}/APKINDEX.unsigned.tar.gz" "${ARCH_DIR}/APKINDEX.tar.gz"
  fi

  log_info "  APKINDEX created: ${ARCH_DIR}/APKINDEX.tar.gz"
done

# Export the public RSA key for users to import
if [[ "${UNSIGNED}" == "false" ]]; then
  log_info "Exporting public RSA key..."
  KEY_NAME=$(basename "${RSA_KEY}" .rsa)
  KEY_NAME="${KEY_NAME:-agent-harbor}"
  openssl rsa -in "${RSA_KEY}" -pubout -out "${OUTPUT_DIR}/keys/${KEY_NAME}.rsa.pub" 2>/dev/null
  log_info "Public key exported to ${OUTPUT_DIR}/keys/${KEY_NAME}.rsa.pub"
fi

# Create a README for the repository
cat >"${OUTPUT_DIR}/README.md" <<'EOF'
# Agent Harbor Alpine Repository

This is the official Alpine APK repository for Agent Harbor.

## Quick Setup

```bash
# Download and install the public key
wget -O /etc/apk/keys/agent-harbor.rsa.pub https://apk.agent-harbor.com/keys/agent-harbor.rsa.pub

# Add the repository (Alpine 3.19)
echo "https://apk.agent-harbor.com/v3.19/main" >> /etc/apk/repositories

# Update and install
apk update
apk add agent-harbor
```

## Available Packages

Agent Harbor uses Nix bundlers to create fully self-contained packages. Each package
bundles ALL dependencies internally (including fuse3, musl, etc.), making them
portable across Alpine Linux versions without requiring system packages.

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

> **Note:** Unlike traditional Alpine packages, these do NOT have inter-package
> dependencies. Each package is self-contained and can be installed independently.

### Install Options

```bash
# Complete CLI suite (recommended for most users)
apk add agent-harbor

# Just CLI tools
apk add agent-harbor-cli

# Just FUSE filesystem host
apk add agent-harbor-fs

# Desktop GUI application
apk add agent-harbor-gui
```

## Supported Versions

- Alpine Linux 3.19
- Alpine Linux 3.20 (edge)

## Architectures

- x86_64 (amd64)
- aarch64 (arm64)

## Manual Key Installation

If you prefer to verify the key manually:

```bash
# Download the key
wget https://apk.agent-harbor.com/keys/agent-harbor.rsa.pub

# Verify the key (check against published fingerprint)
openssl rsa -pubin -in agent-harbor.rsa.pub -text -noout

# Install the key
sudo cp agent-harbor.rsa.pub /etc/apk/keys/
```

## Updating

Once installed from the repository, Agent Harbor updates automatically with apk:

```bash
apk update && apk upgrade
```

## Uninstalling

```bash
apk del agent-harbor
rm /etc/apk/keys/agent-harbor.rsa.pub
# Remove the repository line from /etc/apk/repositories
```

## Support

- GitHub Issues: https://github.com/agent-harbor/agent-harbor/issues
- Documentation: https://agent-harbor.com/docs
EOF

# Summary
echo ""
log_info "=== Alpine APK Repository Build Complete ==="
echo ""
echo "Repository location: ${OUTPUT_DIR}"
echo "Alpine version: ${ALPINE_VERSION}"
echo "Packages added: ${#APK_FILES[@]}"
echo ""
echo "Repository structure:"
find "${OUTPUT_DIR}" -type f \( -name "*.apk" -o -name "APKINDEX.tar.gz" -o -name "*.rsa.pub" \) 2>/dev/null | head -20 | sed 's/^/  /'
echo ""

if [[ "${UNSIGNED}" == "true" ]]; then
  log_warn "Repository was built WITHOUT RSA signing (--unsigned)"
  log_warn "This is suitable for local testing only."
else
  echo "RSA signing: Enabled"
  echo "Public key: ${OUTPUT_DIR}/keys/"
fi

echo ""
echo "To test locally with Docker:"
echo "  ./scripts/verify-alpine-repo.sh ${OUTPUT_DIR}"
echo ""
