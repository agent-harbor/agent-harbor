#!/usr/bin/env bash
# Copyright 2025 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# Build an Arch Linux repository from .pkg.tar.zst packages using repo-add.
#
# This script generates a complete Arch Linux repository structure that can be
# hosted on any static file server (Cloudflare Pages, R2, S3, nginx, etc.).
# The repository follows Arch Linux repository conventions and is signed with
# the release key (specs/Packaging.md § "Signed Arch and Alpine
# repositories"; metacraft-dev-guidelines policies/package-repository-keys.md
# § 4.1):
#
#   - only a key in the trusted keys directory (--keys-dir, default
#     packaging/keys/) signs: GPG_KEY_ID must name one, or nothing is built;
#   - each package gets a detached signature, <package>.sig, served beside it;
#   - the database is signed with `repo-add --sign`, and agent-harbor.db.sig
#     and agent-harbor.files.sig are written as real files: repo-add makes
#     them symlinks, and the upload skips symlinks;
#   - every signature is then checked with gpgv against the keyring built
#     from the keys directory, the keys agent-harbor-keyring installs, and a
#     missing or failing one stops the build;
#   - the root serves that keyring as agent-harbor-archive-keyring.asc, the
#     file the install script checks against its pinned fingerprints.
#
# There is no unsigned mode: the install script requires signatures
# (SigLevel = Required DatabaseRequired), and the tests sign their
# repositories with a throwaway key (scripts/build-test-repos.sh).
#
# =============================================================================
# PACKAGE MODEL (nFPM packages; specs/Packaging.md § Linux Packaging)
# =============================================================================
#
# The repository serves the release's nFPM packages, each declaring its
# Arch dependencies (depends):
#
#   Package                | Contents
#   -----------------------|---------------------------------------------------
#   agent-harbor           | The one Agent Harbor package: ah, oq, the snapshot
#                          | daemon, llm-api-proxy, ah-lib and the Electron app.
#                          | Depends on the two below at its own version.
#   agent-harbor-fs        | AgentHarborFS (agentharborfs-fuse, -daemon, shim)
#   agent-harbor-ai-tools  | codex, codex-acp, claude-code-acp
#   agent-harbor-keyring   | the keys the repository is signed with (`any`)
#
#   pacman has no optional dependencies that nFPM can write, so the
#   desktop-automation stack, nodejs and chromium are hard dependencies here.
#
# The CLI-only agent-harbor-cli (up to v0.6.17) is retired, and electron-builder
# builds no Linux package besides the AppImage (BPP-M2p, PKG-AREQ10): the
# release's scripts/check-repo-package-names.py refuses an input that holds a
# package no packaging/nfpm/*.yaml declares, or two files of one name, version
# and architecture, before this script runs.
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
#   --keys-dir DIR            The trusted keys (default: packaging/keys)
#   -h, --help                Show this help message
#
# Environment Variables:
#   GPG_KEY_ID                GPG key fingerprint or ID for signing packages (required)
#   GPG_PASSPHRASE            Optional GPG passphrase (if key requires it)
#
# Prerequisites:
#   - pacman (repo-add command, available in Arch or via package)
#   - gnupg (for signing, and gpgv for the check)
#   - python3 (scripts/archive_keyring.py)
#   - .pkg.tar.zst files must exist in the input directory
#
# Repository Structure (output):
#   dist/arch-repo/
#     x86_64/                     Architecture directory
#       agent-harbor.db           Repository database, the file pacman fetches
#                                 (a copy of agent-harbor.db.tar.gz, not repo-add's symlink)
#       agent-harbor.db.sig       its signature, a regular file
#       agent-harbor.db.tar.gz    Repository database
#       agent-harbor.db.tar.gz.sig its signature
#       agent-harbor.files        Files database, a copy of agent-harbor.files.tar.gz
#       agent-harbor.files.sig    its signature, a regular file
#       agent-harbor.files.tar.gz Files database
#       agent-harbor.files.tar.gz.sig its signature
#       *.pkg.tar.zst             Package files
#       *.pkg.tar.zst.sig         Package signatures
#     agent-harbor-archive-keyring.asc  the trusted keys, armoured
#     agent-harbor.conf           Pacman repository configuration
#     README.md                   Repository documentation
#
# Example:
#   GPG_KEY_ID=<fingerprint> ./scripts/build-arch-repo.sh -i dist/packages -o dist/arch-repo
#
# References:
#   - https://wiki.archlinux.org/title/Pacman/Tips_and_tricks#Custom_local_repository
#   - https://man.archlinux.org/man/repo-add.8
#   - https://wiki.archlinux.org/title/DeveloperWiki:Package_signing

