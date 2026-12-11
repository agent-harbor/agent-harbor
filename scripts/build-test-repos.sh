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
# The script calls the existing build-*-repo.sh scripts. Every repository is
# signed, because the install script has no unsigned path
# (specs/Packaging.md § "The release key and its keyring package" and §
# "Signed Arch and Alpine repositories"):
#
#   - a throwaway OpenPGP signing key is generated in a temporary GNUPGHOME,
#     and a throwaway 4096-bit RSA key in a temporary directory; both are
#     deleted at exit, so their private halves never leave this run;
#   - their public halves are written to <output-dir>/keys/, laid out as
#     packaging/keys/ is: <FINGERPRINT>.asc, and apk/<keyname>.rsa.pub. The
#     install script under test is bundled with `--keys-dir <output-dir>/keys`,
#     so it pins those keys;
#   - the input's keyring packages (agent-harbor-archive-keyring,
#     agent-harbor-keyring and agent-harbor-keys, which carry the real keys)
#     are replaced by ones built from that directory at agent-harbor's
#     version, so the keyring package the install script installs carries
#     keys that verify these repositories;
#   - build-apt-repo.sh, build-yum-repo.sh and build-arch-repo.sh sign with
#     the OpenPGP key and build-alpine-repo.sh with the RSA key, each serving
#     the keys (--keys-dir), as the release does with the release keys.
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
#     keys/                 the throwaway keys' public halves (<FINGERPRINT>.asc,
#                           apk/<keyname>.rsa.pub)
#     apt/                  APT repository (signed with the throwaway OpenPGP key)
#     yum/                  YUM repository (signed with the throwaway OpenPGP key)
#     apk/                  Alpine APK repository (signed with the throwaway RSA key)
#     arch/                 Arch Linux repository (signed with the throwaway OpenPGP key)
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
    keys/                 the throwaway signing keys' public halves, to pin
    apt/                  APT repository (signed with the throwaway OpenPGP key)
    yum/                  YUM repository (signed with the throwaway OpenPGP key)
    apk/                  Alpine APK repository (signed with the throwaway RSA key)
    arch/                 Arch Linux repository (signed with the throwaway OpenPGP key)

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

# The repositories' input: the input's packages, with the keyring packages
# rebuilt from the throwaway keys (below).
SIGNED_INPUT="$(mktemp -d)"
SIGNING_HOME=""
RSA_HOME=""
cleanup() {
  if [[ -n "${SIGNING_HOME}" ]]; then
    "$(gnupg_tool gpgconf)" --homedir "${SIGNING_HOME}" --kill gpg-agent >/dev/null 2>&1 || true
    rm -rf "${SIGNING_HOME:?}"
  fi
  if [[ -n "${RSA_HOME}" ]]; then
    rm -rf "${RSA_HOME:?}"
  fi
  rm -rf "${SIGNED_INPUT:?}"
}
trap cleanup EXIT

have_input() { find "${INPUT_DIR}" -maxdepth 1 -type f "$@" | grep -q .; }

# agent_harbor_version FORMAT: the upstream version of the input's
# agent-harbor package in FORMAT, which its keyring package must carry (it
# depends on it with `=`); nothing when there is none. nFPM writes the Arch
# pkgver as `[<epoch>:]<version>-<release>` and the apk one as
# `<version>-r<release>`.
agent_harbor_version() {
  local format="$1" file version
  case "${format}" in
  deb) file="$(find "${SIGNED_INPUT}" -maxdepth 1 -name "agent-harbor_[0-9]*.deb" -type f -print -quit)" ;;
  rpm) file="$(find "${SIGNED_INPUT}" -maxdepth 1 -name "agent-harbor-[0-9]*.rpm" -type f -print -quit)" ;;
  archlinux) file="$(find "${SIGNED_INPUT}" -maxdepth 1 -name "agent-harbor-[0-9]*.pkg.tar.zst" -type f -print -quit)" ;;
  apk) file="$(find "${SIGNED_INPUT}" -maxdepth 1 -name "agent-harbor_[0-9]*.apk" -type f -print -quit)" ;;
  esac
  [[ -n "${file}" ]] || return 0
  case "${format}" in
  deb)
    version="$(dpkg-deb -f "${file}" Version)"
    version="${version%-*}"
    ;;
  rpm) version="$(rpm -qp --nosignature --qf '%{VERSION}' "${file}")" ;;
  archlinux | apk)
    version="$(bsdtar -xOf "${file}" .PKGINFO | sed -n 's/^pkgver = //p')"
    version="${version#*:}"
    version="${version%-*}"
    ;;
  esac
  printf '%s\n' "${version}"
}

