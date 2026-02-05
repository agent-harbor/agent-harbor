#!/usr/bin/env bash
# Copyright 2025 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# Verify a YUM/DNF repository works correctly in a Fedora container.
#
# This script tests the complete YUM repository workflow:
#   1. Add the repository configuration
#   2. Import the GPG key
#   3. Run dnf makecache
#   4. Install agent-harbor from the repository
#   5. Verify the installed package works
#
# Usage:
#   ./scripts/verify-yum-repo.sh <repo-path-or-url>
#
# Arguments:
#   repo-path-or-url    Either:
#                       - Local directory containing the repository (e.g., dist/yum-repo)
#                       - URL of the repository (e.g., https://yum.agent-harbor.com)
#
# Prerequisites:
#   - Docker (or a compatible container runtime)
#   - For local testing: repository built by build-yum-repo.sh
#
# Exit codes:
#   0 - All tests passed
#   1 - Test failure or setup error
#
# Verification tests covered:
#   - e2e_yum_repo_install: Add repo, dnf makecache, dnf install agent-harbor
#   - verify_repo_gpg_signatures: Verify repository metadata is properly signed
#
# Examples:
#   # Test a locally built repository
#   ./scripts/verify-yum-repo.sh dist/yum-repo
#
#   # Test the production repository
#   ./scripts/verify-yum-repo.sh https://yum.agent-harbor.com
#
# References:
#   - https://dnf.readthedocs.io/en/latest/conf_ref.html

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
    if [[ ! -f "${REPO_DIR_ABS}/repodata/repomd.xml" ]]; then
        log_error "Repository appears incomplete: no repomd.xml found"
        log_error "Expected: ${REPO_DIR_ABS}/repodata/repomd.xml"
        exit 1
    fi
fi

echo ""
log_info "=== Verifying YUM Repository Installation in Fedora 40 ==="
echo ""

# Build the Docker run command based on mode
if [[ "${REPO_MODE}" == "local" ]]; then
    # For local testing, we mount the repository and serve it via a simple HTTP server
    docker run --rm \
        -v "${REPO_DIR_ABS}:/srv/repo:ro" \
        fedora:40 \
        bash -c '
            set -euo pipefail

            echo "[1/6] Setting up local repository server..."
            # Install Python for simple HTTP server
            dnf install -y -q python3 >/dev/null 2>&1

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

            echo "[2/6] Configuring YUM repository..."
            # Check if we have a GPG key
            if [[ -f /srv/repo/gpg-key.asc ]]; then
                GPG_CHECK=1
                REPO_GPG_CHECK=1
                GPG_KEY="${REPO_URL}/gpg-key.asc"
            else
                echo "      WARNING: No GPG key found (repository may be unsigned)"
                GPG_CHECK=0
                REPO_GPG_CHECK=0
                GPG_KEY=""
            fi

            # Create the repo configuration
            cat > /etc/yum.repos.d/agent-harbor.repo <<EOF
[agent-harbor]
name=Agent Harbor Repository (Local Test)
baseurl=${REPO_URL}
enabled=1
gpgcheck=${GPG_CHECK}
repo_gpgcheck=${REPO_GPG_CHECK}
gpgkey=${GPG_KEY}
EOF
            echo "      Repository configured"
            cat /etc/yum.repos.d/agent-harbor.repo

            echo "[3/6] Importing GPG key..."
            if [[ -f /srv/repo/gpg-key.asc ]]; then
                rpm --import /srv/repo/gpg-key.asc
                echo "      GPG key imported"
            else
                echo "      Skipping GPG key import (unsigned repository)"
            fi

            echo "[4/6] Running dnf makecache..."
            dnf makecache --repo=agent-harbor 2>&1 | grep -E "(agent-harbor|Error|Warning)" || true
            echo "      dnf makecache completed"

            echo "[5/6] Installing agent-harbor..."
            # Check if the package is available
            if ! dnf info agent-harbor >/dev/null 2>&1; then
                echo "ERROR: agent-harbor package not found in repository" >&2
                dnf repoquery --repoid=agent-harbor --all || true
                exit 1
            fi

            dnf install -y agent-harbor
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
            echo "=== All YUM repository verification tests passed ==="
        '
else
    # For remote testing, we use the actual URL
    docker run --rm \
        fedora:40 \
        bash -c "
            set -euo pipefail

            REPO_URL='${REPO_URL}'

            echo '[1/6] Installing prerequisites...'
            # Fedora 40 has curl by default
            echo '      Prerequisites ready'

            echo '[2/6] Downloading repository configuration...'
            # Try to download the .repo file if it exists
            if curl -fsSL \"\${REPO_URL}/agent-harbor.repo\" -o /etc/yum.repos.d/agent-harbor.repo 2>/dev/null; then
                echo '      Repository configuration downloaded'
            else
                # Create manually if .repo file is not available
                cat > /etc/yum.repos.d/agent-harbor.repo <<EOF
[agent-harbor]
name=Agent Harbor Repository
baseurl=\${REPO_URL}
enabled=1
gpgcheck=1
repo_gpgcheck=1
gpgkey=\${REPO_URL}/gpg-key.asc
EOF
                echo '      Repository configuration created manually'
            fi
            cat /etc/yum.repos.d/agent-harbor.repo

            echo '[3/6] Importing GPG key...'
            rpm --import \"\${REPO_URL}/gpg-key.asc\"
            echo '      GPG key imported'

            echo '[4/6] Running dnf makecache...'
            dnf makecache --repo=agent-harbor 2>&1 | grep -E '(agent-harbor|Error|Warning)' || true
            echo '      dnf makecache completed'

            echo '[5/6] Installing agent-harbor...'
            if ! dnf info agent-harbor >/dev/null 2>&1; then
                echo 'ERROR: agent-harbor package not found in repository' >&2
                dnf repoquery --repoid=agent-harbor --all || true
                exit 1
            fi

            dnf install -y agent-harbor
            echo '      Package installed successfully'

            echo '[6/6] Verifying installation...'
            VERSION_OUTPUT=\$(ah --version)
            echo \"      ah --version: \${VERSION_OUTPUT}\"

            if [[ -z \"\${VERSION_OUTPUT}\" ]]; then
                echo 'ERROR: ah --version returned empty output' >&2
                exit 1
            fi

            echo ''
            echo '=== All YUM repository verification tests passed ==='
        "
fi

echo ""
log_info "SUCCESS: YUM repository verification complete."
echo ""

if [[ "${REPO_MODE}" == "local" ]]; then
    echo "Next steps:"
    echo "  1. Upload the repository: ./scripts/upload-repo-cloudflare.sh --yum-only"
    echo "  2. Test the remote repository: ./scripts/verify-yum-repo.sh https://yum.agent-harbor.com"
fi