set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
# shellcheck source=lib/repo-signing-keys.sh
source "${SCRIPT_DIR}/lib/repo-signing-keys.sh"

# Default values
INPUT_DIR="dist/packages"
OUTPUT_DIR="dist/arch-repo"
REPO_NAME="agent-harbor"
GPG_KEY_ID="${GPG_KEY_ID:-}"
KEYS_DIR="${REPO_DEFAULT_KEYS_DIR}"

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
  --keys-dir DIR            The trusted keys; signing with any other key is refused
                            (default: packaging/keys)
  -h, --help                Show this help message

Environment Variables:
  GPG_KEY_ID                GPG key fingerprint or ID for signing (required)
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
  --keys-dir)
    KEYS_DIR="$2"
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

# The signing key: required, and only a trusted one. Hosts verify with the
# keyring of KEYS_DIR (agent-harbor-keyring).
if [[ -z "${GPG_KEY_ID}" ]]; then
  log_error "GPG_KEY_ID not set: set the environment variable or use --gpg-key-id (the repository is always signed)"
  exit 1
fi
if ! repo_require_trusted_signing_key "${KEYS_DIR}" "${GPG_KEY_ID}"; then
  log_error "Refusing to sign with ${GPG_KEY_ID}: it is not a trusted key in ${KEYS_DIR}"
  exit 1
fi
log_info "Using GPG key: ${GPG_KEY_ID} (trusted in ${KEYS_DIR})"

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

# 'any' packages (agent-harbor-keyring) go into the directory of every
# architecture the input has packages for, x86_64 when it has none: a
# directory holding only them would be an architecture the repository does
# not otherwise serve.
ANY_TARGETS=()
for ARCH in "${!ARCH_PACKAGES[@]}"; do
  [[ "${ARCH}" == "any" ]] || ANY_TARGETS+=("${ARCH}")