rm -rf "${OUTPUT_DIR:?}/keys"
mkdir -p "${OUTPUT_DIR}/keys"
# Everything but the keyring packages, which are rebuilt below.
find "${INPUT_DIR}" -maxdepth 1 -type f \( -name "*.deb" -o -name "*.rpm" -o -name "*.pkg.tar.zst" -o -name "*.apk" \) \
  ! -name "agent-harbor-archive-keyring[_-]*" ! -name "agent-harbor-keyring-[0-9]*" ! -name "agent-harbor-keys_[0-9]*" \
  -exec cp {} "${SIGNED_INPUT}/" \;

if have_input \( -name "*.deb" -o -name "*.rpm" -o -name "*.pkg.tar.zst" \); then
  log_step "Generating the throwaway OpenPGP signing key of the APT, YUM and Arch test repositories"
  if ! GPG_BIN="$(gnupg_tool gpg)"; then
    log_error "gpg not found on PATH or beside rpm's GnuPG (enter the Nix dev shell)"
    exit 1
  fi
  # The repository scripts (and repo-add) run `gpg`; give them this one.
  mkdir -p "${SIGNED_INPUT}/.bin"
  ln -s "${GPG_BIN}" "${SIGNED_INPUT}/.bin/gpg"
  export PATH="${SIGNED_INPUT}/.bin:${PATH}"
  SIGNING_HOME="$(mktemp -d)"
  chmod 700 "${SIGNING_HOME}"
  export GNUPGHOME="${SIGNING_HOME}"
  gpg --batch --quiet --passphrase '' \
    --quick-gen-key "Agent Harbor test repositories <test-repos@test.invalid>" rsa3072 sign 1d
  SIGNING_KEY="$(gpg --batch --with-colons --list-secret-keys | awk -F: '/^fpr:/ { print $10; exit }')"
  gpg --batch --armor --export "${SIGNING_KEY}" >"${OUTPUT_DIR}/keys/${SIGNING_KEY}.asc"
  log_info "Signing key: ${SIGNING_KEY} (public half in ${OUTPUT_DIR}/keys)"

  # The keyring packages at agent-harbor's own version, carrying the throwaway key.
  for format in deb rpm archlinux; do
    package_version="$(agent_harbor_version "${format}")"
    [[ -n "${package_version}" ]] || continue
    case "${format}" in
    archlinux) keyring=agent-harbor-keyring ;;
    *) keyring=agent-harbor-archive-keyring ;;
    esac
    log_info "Building ${keyring} ${package_version} (${format}) from ${OUTPUT_DIR}/keys"
    VERSION="${package_version}" AH_ARCHIVE_KEYS_DIR="${OUTPUT_DIR}/keys" \
      "${SCRIPT_DIR}/build-lightweight-packages.sh" "${format}" "${keyring}" "${SIGNED_INPUT}"
  done
fi

