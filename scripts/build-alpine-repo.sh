#!/usr/bin/env bash
# Copyright 2025 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# Build an Alpine APK repository from .apk packages.
#
# This script generates a complete Alpine repository structure that can be
# hosted on any static file server (Cloudflare Pages, R2, S3, nginx, etc.).
# The repository follows Alpine Linux repository conventions and is signed
# with an RSA key (specs/Packaging.md § "Signed Arch and Alpine repositories";
# metacraft-dev-guidelines policies/package-repository-keys.md § 4.2):
#
#   - the key is a 4096-bit RSA key infra mints and seals: its PEM private
#     half (APK_SIGNING_KEY, base64, or --rsa-key) and its name (APK_KEY_NAME,
#     `<keyname>` without `.rsa.pub`). The script refuses to sign unless
#     <keys-dir>/<keyname>.rsa.pub is that key's public half (--keys-dir,
#     default packaging/keys/apk/), and so refuses while that directory holds
#     no key: the repository is never built unsigned;
#   - every .apk is signed with RSA and SHA-256 (abuild-sign -t RSA256), and
#     so is each APKINDEX.tar.gz (scripts/apk_keys.py). nFPM builds the .apk
#     files unsigned, and a signature nFPM made (SHA-1) is replaced;
#   - every signature is then checked against the keys directory alone, and
#     a missing or failing one stops the build;
#   - the root serves each key of the directory as keys/<keyname>.rsa.pub,
#     the file agent-harbor-keys installs and the install script pins.
#
# =============================================================================
# PACKAGE MODEL (nFPM packages; specs/Packaging.md § Linux Packaging)
# =============================================================================
#
# The repository serves the release's nFPM packages, each declaring its
# Alpine dependencies (depends):
#
#   Package                | Contents
#   -----------------------|---------------------------------------------------
#   agent-harbor           | The one Agent Harbor package: ah, oq, the snapshot
#                          | daemon, llm-api-proxy, ah-lib and the Electron app.
#                          | Depends on the three below at its own version.
#   agent-harbor-fs        | AgentHarborFS (agentharborfs-fuse, -daemon, shim)
#   agent-harbor-ai-tools  | codex, codex-acp, claude-code-acp
#   agent-harbor-keys      | the keys the repository is signed with (noarch)
#
#   The .apk declares no GUI library: the bundled Electron is a glibc build
#   and does not run on musl. The CLI core works; the desktop app and browser
#   automation are not supported on Alpine.
#
# The CLI-only agent-harbor-cli (up to v0.6.17) is retired, and electron-builder
# builds no Linux package besides the AppImage (BPP-M2p, PKG-AREQ10): the
# release's scripts/check-repo-package-names.py refuses an input that holds a
# package no packaging/nfpm/*.yaml declares, or two files of one name, version
# and architecture, before this script runs.
#
# =============================================================================
#
# Usage:
#   ./scripts/build-alpine-repo.sh [OPTIONS]
#
# Options:
#   -i, --input-dir DIR       Directory containing .apk files (default: dist/packages)
#   -o, --output-dir DIR      Output directory for repository (default: dist/apk-repo)
#   -v, --alpine-version VER  Alpine version for repository (default: v3.19)
#   -k, --rsa-key PATH        The PEM RSA private key (default: APK_SIGNING_KEY)
#   -n, --key-name NAME       The key's name, without .rsa.pub (default: APK_KEY_NAME)
#   --keys-dir DIR            The trusted keys (default: packaging/keys/apk)
#   --repo-path PATH          Repository path (default: ${ALPINE_VERSION}/main)
#   -h, --help                Show this help message
#
# Environment Variables:
#   APK_SIGNING_KEY           base64 of the PEM RSA private key (infra's secret)
#   APK_KEY_NAME              the key's name, without .rsa.pub (infra's secret)
#
# Prerequisites:
#   - apk-tools (`apk index`; the Nix dev shell has it)
#   - openssl and python3 (scripts/apk_keys.py)
#   - .apk files must exist in the input directory
#
# Repository Structure (output):
#   dist/apk-repo/
#     v3.19/main/x86_64/        Architecture directory
#       APKINDEX.tar.gz         Package index, signed (.SIGN.RSA256.<keyname>.rsa.pub)
#       *.apk                   APK packages, each signed the same way
#     keys/<keyname>.rsa.pub    The trusted keys
#     README.md                 Repository documentation
#
# Example:
#   APK_SIGNING_KEY="$(base64 -w0 key.rsa)" APK_KEY_NAME=<keyname> \
#     ./scripts/build-alpine-repo.sh -i dist/packages
#
# References:
#   - https://wiki.alpinelinux.org/wiki/Apk_spec
#   - https://gitlab.alpinelinux.org/alpine/abuild/-/blob/master/abuild-sign.in
#   - https://wiki.alpinelinux.org/wiki/Alpine_local_backup#Repository

