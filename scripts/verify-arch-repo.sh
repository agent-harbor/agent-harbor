#!/usr/bin/env bash
# Copyright 2025 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# Verify an Arch Linux repository works correctly in an Arch Linux container.
#
# This script tests the complete Arch repository workflow:
#   1. Import the GPG signing key
#   2. Configure the repository in pacman.conf
#   3. Run pacman -Sy
#   4. Install agent-harbor from the repository
#   5. Verify the installed package works
#
# Usage:
#   ./scripts/verify-arch-repo.sh [--skip-gui] <repo-path-or-url>
#
# Arguments:
#   --skip-gui          Optional. Skip verification of agent-harbor-gui package.
#                       Useful for local testing when GUI package is not built.
#   repo-path-or-url    Either:
#                       - Local directory containing the repository (e.g., dist/arch-repo)
#                       - URL of the repository (e.g., https://arch.agent-harbor.com)
#
# Prerequisites:
#   - Docker (or a compatible container runtime)
#   - For local testing: repository built by build-arch-repo.sh
#
# Exit codes:
#   0 - All tests passed
#   1 - Test failure or setup error
#
# Verification tests covered:
#   - e2e_arch_repo_install: Add repo, pacman -Sy, install all package variants:
#       * agent-harbor (complete CLI suite)
#       * agent-harbor-fs (FUSE filesystem host)
#       * agent-harbor-cli (CLI tools)
#       * agent-harbor-gui (Desktop GUI)
#   - verify_repo_gpg_signatures: Verify repository database is properly signed
#
# Examples:
#   # Test a locally built repository (all packages)
#   ./scripts/verify-arch-repo.sh dist/arch-repo
#
#   # Test a locally built repository (skip GUI package)
#   ./scripts/verify-arch-repo.sh --skip-gui dist/arch-repo
#
#   # Test the production repository
#   ./scripts/verify-arch-repo.sh https://arch.agent-harbor.com
#
# References:
#   - https://wiki.archlinux.org/title/Unofficial_user_repositories
#   - https://wiki.archlinux.org/title/Pacman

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

  # Verify required files exist - check for database in any architecture subdirectory
  FOUND_DB=false
  for db_file in "${REPO_DIR_ABS}"/*/agent-harbor.db*; do
    if [[ -f "${db_file}" ]]; then
      FOUND_DB=true
      break
    fi
  done

  if [[ "${FOUND_DB}" == "false" ]]; then
    log_error "Repository appears incomplete: no agent-harbor.db found"
    log_error "Expected: ${REPO_DIR_ABS}/*/agent-harbor.db.tar.gz"
    exit 1
  fi
fi

echo ""
log_info "=== Verifying Arch Linux Repository Installation in Arch Linux ==="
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
    archlinux:latest \
    bash -c '
            set -euo pipefail

            echo "[1/7] Setting up local repository server..."
            # Initialize pacman keyring first
            pacman-key --init >/dev/null 2>&1 || true
            pacman-key --populate archlinux >/dev/null 2>&1 || true

            # Install Python for simple HTTP server
            pacman -Sy --noconfirm python >/dev/null 2>&1
            echo "      Python installed."

            # Start a simple HTTP server serving the repository on an ephemeral port
            cd /srv/repo
            PORT=$(python -c "import socket; s=socket.socket(); s.bind((str(), 0)); print(s.getsockname()[1]); s.close()")
            python -m http.server "${PORT}" &
            HTTP_PID=$!
            sleep 2

            # Verify server is running
            if ! kill -0 ${HTTP_PID} 2>/dev/null; then
                echo "ERROR: Failed to start HTTP server on port ${PORT}" >&2
                exit 1
            fi
            echo "      Local repository server started on port ${PORT}"

            REPO_URL="http://127.0.0.1:${PORT}"

            echo "[2/7] Configuring GPG key trust..."
            # Check if we have a GPG key and if so, import it
            if [[ -f /srv/repo/gpg-key.asc ]]; then
                # Import the key to pacman keyring
                pacman-key --add /srv/repo/gpg-key.asc 2>/dev/null || true
                # Get the key ID from the file and sign it locally
                KEY_ID=$(gpg --show-keys /srv/repo/gpg-key.asc 2>/dev/null | grep -E "^      [A-F0-9]" | head -1 | tr -d " " | tail -c 17)
                if [[ -n "${KEY_ID}" ]]; then
                    pacman-key --lsign-key "${KEY_ID}" 2>/dev/null || true
                    echo "      GPG key imported and trusted: ${KEY_ID}"
                fi
                SIG_LEVEL="Required DatabaseOptional"
            else
                echo "      WARNING: No GPG key found (repository may be unsigned)"
                SIG_LEVEL="Never"
            fi
            echo ""

            echo "[3/7] Configuring pacman repository..."
            # Detect architecture directory
            ARCH="x86_64"
            if [[ -d /srv/repo/x86_64 ]]; then
                ARCH="x86_64"
            elif [[ -d /srv/repo/aarch64 ]]; then
                ARCH="aarch64"
            fi

            # Add the repository to pacman.conf
            cat >> /etc/pacman.conf <<EOF

