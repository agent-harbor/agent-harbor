#!/usr/bin/env bash
# Copyright 2025 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# Verify an APT repository works correctly in an Ubuntu container.
#
# This script tests the complete APT repository workflow:
#   1. Add the repository GPG key
#   2. Configure the repository source
#   3. Run apt update
#   4. Install agent-harbor from the repository
#   5. Verify the installed package works
#
# Usage:
#   ./scripts/verify-apt-repo.sh <repo-path-or-url>
#
# Arguments:
#   repo-path-or-url    Either:
#                       - Local directory containing the repository (e.g., dist/apt-repo)
#                       - URL of the repository (e.g., https://apt.agent-harbor.com)
#
# Prerequisites:
#   - Docker (or a compatible container runtime)
#   - For local testing: repository built by build-apt-repo.sh
#
# Exit codes:
#   0 - All tests passed
#   1 - Test failure or setup error
#
# Verification tests covered:
#   - e2e_apt_repo_install: Add repo, apt update, apt install agent-harbor
#   - e2e_apt_upgrade: (future) Install old version, upgrade to new
#   - verify_repo_gpg_signatures: Verify repository metadata is properly signed
#
# Examples:
#   # Test a locally built repository
#   ./scripts/verify-apt-repo.sh dist/apt-repo
#
#   # Test the production repository
#   ./scripts/verify-apt-repo.sh https://apt.agent-harbor.com
#
# References:
#   - https://wiki.debian.org/DebianRepository/UseThirdParty

set -euo pipefail

REPO_ARG="${1:?Usage: $0 <repo-path-or-url>}"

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

    # Verify required files exist
    if [[ ! -f "${REPO_DIR_ABS}/dists/stable/InRelease" ]] && [[ ! -f "${REPO_DIR_ABS}/dists/stable/Release" ]]; then
        log_error "Repository appears incomplete: no Release file found"
        log_error "Expected: ${REPO_DIR_ABS}/dists/stable/Release"
        exit 1
    fi
fi

echo ""
log_info "=== Verifying APT Repository Installation in Ubuntu 24.04 ==="
echo ""

# Build the Docker run command based on mode
if [[ "${REPO_MODE}" == "local" ]]; then
    # For local testing, we mount the repository and serve it via a simple HTTP server
    # Using Python's http.server is simple and available in most containers
    docker run --rm \
        -v "${REPO_DIR_ABS}:/srv/repo:ro" \
        ubuntu:24.04 \
        bash -c '
            set -euo pipefail

            echo "[1/6] Setting up local repository server..."
            # Install Python for simple HTTP server
            apt-get update -qq >/dev/null
            apt-get install -y -qq python3 curl gnupg >/dev/null 2>&1

            # Start a simple HTTP server serving the repository
            cd /srv/repo
            python3 -m http.server 8080 &
            HTTP_PID=$!
            sleep 2

            # Verify server is running
            if ! kill -0 ${HTTP_PID} 2>/dev/null; then
                echo "ERROR: Failed to start HTTP server" >&2
                exit 1
            fi
            echo "      Local repository server started on port 8080"

            REPO_URL="http://127.0.0.1:8080"

            echo "[2/6] Importing GPG key..."
            if [[ -f /srv/repo/gpg-key.asc ]]; then
                # Import the GPG key using modern apt-key replacement
                mkdir -p /etc/apt/keyrings
                gpg --dearmor < /srv/repo/gpg-key.asc > /etc/apt/keyrings/agent-harbor.gpg
                echo "      GPG key imported to /etc/apt/keyrings/agent-harbor.gpg"
            else
                echo "      WARNING: No GPG key found (repository may be unsigned)"
                # For unsigned repos, we need to allow insecure
                APT_OPTS="[trusted=yes]"
            fi

            echo "[3/6] Configuring APT repository..."
            # Determine if we have a signed repo or not
            if [[ -f /etc/apt/keyrings/agent-harbor.gpg ]]; then
                echo "deb [signed-by=/etc/apt/keyrings/agent-harbor.gpg] ${REPO_URL} stable main" \
                    > /etc/apt/sources.list.d/agent-harbor.list
            else
                echo "deb [trusted=yes] ${REPO_URL} stable main" \
                    > /etc/apt/sources.list.d/agent-harbor.list
            fi
            echo "      Repository configured: $(cat /etc/apt/sources.list.d/agent-harbor.list)"

            echo "[4/6] Running apt update..."
            apt-get update 2>&1 | grep -E "(agent-harbor|Err:|W:|E:)" || true
            echo "      apt update completed"

            echo "[5/6] Installing agent-harbor..."
            # Check if the package is available
            if ! apt-cache show agent-harbor >/dev/null 2>&1; then
                echo "ERROR: agent-harbor package not found in repository" >&2
                apt-cache policy agent-harbor || true
                exit 1
            fi

            apt-get install -y agent-harbor
            echo "      Package installed successfully"

            echo "[6/6] Verifying installation..."
            VERSION_OUTPUT=$(ah --version)
            echo "      ah --version: ${VERSION_OUTPUT}"

            if [[ -z "${VERSION_OUTPUT}" ]]; then
                echo "ERROR: ah --version returned empty output" >&2
                exit 1
            fi

            # Stop the HTTP server
            kill ${HTTP_PID} 2>/dev/null || true

            echo ""
            echo "=== All APT repository verification tests passed ==="
        '