set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
APK_KEYS="${SCRIPT_DIR}/apk_keys.py"

# Default values
INPUT_DIR="dist/packages"
OUTPUT_DIR="dist/apk-repo"
ALPINE_VERSION="v3.19"
RSA_KEY=""
KEY_NAME="${APK_KEY_NAME:-}"
KEYS_DIR="$(cd "${SCRIPT_DIR}/.." && pwd)/packaging/keys/apk"
REPO_PATH="" # If empty, uses ${ALPINE_VERSION}/main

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

Build a signed Alpine APK repository from .apk packages.

Options:
  -i, --input-dir DIR       Directory containing .apk files (default: dist/packages)
  -o, --output-dir DIR      Output directory for repository (default: dist/apk-repo)
  -v, --alpine-version VER  Alpine version (default: v3.19)
  -k, --rsa-key PATH        The PEM RSA private key (default: APK_SIGNING_KEY)
  -n, --key-name NAME       The key's name, without .rsa.pub (default: APK_KEY_NAME)
  --keys-dir DIR            The trusted keys; signing with any other key is refused
                            (default: packaging/keys/apk)
  --repo-path PATH          Repository path structure (default: \${ALPINE_VERSION}/main)
  -h, --help                Show this help message

Environment Variables:
  APK_SIGNING_KEY           base64 of the PEM RSA private key
  APK_KEY_NAME              the key's name, without .rsa.pub

Example:
  APK_SIGNING_KEY="\$(base64 -w0 key.rsa)" APK_KEY_NAME=<keyname> $0 -i dist/packages -o dist/apk-repo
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
  -n | --key-name)
    KEY_NAME="$2"
    shift 2
    ;;
  --keys-dir)
    KEYS_DIR="$2"
    shift 2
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

for tool in apk openssl python3; do
  if ! command -v "${tool}" >/dev/null 2>&1; then
    log_error "${tool} not found (enter the Nix dev shell)"
    exit 1
  fi
done

# The signing key: from --rsa-key, else infra's APK_SIGNING_KEY (base64 of
# the PEM), written to a private temporary file that is removed at exit.
WORK_DIR="$(mktemp -d)"
chmod 700 "${WORK_DIR}"
trap 'rm -rf "${WORK_DIR:?}"' EXIT
if [[ -z "${RSA_KEY}" ]]; then
  if [[ -z "${APK_SIGNING_KEY:-}" ]]; then
    log_error "No signing key: set APK_SIGNING_KEY (base64 of the PEM RSA private key) or use --rsa-key; the repository is always signed"
    exit 1
  fi
  RSA_KEY="${WORK_DIR}/signing.rsa"
  (
    umask 077
    printf '%s' "${APK_SIGNING_KEY}" | base64 -d >"${RSA_KEY}"
  ) || {
    log_error "APK_SIGNING_KEY is not base64"
    exit 1
  }
fi
if [[ ! -f "${RSA_KEY}" ]]; then
  log_error "RSA key file not found: ${RSA_KEY}"
  exit 1
fi
if [[ -z "${KEY_NAME}" ]]; then
  log_error "No key name: set APK_KEY_NAME (the key's name, without .rsa.pub) or use --key-name"
  exit 1