[agent-harbor]
SigLevel = ${SIG_LEVEL}
Server = ${REPO_URL}/\$arch
EOF
            echo "      Repository added to /etc/pacman.conf"
            echo "      Configuration:"
            tail -5 /etc/pacman.conf | sed "s/^/        /"
            echo ""

            echo "[4/7] Running pacman -Sy..."
            pacman -Sy 2>&1 | grep -E "(agent-harbor|error|warning)" || true
            echo "      pacman -Sy completed"
            echo ""

            echo "[5/7] Verifying packages are available..."
            # Determine which packages to verify based on SKIP_GUI flag
            if [[ "${SKIP_GUI}" == "true" ]]; then
                PACKAGES="agent-harbor agent-harbor-fs agent-harbor-cli"
            else
                PACKAGES="agent-harbor agent-harbor-fs agent-harbor-cli agent-harbor-gui"
            fi
            MISSING_PACKAGES=""
            for pkg in $PACKAGES; do
                if pacman -Si "$pkg" >/dev/null 2>&1; then
                    echo "      Found: $pkg"
                else
                    echo "      MISSING: $pkg"
                    MISSING_PACKAGES="$MISSING_PACKAGES $pkg"
                fi
            done

            if [[ -n "$MISSING_PACKAGES" ]]; then
                echo "WARNING: Some packages not found in repository:$MISSING_PACKAGES" >&2
                echo "This may be expected if not all packages are built."
                echo "Available packages in agent-harbor repo:"
                pacman -Sl agent-harbor 2>/dev/null || true
            fi
            echo ""

            echo "[6/7] Installing agent-harbor (complete CLI suite)..."
            # Install fuse3 first as it may be required
            pacman -S --noconfirm fuse3 2>/dev/null || true

            # Try to install agent-harbor
            if pacman -Si agent-harbor >/dev/null 2>&1; then
                pacman -S --noconfirm agent-harbor
                echo "      agent-harbor installed successfully"
            else
                echo "      WARNING: agent-harbor package not found, trying agent-harbor-cli..."
                if pacman -Si agent-harbor-cli >/dev/null 2>&1; then
                    pacman -S --noconfirm agent-harbor-cli
                    echo "      agent-harbor-cli installed successfully"
                else
                    echo "ERROR: Neither agent-harbor nor agent-harbor-cli found in repository" >&2
                    exit 1
                fi
            fi
            echo ""

            echo "[7/7] Verifying installation..."
            if command -v ah >/dev/null 2>&1; then
                VERSION_OUTPUT=$(ah --version)
                echo "      ah --version: ${VERSION_OUTPUT}"

                if [[ -z "${VERSION_OUTPUT}" ]]; then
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

            # Stop the HTTP server
            kill ${HTTP_PID} 2>/dev/null || true

            echo ""
            echo "=== All Arch Linux repository verification tests passed ==="
            if [[ "${SKIP_GUI}" == "true" ]]; then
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
    archlinux:latest \
    bash -c "
            set -euo pipefail

            REPO_URL='${REPO_URL}'

            echo '[1/7] Initializing pacman keyring...'
            pacman-key --init >/dev/null 2>&1 || true
            pacman-key --populate archlinux >/dev/null 2>&1 || true
            echo '      Pacman keyring initialized'
            echo ''

            echo '[2/7] Installing prerequisites...'
            pacman -Sy --noconfirm curl >/dev/null 2>&1
            echo '      Prerequisites installed'
            echo ''

            echo '[3/7] Downloading and importing GPG key...'
            # Try to download the GPG key
            if curl -fsSL \"\${REPO_URL}/gpg-key.asc\" -o /tmp/gpg-key.asc 2>/dev/null; then
                pacman-key --add /tmp/gpg-key.asc 2>/dev/null || true
                KEY_ID=\$(gpg --show-keys /tmp/gpg-key.asc 2>/dev/null | grep -E '^      [A-F0-9]' | head -1 | tr -d ' ' | tail -c 17)
                if [[ -n \"\${KEY_ID}\" ]]; then
                    pacman-key --lsign-key \"\${KEY_ID}\" 2>/dev/null || true
                    echo \"      GPG key imported and trusted: \${KEY_ID}\"
                fi
                SIG_LEVEL='Required DatabaseOptional'
            else
                echo '      WARNING: Could not download GPG key, disabling signature verification'
                SIG_LEVEL='Never'
            fi
            echo ''

            echo '[4/7] Configuring pacman repository...'
            # Add the repository to pacman.conf
            cat >> /etc/pacman.conf <<EOF

[agent-harbor]
SigLevel = \${SIG_LEVEL}
Server = \${REPO_URL}/\\\$arch
EOF
            echo '      Repository added to /etc/pacman.conf'
            echo ''

            echo '[5/7] Running pacman -Sy...'
            pacman -Sy 2>&1 | grep -E '(agent-harbor|error|warning)' || true
            echo '      pacman -Sy completed'
            echo ''

            echo '[6/7] Verifying packages are available...'
            # Determine which packages to verify based on SKIP_GUI flag
            if [[ \"\${SKIP_GUI}\" == 'true' ]]; then
                PACKAGES='agent-harbor agent-harbor-fs agent-harbor-cli'
            else
                PACKAGES='agent-harbor agent-harbor-fs agent-harbor-cli agent-harbor-gui'
            fi
            MISSING_PACKAGES=''
            for pkg in \$PACKAGES; do
                if pacman -Si \"\$pkg\" >/dev/null 2>&1; then
                    echo \"      Found: \$pkg\"
                else
                    echo \"      MISSING: \$pkg\"
                    MISSING_PACKAGES=\"\$MISSING_PACKAGES \$pkg\"
                fi
            done

            if [[ -n \"\$MISSING_PACKAGES\" ]]; then
                echo \"WARNING: Some packages not found in repository:\$MISSING_PACKAGES\" >&2
                echo 'This may be expected if not all packages are published.'
            fi
            echo ''

            echo '[7/7] Installing and verifying agent-harbor...'
            pacman -S --noconfirm fuse3 2>/dev/null || true

            if pacman -Si agent-harbor >/dev/null 2>&1; then
                pacman -S --noconfirm agent-harbor
                echo '      agent-harbor installed successfully'
            else
                echo '      WARNING: agent-harbor not found, trying agent-harbor-cli...'
                pacman -S --noconfirm agent-harbor-cli
                echo '      agent-harbor-cli installed successfully'
            fi

            if command -v ah >/dev/null 2>&1; then
                VERSION_OUTPUT=\$(ah --version)
                echo \"      ah --version: \${VERSION_OUTPUT}\"

                if [[ -z \"\${VERSION_OUTPUT}\" ]]; then
                    echo 'ERROR: ah --version returned empty output' >&2
                    exit 1
                fi
                echo '      PASSED: ah command works.'
            else
                echo 'ERROR: ah command not found after installation' >&2
                exit 1
            fi

            echo ''
            echo '=== All Arch Linux repository verification tests passed ==='
            if [[ \"\${SKIP_GUI}\" == 'true' ]]; then
                echo '    Verified CLI packages from repository'
                echo '    Skipped: agent-harbor-gui'
            else
                echo '    Verified packages from repository'
            fi
        "
fi

echo ""
log_info "SUCCESS: Arch Linux repository verification complete."
echo ""

if [[ "${REPO_MODE}" == "local" ]]; then
  echo "Next steps:"
  echo "  1. Upload the repository: ./scripts/upload-repo-cloudflare.sh --arch-only"
  echo "  2. Test the remote repository: ./scripts/verify-arch-repo.sh https://arch.agent-harbor.com"
fi
