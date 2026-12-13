#!/usr/bin/env bash
# Copyright 2025 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# Build test repositories for install.sh CI verification.
#
# This script takes a directory containing built packages (.deb, .rpm, .apk,
# .pkg.tar.zst) and creates a complete test repository structure suitable for
# serving via HTTP for end-to-end testing of install.sh.
#
# The script calls the existing build-*-repo.sh scripts. The APT and YUM
# repositories are signed, because the install script has no unsigned path
# for them (specs/Packaging.md § "The release key and its keyring package"):
#
#   - a throwaway signing key is generated in a temporary GNUPGHOME, which is
#     deleted at exit, so its private half never leaves this run;
#   - its public half is written to <output-dir>/keys/<FINGERPRINT>.asc, laid
#     out as packaging/keys/ is: the install script under test is bundled with
#     `--keys-dir <output-dir>/keys`, so it pins that key;
#   - the input's agent-harbor-archive-keyring packages (which carry the real
#     release key) are replaced by ones built from that directory at the same
#     version, so the keyring package the install script installs takes over
#     a file that verifies these repositories;
#   - build-apt-repo.sh and build-yum-repo.sh sign with the key and serve its
#     keyring (--keys-dir), as the release does with the release key.
#
# The Alpine and Arch repositories stay unsigned (--unsigned), as the release
# builds them, and the install script trusts them only with SKIP_GPG_CHECK=true.
#
# Usage:
#   ./scripts/build-test-repos.sh [OPTIONS]
#
# Options:
#   -i, --input-dir DIR     Directory containing packages (default: dist/)
#   -o, --output-dir DIR    Output directory for test repos (default: dist/test-repos)
#   -h, --help              Show this help message
#
# Output Structure:
#   dist/test-repos/
#     keys/                 the throwaway key's public half (<FINGERPRINT>.asc)
#     apt/                  APT repository (signed with the throwaway key)
#     yum/                  YUM repository (signed with the throwaway key)
#     apk/                  Alpine APK repository (unsigned)
#     arch/                 Arch Linux repository (unsigned)
#
# Each repository has production's layout (the Alpine one is
# apk/v3.19/main/<arch>), so the install script under test uses the same
# repository lines as against production; only the base URLs differ.
#
# Example:
#   # Build test repos from packages in dist/
#   ./scripts/build-test-repos.sh -i dist/ -o dist/test-repos
#
#   # Then serve with:
#   ./scripts/serve-test-repos.sh -d dist/test-repos -p 8080
#
# References:
#   - M19: Install Script CI Verification

set -euo pipefail

# Script directory for locating other scripts
SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
PROJECT_ROOT="$(cd "${SCRIPT_DIR}/.." && pwd)"

# Default values
INPUT_DIR="dist"
OUTPUT_DIR="dist/test-repos"

# Color output helpers (disabled in CI or when not a tty)
if [[ -t 1 ]] && [[ "${CI:-}" != "true" ]]; then
  RED='\033[0;31m'
  GREEN='\033[0;32m'
  YELLOW='\033[1;33m'
  BLUE='\033[0;34m'
  NC='\033[0m'
else
  RED=''
  GREEN=''
  YELLOW=''
  BLUE=''
  NC=''
fi

log_info() { echo -e "${GREEN}[INFO]${NC} $*"; }
log_warn() { echo -e "${YELLOW}[WARN]${NC} $*"; }
log_error() { echo -e "${RED}[ERROR]${NC} $*" >&2; }
log_step() { echo -e "\n${BLUE}==>${NC} ${BOLD:-}$*${NC}"; }