fi
# Only a trusted key signs: hosts verify with the keys of KEYS_DIR, which
# agent-harbor-keys installs. apk_keys.py names the remedy for an empty
# directory (packaging/keys/apk/README.md).
if ! python3 -I "${APK_KEYS}" require-signing-key "${KEYS_DIR}" "${KEY_NAME}" "${RSA_KEY}"; then
  log_error "Refusing to sign the Alpine repository with ${KEY_NAME}: its public half is not a key in ${KEYS_DIR}"
  exit 1
fi
log_info "Signing with ${KEY_NAME}.rsa.pub (trusted in ${KEYS_DIR})"

# Group packages by architecture, from each package's .PKGINFO.
declare -A ARCH_PACKAGES

for apk_file in "${APK_FILES[@]}"; do
  ARCH=$(tar -xzf "${apk_file}" -O .PKGINFO 2>/dev/null | grep "^arch = " | cut -d' ' -f3 || echo "x86_64")

  case "${ARCH}" in
  x86_64 | amd64) ARCH="x86_64" ;;
  aarch64 | arm64) ARCH="aarch64" ;;
  noarch) ARCH="noarch" ;;
  *)
    log_warn "Unknown architecture '${ARCH}' for $(basename "${apk_file}"), defaulting to x86_64"
    ARCH="x86_64"
    ;;
  esac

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

log_info "Creating repository structure in ${OUTPUT_DIR}"
log_info "Repository path: ${REPO_PATH}"
mkdir -p "${OUTPUT_DIR}/${REPO_PATH}"

# noarch packages (agent-harbor-keys) go into the directory of every
# architecture the input has packages for, x86_64 when it has none.
NOARCH_TARGETS=()
for ARCH in "${!ARCH_PACKAGES[@]}"; do
  [[ "${ARCH}" == "noarch" ]] || NOARCH_TARGETS+=("${ARCH}")
