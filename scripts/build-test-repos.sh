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
# The script calls the existing build-*-repo.sh scripts with --skip-signing
# or --unsigned flags to create unsigned test repositories.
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
#     apt/                  APT repository (unsigned)
#     yum/                  YUM repository (unsigned)
#     apk/                  Alpine APK repository (unsigned)
#     arch/                 Arch Linux repository (unsigned)
#     install.sh            Copy of scripts/install.sh for testing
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
    apt/                  APT repository (unsigned)
    yum/                  YUM repository (unsigned)
    apk/                  Alpine APK repository (unsigned)
    arch/                 Arch Linux repository (unsigned)
    install.sh            Copy of scripts/install.sh for testing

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

# Build APT repository (unsigned) if .deb files exist
DEB_FILES=$(find "${INPUT_DIR}" -maxdepth 1 -name "*.deb" -type f 2>/dev/null | head -1 || true)
if [[ -n "${DEB_FILES}" ]]; then
  log_step "Building APT test repository..."
  if [[ -x "${SCRIPT_DIR}/build-apt-repo.sh" ]]; then
    "${SCRIPT_DIR}/build-apt-repo.sh" \
      --input-dir "${INPUT_DIR}" \
      --output-dir "${OUTPUT_DIR}/apt" \
      --skip-signing
    REPOS_BUILT=$((REPOS_BUILT + 1))
  else
    log_warn "build-apt-repo.sh not found or not executable, skipping APT repo"
  fi
else
  log_info "No .deb files found, skipping APT repository"
fi

# Build YUM repository (unsigned) if .rpm files exist
RPM_FILES=$(find "${INPUT_DIR}" -maxdepth 1 -name "*.rpm" -type f 2>/dev/null | head -1 || true)
if [[ -n "${RPM_FILES}" ]]; then
  log_step "Building YUM test repository..."
  if [[ -x "${SCRIPT_DIR}/build-yum-repo.sh" ]]; then
    "${SCRIPT_DIR}/build-yum-repo.sh" \
      --input-dir "${INPUT_DIR}" \
      --output-dir "${OUTPUT_DIR}/yum" \
      --skip-signing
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
    # Use --repo-path packages/main for compatibility with install.sh
    # (install.sh uses ${APK_REPO_URL}/packages/main as the repo line)
    "${SCRIPT_DIR}/build-alpine-repo.sh" \
      --input-dir "${INPUT_DIR}" \
      --output-dir "${OUTPUT_DIR}/apk" \
      --repo-path packages/main \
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

# Copy install.sh to the test repos directory
log_step "Copying install.sh to test repos..."
if [[ -f "${SCRIPT_DIR}/install.sh" ]]; then
  cp "${SCRIPT_DIR}/install.sh" "${OUTPUT_DIR}/install.sh"
  chmod +x "${OUTPUT_DIR}/install.sh"
  log_info "Copied install.sh to ${OUTPUT_DIR}/install.sh"
else
  log_warn "install.sh not found at ${SCRIPT_DIR}/install.sh"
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
echo "Then test install.sh with:"
echo "  APT_REPO_URL=http://localhost:8080/apt \\"
echo "  YUM_REPO_URL=http://localhost:8080/yum \\"
echo "  APK_REPO_URL=http://localhost:8080/apk \\"
echo "  ARCH_REPO_URL=http://localhost:8080/arch \\"
echo "  SKIP_GPG_CHECK=true \\"
echo "  ./scripts/install.sh"
echo ""