usage() {
  cat <<EOF
Usage: $0 [OPTIONS]

Build test repositories for install.sh CI verification.

Options:
  -i, --input-dir DIR     Directory containing packages (default: dist/)
  -o, --output-dir DIR    Output directory for test repos (default: dist/test-repos)
  -h, --help              Show this help message

Output Structure:
  <output-dir>/
    keys/                 the throwaway signing key's public half, to pin
    apt/                  APT repository (signed with the throwaway key)
    yum/                  YUM repository (signed with the throwaway key)
    apk/                  Alpine APK repository (unsigned)
    arch/                 Arch Linux repository (unsigned)

Example:
  $0 -i dist/ -o dist/test-repos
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

# Make paths absolute
INPUT_DIR="$(cd "${INPUT_DIR}" && pwd)"
mkdir -p "${OUTPUT_DIR}"
OUTPUT_DIR="$(cd "${OUTPUT_DIR}" && pwd)"

log_step "Building test repositories"
log_info "Input directory: ${INPUT_DIR}"
log_info "Output directory: ${OUTPUT_DIR}"

# Track which repos were built
REPOS_BUILT=0

# shellcheck source=lib/gnupg-tools.sh
source "${SCRIPT_DIR}/lib/gnupg-tools.sh"

# The APT and YUM input: the input's .deb and .rpm files, with the keyring
# packages rebuilt from the throwaway key (below).
SIGNED_INPUT="$(mktemp -d)"
SIGNING_HOME=""
cleanup() {
  if [[ -n "${SIGNING_HOME}" ]]; then
    "$(gnupg_tool gpgconf)" --homedir "${SIGNING_HOME}" --kill gpg-agent >/dev/null 2>&1 || true
    rm -rf "${SIGNING_HOME:?}"
  fi
  rm -rf "${SIGNED_INPUT:?}"
}
trap cleanup EXIT

if find "${INPUT_DIR}" -maxdepth 1 \( -name "*.deb" -o -name "*.rpm" \) -type f | grep -q .; then
  log_step "Generating the throwaway signing key of the APT and YUM test repositories"
  if ! GPG_BIN="$(gnupg_tool gpg)"; then
    log_error "gpg not found on PATH or beside rpm's GnuPG (enter the Nix dev shell)"
    exit 1
  fi
  # build-apt-repo.sh and build-yum-repo.sh run `gpg`; give them this one.
  mkdir -p "${SIGNED_INPUT}/.bin"
  ln -s "${GPG_BIN}" "${SIGNED_INPUT}/.bin/gpg"
  export PATH="${SIGNED_INPUT}/.bin:${PATH}"
  SIGNING_HOME="$(mktemp -d)"
  chmod 700 "${SIGNING_HOME}"
  export GNUPGHOME="${SIGNING_HOME}"
  gpg --batch --quiet --passphrase '' \
    --quick-gen-key "Agent Harbor test repositories <test-repos@test.invalid>" rsa3072 sign 1d
  SIGNING_KEY="$(gpg --batch --with-colons --list-secret-keys | awk -F: '/^fpr:/ { print $10; exit }')"
  rm -rf "${OUTPUT_DIR:?}/keys"
  mkdir -p "${OUTPUT_DIR}/keys"
  gpg --batch --armor --export "${SIGNING_KEY}" >"${OUTPUT_DIR}/keys/${SIGNING_KEY}.asc"
  log_info "Signing key: ${SIGNING_KEY} (public half in ${OUTPUT_DIR}/keys)"

  find "${INPUT_DIR}" -maxdepth 1 \( -name "*.deb" -o -name "*.rpm" \) -type f \
    ! -name "agent-harbor-archive-keyring[_-]*" -exec cp {} "${SIGNED_INPUT}/" \;
  # The keyring packages at agent-harbor's own version (it depends on them
  # with `=`), carrying the throwaway key.
  for format in deb rpm; do
    package_file="$(find "${SIGNED_INPUT}" -maxdepth 1 \( -name "agent-harbor_[0-9]*.deb" -o -name "agent-harbor-[0-9]*.rpm" \) \
      -name "*.${format}" -type f -print -quit)"
    [[ -n "${package_file}" ]] || continue
    if [[ "${format}" == deb ]]; then
      package_version="$(dpkg-deb -f "${package_file}" Version)"
      package_version="${package_version%-*}"
    else
      package_version="$(rpm -qp --nosignature --qf '%{VERSION}' "${package_file}")"
    fi
    log_info "Building agent-harbor-archive-keyring ${package_version} (${format}) from ${OUTPUT_DIR}/keys"
    VERSION="${package_version}" AH_ARCHIVE_KEYS_DIR="${OUTPUT_DIR}/keys" \
      "${SCRIPT_DIR}/build-lightweight-packages.sh" "${format}" agent-harbor-archive-keyring "${SIGNED_INPUT}"
  done
fi

# Build the APT repository, signed with the throwaway key, if .deb files exist
DEB_FILES=$(find "${SIGNED_INPUT}" -maxdepth 1 -name "*.deb" -type f 2>/dev/null | head -1 || true)
if [[ -n "${DEB_FILES}" ]]; then
  log_step "Building APT test repository..."
  if [[ -x "${SCRIPT_DIR}/build-apt-repo.sh" ]]; then
    GPG_KEY_ID="${SIGNING_KEY}" "${SCRIPT_DIR}/build-apt-repo.sh" \
      --input-dir "${SIGNED_INPUT}" \
      --output-dir "${OUTPUT_DIR}/apt" \
      --keys-dir "${OUTPUT_DIR}/keys"
    REPOS_BUILT=$((REPOS_BUILT + 1))
  else
    log_warn "build-apt-repo.sh not found or not executable, skipping APT repo"
  fi
else
  log_info "No .deb files found, skipping APT repository"
fi

# Build the YUM repository, signed with the throwaway key, if .rpm files exist
RPM_FILES=$(find "${SIGNED_INPUT}" -maxdepth 1 -name "*.rpm" -type f 2>/dev/null | head -1 || true)
if [[ -n "${RPM_FILES}" ]]; then
  log_step "Building YUM test repository..."
  if [[ -x "${SCRIPT_DIR}/build-yum-repo.sh" ]]; then
    GPG_KEY_ID="${SIGNING_KEY}" "${SCRIPT_DIR}/build-yum-repo.sh" \
      --input-dir "${SIGNED_INPUT}" \
      --output-dir "${OUTPUT_DIR}/yum" \
      --keys-dir "${OUTPUT_DIR}/keys"
    REPOS_BUILT=$((REPOS_BUILT + 1))
  else
    log_warn "build-yum-repo.sh not found or not executable, skipping YUM repo"
  fi
else
  log_info "No .rpm files found, skipping YUM repository"
fi

# Build Alpine repository (unsigned) if .apk files exist
APK_FILES=$(find "${INPUT_DIR}" -maxdepth 1 -name "*.apk" -type f 2>/dev/null | head -1 || true)
if [[ -n "${APK_FILES}" ]]; then
  log_step "Building Alpine test repository..."
  if [[ -x "${SCRIPT_DIR}/build-alpine-repo.sh" ]]; then
    # Production's layout (v3.19/main), the one install/install-native.sh uses.
    "${SCRIPT_DIR}/build-alpine-repo.sh" \
      --input-dir "${INPUT_DIR}" \
      --output-dir "${OUTPUT_DIR}/apk" \
      --unsigned
    REPOS_BUILT=$((REPOS_BUILT + 1))
  else
    log_warn "build-alpine-repo.sh not found or not executable, skipping Alpine repo"
  fi
else
  log_info "No .apk files found, skipping Alpine repository"
fi

# Build Arch repository (unsigned) if .pkg.tar.zst files exist
ARCH_FILES=$(find "${INPUT_DIR}" -maxdepth 1 -name "*.pkg.tar.zst" -type f 2>/dev/null | head -1 || true)
if [[ -n "${ARCH_FILES}" ]]; then
  log_step "Building Arch Linux test repository..."
  if [[ -x "${SCRIPT_DIR}/build-arch-repo.sh" ]]; then
    "${SCRIPT_DIR}/build-arch-repo.sh" \
      --input-dir "${INPUT_DIR}" \
      --output-dir "${OUTPUT_DIR}/arch" \
      --unsigned
    REPOS_BUILT=$((REPOS_BUILT + 1))
  else
    log_warn "build-arch-repo.sh not found or not executable, skipping Arch repo"
  fi
else
  log_info "No .pkg.tar.zst files found, skipping Arch repository"
fi

# Summary
echo ""
log_step "Test Repository Build Complete"
echo ""
echo "Repositories built: ${REPOS_BUILT}"
echo "Output directory: ${OUTPUT_DIR}"
echo ""
echo "Directory structure:"
find "${OUTPUT_DIR}" -maxdepth 2 -type d 2>/dev/null | sed 's/^/  /'
echo ""

if [[ ${REPOS_BUILT} -eq 0 ]]; then
  log_warn "No repositories were built. Make sure package files exist in ${INPUT_DIR}"
  exit 1
fi

echo "To serve these repositories:"
echo "  ./scripts/serve-test-repos.sh -d ${OUTPUT_DIR} -p 8080"
echo ""
echo "Then test the install script in a container with:"
echo "  ./scripts/verify-install-script-e2e.sh --repo-url http://localhost:8080 --keys-dir ${OUTPUT_DIR}/keys <distro>"
echo ""