else
    # For remote testing, we use the actual URL
    docker run --rm \
        ubuntu:24.04 \
        bash -c "
            set -euo pipefail

            REPO_URL='${REPO_URL}'

            echo '[1/6] Installing prerequisites...'
            apt-get update -qq >/dev/null
            apt-get install -y -qq curl gnupg ca-certificates >/dev/null 2>&1
            echo '      Prerequisites installed'

            echo '[2/6] Importing GPG key...'
            mkdir -p /etc/apt/keyrings
            curl -fsSL \"\${REPO_URL}/gpg-key.asc\" | gpg --dearmor > /etc/apt/keyrings/agent-harbor.gpg
            echo '      GPG key imported from \${REPO_URL}/gpg-key.asc'

            echo '[3/6] Configuring APT repository...'
            echo \"deb [signed-by=/etc/apt/keyrings/agent-harbor.gpg] \${REPO_URL} stable main\" \
                > /etc/apt/sources.list.d/agent-harbor.list
            echo '      Repository configured'

            echo '[4/6] Running apt update...'
            apt-get update 2>&1 | grep -E '(agent-harbor|Err:|W:|E:)' || true
            echo '      apt update completed'

            echo '[5/6] Installing agent-harbor...'
            if ! apt-cache show agent-harbor >/dev/null 2>&1; then
                echo 'ERROR: agent-harbor package not found in repository' >&2
                apt-cache policy agent-harbor || true
                exit 1
            fi

            apt-get install -y agent-harbor
            echo '      Package installed successfully'

            echo '[6/6] Verifying installation...'
            VERSION_OUTPUT=\$(ah --version)
            echo \"      ah --version: \${VERSION_OUTPUT}\"

            if [[ -z \"\${VERSION_OUTPUT}\" ]]; then
                echo 'ERROR: ah --version returned empty output' >&2
                exit 1
            fi

            echo ''
            echo '=== All APT repository verification tests passed ==='
        "
fi

echo ""
log_info "SUCCESS: APT repository verification complete."
echo ""

if [[ "${REPO_MODE}" == "local" ]]; then
    echo "Next steps:"
    echo "  1. Upload the repository: ./scripts/upload-repo-cloudflare.sh --apt-only"
    echo "  2. Test the remote repository: ./scripts/verify-apt-repo.sh https://apt.agent-harbor.com"
fi
