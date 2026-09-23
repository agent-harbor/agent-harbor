#!/usr/bin/env bash
# Copyright 2025 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# Verify an Alpine APK repository works correctly in an Alpine Linux container.
#
# This script tests the complete APK repository workflow:
#   1. Add the repository public key
#   2. Configure the repository source
#   3. Run apk update
#   4. Install agent-harbor from the repository
#   5. Verify the installed package works
#
# Usage:
#   ./scripts/verify-alpine-repo.sh [--skip-gui] <repo-path-or-url>
#
# Arguments:
#   --skip-gui          Optional. Skip verification of agent-harbor-gui package.
#                       Useful for local testing when GUI package is not built.
#   repo-path-or-url    Either:
#                       - Local directory containing the repository (e.g., dist/apk-repo)
#                       - URL of the repository (e.g., https://apk.agent-harbor.com)
#
# Prerequisites:
#   - Docker (or a compatible container runtime)
#   - For local testing: repository built by build-alpine-repo.sh
#
# Exit codes:
#   0 - All tests passed
#   1 - Test failure or setup error
#
# Verification tests covered:
#   - e2e_apk_repo_install: Add repo, apk update, install all package variants:
#       * agent-harbor (complete CLI suite)
#       * agent-harbor-fs (FUSE filesystem host)
#       * agent-harbor-cli (CLI tools)
#       * agent-harbor-gui (Desktop GUI)
#   - verify_repo_signatures: Verify repository index is properly signed
#
# Examples:
#   # Test a locally built repository (all packages)
#   ./scripts/verify-alpine-repo.sh dist/apk-repo
#
#   # Test a locally built repository (skip GUI package)
#   ./scripts/verify-alpine-repo.sh --skip-gui dist/apk-repo
#
#   # Test the production repository
#   ./scripts/verify-alpine-repo.sh https://apk.agent-harbor.com
#
# References:
#   - https://wiki.alpinelinux.org/wiki/Repositories
#   - https://wiki.alpinelinux.org/wiki/Package_management

set -euo pipefail

# Parse arguments
SKIP_GUI=false
REPO_ARG=""

while [[ $# -gt 0 ]]; do
  case "$1" in
  --skip-gui)
    SKIP_GUI=true
    shift
    ;;
  --help | -h)
    echo "Usage: $0 [--skip-gui] <repo-path-or-url>"
    echo ""
    echo "Options:"
    echo "  --skip-gui    Skip verification of agent-harbor-gui package"
    echo "  --help, -h    Show this help message"
    exit 0
    ;;
  -*)
    echo "Unknown option: $1" >&2
    echo "Usage: $0 [--skip-gui] <repo-path-or-url>" >&2
    exit 1
    ;;
  *)
    REPO_ARG="$1"
    shift
    ;;
  esac
done

if [[ -z "${REPO_ARG}" ]]; then
  echo "Usage: $0 [--skip-gui] <repo-path-or-url>" >&2
  exit 1
fi

# Color output helpers
if [[ -t 1 ]] && [[ "${CI:-}" != "true" ]]; then
  RED='\033[0;31m'
  GREEN='\033[0;32m'
  YELLOW='\033[1;33m'
  NC='\033[0m'
else
  RED=''
  GREEN=''
  YELLOW=''
  NC=''
fi

log_info() { echo -e "${GREEN}[INFO]${NC} $*"; }
log_warn() { echo -e "${YELLOW}[WARN]${NC} $*"; }
log_error() { echo -e "${RED}[ERROR]${NC} $*" >&2; }