done
[[ ${#ANY_TARGETS[@]} -gt 0 ]] || ANY_TARGETS=("x86_64")

# Process each architecture
for ARCH in "${!ARCH_PACKAGES[@]}"; do
  if [[ "${ARCH}" == "any" ]]; then
    TARGET_ARCHS=("${ANY_TARGETS[@]}")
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

      # A detached binary signature beside the package; pacman always
      # downloads it (pacman.conf(5), SigLevel).
      DEST_FILE="${ARCH_DIR}/$(basename "${pkg_file}")"
      log_info "  Signing: $(basename "${pkg_file}")"
      gpg --batch --yes \
        --local-user "${GPG_KEY_ID}" \
        --detach-sign \
        --output "${DEST_FILE}.sig" \
        "${DEST_FILE}"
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

  # repo-add signs the database (and the files database) with the key.
  REPO_ADD_ARGS=("--sign" "--key" "${GPG_KEY_ID}")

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
    for file in "${REPO_NAME}.db" "${REPO_NAME}.db.sig" "${REPO_NAME}.files" "${REPO_NAME}.files.sig"; do
      if [[ ! -f "${file}" || -L "${file}" ]]; then
        log_error "${ARCH_DIR}${file} is missing or not a regular file"
        exit 1
      fi
    done
  )

  log_info "  Database created: ${ARCH_DIR}/${REPO_NAME}.db.tar.gz"
done

# Serve the trusted keys at the repository root as the armoured keyring the
# install script checks (agent-harbor-archive-keyring.asc), and check every
# signature against the keyring built from them alone: what a host trusts
# once agent-harbor-keyring is installed, never an export of the signing key.
CHECK_KEYRING_DIR="$(mktemp -d)"
trap 'rm -rf "${CHECK_KEYRING_DIR:?}"' EXIT
repo_write_served_keyring "${KEYS_DIR}" "${CHECK_KEYRING_DIR}"
cp "${CHECK_KEYRING_DIR}/${REPO_KEYRING_NAME}.asc" "${OUTPUT_DIR}/${REPO_KEYRING_NAME}.asc"
rm -f "${OUTPUT_DIR:?}/gpg-key.asc" "${OUTPUT_DIR:?}/${REPO_KEYRING_NAME}.pgp"
CHECK_KEYRING="${CHECK_KEYRING_DIR}/${REPO_KEYRING_NAME}.pgp"
log_info "Verifying every signature against the archive keyring of ${KEYS_DIR}..."
for ARCH_DIR in "${OUTPUT_DIR}"/*/; do
  [[ -d "${ARCH_DIR}" ]] || continue
  shopt -s nullglob
  SIGNED_FILES=("${ARCH_DIR}"*.pkg.tar.zst "${ARCH_DIR}"*.pkg.tar.xz "${ARCH_DIR}${REPO_NAME}.db" "${ARCH_DIR}${REPO_NAME}.files")
  shopt -u nullglob
  for signed in "${SIGNED_FILES[@]}"; do
    if [[ ! -f "${signed}.sig" ]] || ! repo_verify_signature "${CHECK_KEYRING}" "${signed}.sig" "${signed}" >/dev/null; then
      log_error "${signed}: its signature is missing or does not verify against the archive keyring of ${KEYS_DIR}"
      exit 1
    fi
  done
done

# Create a pacman.conf snippet for the repository: signatures required for
# the database and the packages (Arch's default for a section is
# `Required DatabaseOptional`; pacman.conf(5)).
cat >"${OUTPUT_DIR}/${REPO_NAME}.conf" <<EOF
# Agent Harbor Arch Linux Repository
# Add this to /etc/pacman.conf, after adding the keys
# (agent-harbor-archive-keyring.asc) to pacman's keyring.

[${REPO_NAME}]
SigLevel = Required DatabaseRequired
Server = ${REPO_BASEURL}/\$arch
EOF

# Create a README for the repository
cat >"${OUTPUT_DIR}/README.md" <<'EOF'
# Agent Harbor Arch Linux Repository

This is the official Arch Linux repository for Agent Harbor.

## Quick Setup

The install script does this, and checks the keys against the fingerprints it
pins before trusting them:

```bash
curl -fsSL https://install.agent-harbor.com | sh
```

By hand:

```bash
# Add the repository's keys to pacman's keyring, and trust each one after
# checking its fingerprint
curl -fsSL https://arch.agent-harbor.com/agent-harbor-archive-keyring.asc -o agent-harbor-keys.asc
gpg --show-keys agent-harbor-keys.asc
sudo pacman-key --init
sudo pacman-key --add agent-harbor-keys.asc
sudo pacman-key --lsign-key <FINGERPRINT>

# Add the repository to /etc/pacman.conf
cat << 'REPO' | sudo tee -a /etc/pacman.conf

[agent-harbor]
SigLevel = Required DatabaseRequired
Server = https://arch.agent-harbor.com/$arch
REPO

# Update and install; agent-harbor-keyring keeps the keys current
sudo pacman -Syu agent-harbor-keyring agent-harbor
```

## Available Packages

| Package | Contents | Use Case |
|---------|----------|----------|
| `agent-harbor` | `ah`, `oq`, the snapshot daemon, ah-lib and the desktop app | Agent Harbor: the package to install |
| `agent-harbor-fs` | AgentHarborFS (`agentharborfs-fuse`, `agentharborfs-daemon`) | Installed with `agent-harbor`; alone for filesystem mounts only |
| `agent-harbor-ai-tools` | `codex`, `codex-acp`, `claude-code-acp` | Installed with `agent-harbor` |
| `agent-harbor-keyring` | The keys the repository is signed with | Installed with `agent-harbor` |

`agent-harbor` installs the other three at its own version. The CLI-only `agent-harbor-cli` of
v0.6.17 and earlier is retired.

Arch has no optional dependencies, so `agent-harbor` also installs the desktop-automation stack
(`sway`, `wtype`, `grim`, `wf-recorder`, `ffmpeg`, `tesseract`), `nodejs` and `chromium`.

### Install Options

```bash
# Agent Harbor (recommended)
sudo pacman -S agent-harbor

# AgentHarborFS alone
sudo pacman -S agent-harbor-fs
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

The database and every package are signed. pacman verifies them when
`SigLevel = Required DatabaseRequired` is set, against the keys
`agent-harbor-keyring` adds to its keyring.

To verify by hand:

```bash
gpg --show-keys agent-harbor-archive-keyring.asc
gpg --verify agent-harbor-*.pkg.tar.zst.sig agent-harbor-*.pkg.tar.zst
gpg --verify agent-harbor.db.sig agent-harbor.db
```

## Updating

Once installed from the repository, Agent Harbor updates with pacman:

```bash
sudo pacman -Syu
```

## Uninstalling

```bash
sudo pacman -R agent-harbor
# Remove the repository section from /etc/pacman.conf, then:
sudo pacman -R agent-harbor-keyring
# Optionally remove the signing key from pacman's keyring:
# sudo pacman-key --delete <FINGERPRINT>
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

echo "Signed with: ${GPG_KEY_ID} (verified against ${KEYS_DIR})"
echo "Served keyring: ${OUTPUT_DIR}/${REPO_KEYRING_NAME}.asc"

echo ""
echo "To test locally with Docker:"
echo "  ./scripts/verify-arch-repo.sh ${OUTPUT_DIR}"
echo ""