done
[[ ${#NOARCH_TARGETS[@]} -gt 0 ]] || NOARCH_TARGETS=("x86_64")

# copy_package APK DIR: copy APK into DIR under Alpine's file name,
# <name>-<version>.apk (nFPM names it <name>_<version>_<arch>.apk), and sign
# the copy with RSA256.
copy_package() {
  local apk_file="$1" dir="$2" pkginfo name version dest
  pkginfo=$(tar -xzf "${apk_file}" -O .PKGINFO 2>/dev/null || true)
  name=$(echo "${pkginfo}" | grep "^pkgname = " | cut -d' ' -f3)
  version=$(echo "${pkginfo}" | grep "^pkgver = " | cut -d' ' -f3)
  if [[ -z "${name}" || -z "${version}" ]]; then
    log_error "Could not read the name and version of $(basename "${apk_file}")"
    exit 1
  fi
  dest="${dir}/${name}-${version}.apk"
  log_info "  Copying and signing: $(basename "${apk_file}") -> $(basename "${dest}")"
  cp "${apk_file}" "${dest}"
  python3 -I "${APK_KEYS}" sign package "${RSA_KEY}" "${KEY_NAME}" "${dest}"
}

for ARCH in "${!ARCH_PACKAGES[@]}"; do
  if [[ "${ARCH}" == "noarch" ]]; then
    TARGET_ARCHS=("${NOARCH_TARGETS[@]}")
  else
    TARGET_ARCHS=("${ARCH}")
  fi
  IFS=':' read -ra FILES <<<"${ARCH_PACKAGES[$ARCH]}"
  for TARGET_ARCH in "${TARGET_ARCHS[@]}"; do
    mkdir -p "${OUTPUT_DIR}/${REPO_PATH}/${TARGET_ARCH}"
    for apk_file in "${FILES[@]}"; do
      copy_package "${apk_file}" "${OUTPUT_DIR}/${REPO_PATH}/${TARGET_ARCH}"
    done
  done
done

# Generate, sign and check the APKINDEX of each architecture directory.
for ARCH_DIR in "${OUTPUT_DIR}/${REPO_PATH}"/*/; do
  [[ -d "${ARCH_DIR}" ]] || continue
  ARCH=$(basename "${ARCH_DIR}")
  log_info "Generating APKINDEX for ${ARCH}..."
  (
    cd "${ARCH_DIR}"
    rm -f APKINDEX.tar.gz
    # --keys-dir: apk reads the packages' signatures with the trusted keys,
    # never --allow-untrusted. --rewrite-arch: apk fetches
    # <repository>/<package arch>/<file>, so a noarch package is indexed as
    # this directory's architecture, as Alpine's own repositories do
    # (apk-index(8)).
    apk index --keys-dir "${KEYS_DIR}" --rewrite-arch "${ARCH}" -o APKINDEX.tar.gz ./*.apk
  )
  python3 -I "${APK_KEYS}" sign index "${RSA_KEY}" "${KEY_NAME}" "${ARCH_DIR}APKINDEX.tar.gz"
  # The index and every package must verify against the trusted keys alone.
  if ! python3 -I "${APK_KEYS}" verify "${KEYS_DIR}" "${ARCH_DIR}APKINDEX.tar.gz" "${ARCH_DIR}"*.apk >/dev/null; then
    log_error "${ARCH_DIR}: a signature is missing or does not verify against ${KEYS_DIR}"
    exit 1
  fi
  log_info "  APKINDEX created and signed: ${ARCH_DIR}APKINDEX.tar.gz"
done

# Serve the trusted keys: keys/<keyname>.rsa.pub, byte for byte the files
# agent-harbor-keys installs and the install script pins.
rm -rf "${OUTPUT_DIR:?}/keys"
mkdir -p "${OUTPUT_DIR}/keys"
while IFS= read -r key_file; do
  cp "${KEYS_DIR}/${key_file}" "${OUTPUT_DIR}/keys/${key_file}"
done < <(python3 -I "${APK_KEYS}" names "${KEYS_DIR}")
log_info "Serving the trusted keys in ${OUTPUT_DIR}/keys/"

# Create a README for the repository
cat >"${OUTPUT_DIR}/README.md" <<'EOF'
# Agent Harbor Alpine Repository

This is the official Alpine APK repository for Agent Harbor. Its index and
every package are signed with RSA and SHA-256.

## Quick Setup

The install script does this, and checks the key against the SHA-256 it pins
before trusting it:

```bash
curl -fsSL https://install.agent-harbor.com | sh
```

By hand:

```bash
# Download the public key named in keys/, check it, and install it
wget -P /etc/apk/keys/ https://apk.agent-harbor.com/keys/<keyname>.rsa.pub
sha256sum /etc/apk/keys/<keyname>.rsa.pub

# Add the repository (Alpine 3.19)
echo "https://apk.agent-harbor.com/v3.19/main" >> /etc/apk/repositories

# Update and install; agent-harbor-keys keeps the key current
apk update
apk add agent-harbor-keys agent-harbor
```

## Available Packages

| Package | Contents | Use Case |
|---------|----------|----------|
| `agent-harbor` | `ah`, `oq`, the snapshot daemon, ah-lib and the desktop app | Agent Harbor: the package to install |
| `agent-harbor-fs` | AgentHarborFS (`agentharborfs-fuse`, `agentharborfs-daemon`) | Installed with `agent-harbor`; alone for filesystem mounts only |
| `agent-harbor-ai-tools` | `codex`, `codex-acp`, `claude-code-acp` | Installed with `agent-harbor` |
| `agent-harbor-keys` | The keys the repository is signed with | Installed with `agent-harbor` |

`agent-harbor` installs the other three at its own version. The CLI-only
`agent-harbor-cli` of v0.6.17 and earlier is retired.

The `.apk` carries the CLI core. The desktop app and browser automation need glibc and are not
supported on Alpine.

## Supported Versions

- Alpine Linux 3.19 and later

## Architectures

- x86_64 (amd64)

## Updating

```bash
apk update && apk upgrade
```

## Uninstalling

```bash
apk del agent-harbor agent-harbor-keys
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
echo "Signed with: ${KEY_NAME}.rsa.pub (verified against ${KEYS_DIR})"
echo ""
echo "Repository structure:"
find "${OUTPUT_DIR}" -type f \( -name "*.apk" -o -name "APKINDEX.tar.gz" -o -name "*.rsa.pub" \) 2>/dev/null | head -20 | sed 's/^/  /'
echo ""
echo "To test locally with Docker:"
echo "  ./scripts/verify-alpine-repo.sh ${OUTPUT_DIR}"
echo ""