if have_input -name "*.apk"; then
  log_step "Generating the throwaway RSA signing key of the Alpine test repository"
  RSA_HOME="$(mktemp -d)"
  chmod 700 "${RSA_HOME}"
  # A name in abuild-keygen's form, <email>-<creation time in hex>.
  APK_TEST_KEY_NAME="test-repos@test.invalid-$(printf '%x' "$(date +%s)")"
  openssl genrsa -out "${RSA_HOME}/signing.rsa" 4096 2>/dev/null
  mkdir -p "${OUTPUT_DIR}/keys/apk"
  openssl rsa -in "${RSA_HOME}/signing.rsa" -pubout -out "${OUTPUT_DIR}/keys/apk/${APK_TEST_KEY_NAME}.rsa.pub" 2>/dev/null
  log_info "Signing key: ${APK_TEST_KEY_NAME} (public half in ${OUTPUT_DIR}/keys/apk)"
  package_version="$(agent_harbor_version apk)"
  if [[ -n "${package_version}" ]]; then
    log_info "Building agent-harbor-keys ${package_version} (apk) from ${OUTPUT_DIR}/keys/apk"
    VERSION="${package_version}" AH_APK_KEYS_DIR="${OUTPUT_DIR}/keys/apk" \
      "${SCRIPT_DIR}/build-lightweight-packages.sh" apk agent-harbor-keys "${SIGNED_INPUT}"
  fi
fi

# Build the APT repository, signed with the throwaway key, if .deb files exist
if find "${SIGNED_INPUT}" -maxdepth 1 -name "*.deb" -type f | grep -q .; then
  log_step "Building APT test repository..."
  GPG_KEY_ID="${SIGNING_KEY}" "${SCRIPT_DIR}/build-apt-repo.sh" \
    --input-dir "${SIGNED_INPUT}" \
    --output-dir "${OUTPUT_DIR}/apt" \
    --keys-dir "${OUTPUT_DIR}/keys"
  REPOS_BUILT=$((REPOS_BUILT + 1))
else
  log_info "No .deb files found, skipping APT repository"
fi

# Build the YUM repository, signed with the throwaway key, if .rpm files exist
if find "${SIGNED_INPUT}" -maxdepth 1 -name "*.rpm" -type f | grep -q .; then
  log_step "Building YUM test repository..."
  GPG_KEY_ID="${SIGNING_KEY}" "${SCRIPT_DIR}/build-yum-repo.sh" \
    --input-dir "${SIGNED_INPUT}" \
    --output-dir "${OUTPUT_DIR}/yum" \
    --keys-dir "${OUTPUT_DIR}/keys"
  REPOS_BUILT=$((REPOS_BUILT + 1))
else
  log_info "No .rpm files found, skipping YUM repository"
fi

# Build the Alpine repository, signed with the throwaway RSA key, in
# production's layout (v3.19/main), the one install/install-native.sh uses.
if find "${SIGNED_INPUT}" -maxdepth 1 -name "*.apk" -type f | grep -q .; then
  log_step "Building Alpine test repository..."
  mkdir -p "${SIGNED_INPUT}/apk-input"
  find "${SIGNED_INPUT}" -maxdepth 1 -name "*.apk" -type f -exec cp {} "${SIGNED_INPUT}/apk-input/" \;
  "${SCRIPT_DIR}/build-alpine-repo.sh" \
    --input-dir "${SIGNED_INPUT}/apk-input" \
    --output-dir "${OUTPUT_DIR}/apk" \
    --rsa-key "${RSA_HOME}/signing.rsa" \
    --key-name "${APK_TEST_KEY_NAME}" \
    --keys-dir "${OUTPUT_DIR}/keys/apk"
  REPOS_BUILT=$((REPOS_BUILT + 1))
else
  log_info "No .apk files found, skipping Alpine repository"
fi

# Build the Arch repository, signed with the throwaway OpenPGP key, if
# .pkg.tar.zst files exist
if find "${SIGNED_INPUT}" -maxdepth 1 -name "*.pkg.tar.zst" -type f | grep -q .; then
  log_step "Building Arch Linux test repository..."
  GPG_KEY_ID="${SIGNING_KEY}" "${SCRIPT_DIR}/build-arch-repo.sh" \
    --input-dir "${SIGNED_INPUT}" \
    --output-dir "${OUTPUT_DIR}/arch" \
    --keys-dir "${OUTPUT_DIR}/keys"
  REPOS_BUILT=$((REPOS_BUILT + 1))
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