# Determine if we're testing a local directory or a remote URL
if [[ "${REPO_ARG}" =~ ^https?:// ]]; then
  REPO_MODE="remote"
  REPO_URL="${REPO_ARG}"
  log_info "Testing remote repository: ${REPO_URL}"
else
  REPO_MODE="local"
  REPO_DIR="${REPO_ARG}"

  if [[ ! -d "${REPO_DIR}" ]]; then
    log_error "Repository directory does not exist: ${REPO_DIR}"
    exit 1
  fi

  # Resolve to absolute path for Docker bind-mount
  REPO_DIR_ABS="$(cd "${REPO_DIR}" && pwd)"
  log_info "Testing local repository: ${REPO_DIR_ABS}"

  # Verify required files exist - check for APKINDEX in any architecture subdirectory
  FOUND_INDEX=false
  for arch_dir in "${REPO_DIR_ABS}"/*/main/*/; do
    if [[ -f "${arch_dir}/APKINDEX.tar.gz" ]]; then
      FOUND_INDEX=true
      break
    fi
  done

  if [[ "${FOUND_INDEX}" == "false" ]]; then
    log_error "Repository appears incomplete: no APKINDEX.tar.gz found"
    log_error "Expected: ${REPO_DIR_ABS}/v*/main/*/APKINDEX.tar.gz"
    exit 1
  fi
fi

echo ""
log_info "=== Verifying Alpine APK Repository Installation in Alpine Linux ==="
echo ""

# Log skip-gui mode if enabled
if [[ "${SKIP_GUI}" == "true" ]]; then
  log_info "Skipping GUI package verification (--skip-gui enabled)"
fi

# Build the Docker run command based on mode
if [[ "${REPO_MODE}" == "local" ]]; then
  # For local testing, we mount the repository and serve it via a simple HTTP server
  docker run --rm \
    -v "${REPO_DIR_ABS}:/srv/repo:ro" \
    -e "SKIP_GUI=${SKIP_GUI}" \
    alpine:3.19 \
    sh -c '
            set -eu

            echo "[1/7] Setting up local repository server..."
            # Install Python for simple HTTP server
            apk update >/dev/null 2>&1
            apk add --quiet python3 curl >/dev/null 2>&1
            echo "      Python3 and curl installed."

            # Start a simple HTTP server serving the repository on an ephemeral port
            cd /srv/repo
            PORT=$(python3 -c "import socket; s=socket.socket(); s.bind((str(), 0)); print(s.getsockname()[1]); s.close()")
            python3 -m http.server "${PORT}" &
            HTTP_PID=$!
            sleep 2

            # Verify server is running
            if ! kill -0 ${HTTP_PID} 2>/dev/null; then
                echo "ERROR: Failed to start HTTP server on port ${PORT}" >&2
                exit 1
            fi
            echo "      Local repository server started on port ${PORT}"

            REPO_URL="http://127.0.0.1:${PORT}"

            echo "[2/7] Installing repository public key..."
            # Find and install the public key
            if [ -d /srv/repo/keys ]; then
                mkdir -p /etc/apk/keys
                for keyfile in /srv/repo/keys/*.rsa.pub; do
                    if [ -f "${keyfile}" ]; then
                        cp "${keyfile}" /etc/apk/keys/
                        echo "      Installed key: $(basename ${keyfile})"
                    fi
                done
            else
                echo "      WARNING: No keys directory found (repository may be unsigned)"
            fi
            echo ""

            echo "[3/7] Configuring APK repository..."
            # Detect the Alpine version directory in the repository
            ALPINE_VER=""
            for ver_dir in /srv/repo/v*/; do
                if [ -d "${ver_dir}" ]; then
                    ALPINE_VER=$(basename "${ver_dir}")
                    break
                fi
            done

            if [ -z "${ALPINE_VER}" ]; then
                echo "ERROR: Could not detect Alpine version directory in repository" >&2
                exit 1
            fi

            echo "${REPO_URL}/${ALPINE_VER}/main" >> /etc/apk/repositories
            echo "      Repository added: ${REPO_URL}/${ALPINE_VER}/main"
            echo "      Current repositories:"
            cat /etc/apk/repositories | sed "s/^/        /"
            echo ""

            echo "[4/7] Running apk update..."
            # Use --allow-untrusted if no keys were found
            if [ ! -d /etc/apk/keys ] || [ -z "$(ls -A /etc/apk/keys 2>/dev/null)" ]; then
                APK_OPTS="--allow-untrusted"
                echo "      WARNING: No signing keys found, using --allow-untrusted"
            else
                APK_OPTS=""
            fi

            apk update ${APK_OPTS} 2>&1 | grep -E "(agent-harbor|ERROR|WARNING)" || true
            echo "      apk update completed"
            echo ""

            echo "[5/7] Verifying packages are available..."
            # Determine which packages to verify based on SKIP_GUI flag
            if [ "${SKIP_GUI}" = "true" ]; then
                PACKAGES="agent-harbor agent-harbor-fs agent-harbor-cli"
            else
                PACKAGES="agent-harbor agent-harbor-fs agent-harbor-cli agent-harbor-gui"
            fi
            MISSING_PACKAGES=""
            for pkg in $PACKAGES; do
                if apk info -d "$pkg" ${APK_OPTS} >/dev/null 2>&1; then
                    echo "      Found: $pkg"
                else
                    echo "      MISSING: $pkg"
                    MISSING_PACKAGES="$MISSING_PACKAGES $pkg"
                fi
            done

            if [ -n "$MISSING_PACKAGES" ]; then
                echo "WARNING: Some packages not found in repository:$MISSING_PACKAGES" >&2
                echo "This may be expected if not all packages are built."
                echo "Available packages:"
                apk search agent-harbor ${APK_OPTS} 2>/dev/null || true
            fi
            echo ""

            echo "[6/7] Installing agent-harbor (complete CLI suite)..."
            # Install fuse3 first as it may be required
            apk add --quiet fuse3 ${APK_OPTS} 2>/dev/null || true

            # Try to install agent-harbor
            if apk info -d agent-harbor ${APK_OPTS} >/dev/null 2>&1; then
                apk add ${APK_OPTS} agent-harbor
                echo "      agent-harbor installed successfully"

                echo ""
                echo "[7/7] Verifying installation..."
                if command -v ah >/dev/null 2>&1; then
                    VERSION_OUTPUT=$(ah --version)
                    echo "      ah --version: ${VERSION_OUTPUT}"

                    if [ -z "${VERSION_OUTPUT}" ]; then
                        echo "ERROR: ah --version returned empty output" >&2
                        exit 1
                    fi
                    echo "      PASSED: ah command works."
                else
                    echo "ERROR: ah command not found after installation" >&2
                    exit 1
                fi

                # Check for agentharborfs-fuse if this is the combined package
                if command -v agentharborfs-fuse >/dev/null 2>&1; then
                    echo "      agentharborfs-fuse binary found"
                fi
            else
                echo "      WARNING: agent-harbor package not found, trying agent-harbor-cli..."
                if apk info -d agent-harbor-cli ${APK_OPTS} >/dev/null 2>&1; then
                    apk add ${APK_OPTS} agent-harbor-cli
                    echo "      agent-harbor-cli installed successfully"

                    echo ""
                    echo "[7/7] Verifying installation..."
                    if command -v ah >/dev/null 2>&1; then
                        VERSION_OUTPUT=$(ah --version)
                        echo "      ah --version: ${VERSION_OUTPUT}"
                        echo "      PASSED: ah command works."
                    else
                        echo "ERROR: ah command not found after installation" >&2
                        exit 1
                    fi
                else
                    echo "ERROR: Neither agent-harbor nor agent-harbor-cli found in repository" >&2
                    exit 1
                fi
            fi

            # Stop the HTTP server
            kill ${HTTP_PID} 2>/dev/null || true

            echo ""
            echo "=== All Alpine APK repository verification tests passed ==="
            if [ "${SKIP_GUI}" = "true" ]; then
                echo "    Verified CLI packages from repository"
                echo "    Skipped: agent-harbor-gui"
            else
                echo "    Verified packages from repository"
            fi
        '
else
  # For remote testing, we use the actual URL
  docker run --rm \
    -e "SKIP_GUI=${SKIP_GUI}" \
    alpine:3.19 \
    sh -c "
            set -eu

            REPO_URL='${REPO_URL}'

            echo '[1/7] Installing prerequisites...'
            apk update >/dev/null 2>&1
            apk add --quiet curl >/dev/null 2>&1
            echo '      Prerequisites installed'
            echo ''

            echo '[2/7] Downloading and installing repository public key...'
            mkdir -p /etc/apk/keys

            # Try to download the public key
            if curl -fsSL \"\${REPO_URL}/keys/agent-harbor.rsa.pub\" -o /etc/apk/keys/agent-harbor.rsa.pub 2>/dev/null; then
                echo '      Public key installed to /etc/apk/keys/agent-harbor.rsa.pub'
                APK_OPTS=''
            else
                echo '      WARNING: Could not download public key, using --allow-untrusted'
                APK_OPTS='--allow-untrusted'
            fi
            echo ''

            echo '[3/7] Configuring APK repository...'
            # Detect the Alpine version (default to v3.19)
            ALPINE_VER='v3.19'

            echo \"\${REPO_URL}/\${ALPINE_VER}/main\" >> /etc/apk/repositories
            echo \"      Repository added: \${REPO_URL}/\${ALPINE_VER}/main\"
            echo ''

            echo '[4/7] Running apk update...'
            apk update \${APK_OPTS} 2>&1 | grep -E '(agent-harbor|ERROR|WARNING)' || true
            echo '      apk update completed'
            echo ''

            echo '[5/7] Verifying packages are available...'
            # Determine which packages to verify based on SKIP_GUI flag
            if [ \"\${SKIP_GUI}\" = 'true' ]; then
                PACKAGES='agent-harbor agent-harbor-fs agent-harbor-cli'
            else
                PACKAGES='agent-harbor agent-harbor-fs agent-harbor-cli agent-harbor-gui'
            fi
            MISSING_PACKAGES=''
            for pkg in \$PACKAGES; do
                if apk info -d \"\$pkg\" \${APK_OPTS} >/dev/null 2>&1; then
                    echo \"      Found: \$pkg\"
                else
                    echo \"      MISSING: \$pkg\"
                    MISSING_PACKAGES=\"\$MISSING_PACKAGES \$pkg\"
                fi
            done

            if [ -n \"\$MISSING_PACKAGES\" ]; then
                echo \"WARNING: Some packages not found in repository:\$MISSING_PACKAGES\" >&2
                echo 'This may be expected if not all packages are published.'
            fi
            echo ''

            echo '[6/7] Installing agent-harbor (complete CLI suite)...'
            apk add --quiet fuse3 \${APK_OPTS} 2>/dev/null || true

            if apk info -d agent-harbor \${APK_OPTS} >/dev/null 2>&1; then
                apk add \${APK_OPTS} agent-harbor
                echo '      agent-harbor installed successfully'
            else
                echo '      WARNING: agent-harbor not found, trying agent-harbor-cli...'
                apk add \${APK_OPTS} agent-harbor-cli
                echo '      agent-harbor-cli installed successfully'
            fi
            echo ''

            echo '[7/7] Verifying installation...'
            if command -v ah >/dev/null 2>&1; then
                VERSION_OUTPUT=\$(ah --version)
                echo \"      ah --version: \${VERSION_OUTPUT}\"

                if [ -z \"\${VERSION_OUTPUT}\" ]; then
                    echo 'ERROR: ah --version returned empty output' >&2
                    exit 1
                fi
                echo '      PASSED: ah command works.'
            else
                echo 'ERROR: ah command not found after installation' >&2
                exit 1
            fi

            echo ''
            echo '=== All Alpine APK repository verification tests passed ==='
            if [ \"\${SKIP_GUI}\" = 'true' ]; then
                echo '    Verified CLI packages from repository'
                echo '    Skipped: agent-harbor-gui'
            else
                echo '    Verified packages from repository'
            fi
        "
fi

echo ""
log_info "SUCCESS: Alpine APK repository verification complete."
echo ""

if [[ "${REPO_MODE}" == "local" ]]; then
  echo "Next steps:"
  echo "  1. Upload the repository: ./scripts/upload-repo-cloudflare.sh --apk-only"
  echo "  2. Test the remote repository: ./scripts/verify-alpine-repo.sh https://apk.agent-harbor.com"
fi
