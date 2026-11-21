#!/usr/bin/env bash
# Copyright 2025 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# Verify an Arch Linux repository works correctly in an Arch Linux container.
#
# This script tests the complete Arch repository workflow:
#   1. Import the GPG signing key (or, for an unsigned repository, trust it)
#   2. Configure the repository in pacman.conf, as install/install-native.sh does
#   3. Run pacman -Sy (a repository pacman cannot sync fails here)
#   4. Install one package variant from the repository
#   5. Verify that `ah --version` and `oq --version` work and that /usr/bin/ah
#      and /usr/bin/oq belong to that package (scripts/lib/verify-installed-cli.sh)
#
# Usage:
#   ./scripts/verify-arch-repo.sh [--skip-gui] [--package NAME] <repo-path-or-url>
#
# Arguments:
#   --skip-gui          Optional. Do not look for the agent-harbor-gui package.
#                       Useful for local testing when GUI package is not built.
#   --package NAME      Optional. The variant to install: agent-harbor-cli
#                       (default) or agent-harbor. Exactly this package is
#                       installed; the two own the same /usr/bin files, so
#                       they are never installed together, and a missing one
#                       fails instead of falling back to the other.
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
# Examples:
#   # Test a locally built repository
#   ./scripts/verify-arch-repo.sh dist/arch-repo
#
#   # Test the unified package of a locally built repository, without the GUI
#   ./scripts/verify-arch-repo.sh --skip-gui --package agent-harbor dist/arch-repo
#
#   # Test the production repository
#   ./scripts/verify-arch-repo.sh https://arch.agent-harbor.com
#
# References:
#   - https://wiki.archlinux.org/title/Unofficial_user_repositories
#   - https://man.archlinux.org/man/pacman.conf.5 (SigLevel, Server)

set -euo pipefail

# The installed-package check shared by the four repository scripts; the
# docker run mounts it read-only at /opt/ah-verify.
SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
VERIFY_HELPER="${SCRIPT_DIR}/lib/verify-installed-cli.sh"

USAGE="Usage: $0 [--skip-gui] [--package NAME] <repo-path-or-url>"

# Parse arguments
SKIP_GUI=false
PACKAGE=agent-harbor-cli
REPO_ARG=""

while [[ $# -gt 0 ]]; do
  case "$1" in
  --skip-gui)
    SKIP_GUI=true
    shift
    ;;
  --package)
    if [[ $# -lt 2 || -z "$2" || "$2" == -* ]]; then
      echo "--package needs a package name" >&2
      echo "$USAGE" >&2
      exit 1
    fi
    PACKAGE="$2"
    shift 2
    ;;
  --help | -h)
    echo "$USAGE"
    echo ""
    echo "Options:"
    echo "  --skip-gui        Do not look for the agent-harbor-gui package"
    echo "  --package NAME    Install NAME (default: agent-harbor-cli; or agent-harbor)"
    echo "  --help, -h        Show this help message"
    exit 0
    ;;
  -*)
    echo "Unknown option: $1" >&2
    echo "$USAGE" >&2
    exit 1
    ;;
  *)
    REPO_ARG="$1"
    shift
    ;;
  esac
done

if [[ -z "${REPO_ARG}" ]]; then
  echo "$USAGE" >&2
  exit 1
fi

# Color output helpers
if [[ -t 1 ]] && [[ "${CI:-}" != "true" ]]; then
  RED='\033[0;31m'
  GREEN='\033[0;32m'
  NC='\033[0m'
else
  RED=''
  GREEN=''
  NC=''
fi

log_info() { echo -e "${GREEN}[INFO]${NC} $*"; }
log_error() { echo -e "${RED}[ERROR]${NC} $*" >&2; }

DOCKER_ARGS=(-v "${VERIFY_HELPER}:/opt/ah-verify/verify-installed-cli.sh:ro")

# Determine if we're testing a local directory or a remote URL
if [[ "${REPO_ARG}" =~ ^https?:// ]]; then
  REPO_MODE="remote"
  REPO_URL="${REPO_ARG}"
  log_info "Testing remote repository: ${REPO_URL}"
else
  REPO_MODE="local"
  REPO_URL=""
  REPO_DIR="${REPO_ARG}"

  if [[ ! -d "${REPO_DIR}" ]]; then
    log_error "Repository directory does not exist: ${REPO_DIR}"
    exit 1
  fi

  # Resolve to absolute path for Docker bind-mount
  REPO_DIR_ABS="$(cd "${REPO_DIR}" && pwd)"
  log_info "Testing local repository: ${REPO_DIR_ABS}"

  # pacman fetches <arch>/agent-harbor.db, which build-arch-repo.sh writes as
  # a regular copy of agent-harbor.db.tar.gz.
  FOUND_DB=false
  for db_file in "${REPO_DIR_ABS}"/*/agent-harbor.db; do
    if [[ -f "${db_file}" ]]; then
      FOUND_DB=true
      break
    fi
  done

  if [[ "${FOUND_DB}" == "false" ]]; then
    log_error "Repository appears incomplete: no agent-harbor.db found"
    log_error "Expected: ${REPO_DIR_ABS}/<arch>/agent-harbor.db"
    exit 1
  fi
  DOCKER_ARGS+=(-v "${REPO_DIR_ABS}:/srv/repo:ro")
fi

echo ""
log_info "=== Verifying Arch Linux Repository Installation of ${PACKAGE} in Arch Linux ==="
echo ""

# One container script for both modes; only the repository URL and the key
# source differ. It is single-quoted, and every input reaches it as an
# environment variable, so nothing in it is expanded by this shell.
docker run --rm \
  "${DOCKER_ARGS[@]}" \
  -e "REPO_MODE=${REPO_MODE}" \
  -e "REPO_URL=${REPO_URL}" \
  -e "SKIP_GUI=${SKIP_GUI}" \
  -e "PACKAGE=${PACKAGE}" \
  archlinux:latest \
  bash -c '
    set -euo pipefail

    echo "[1/6] Initializing pacman keyring and upgrading the image..."
    pacman-key --init >/dev/null 2>&1
    pacman-key --populate archlinux >/dev/null 2>&1
    # A full upgrade: Arch does not support partial upgrades, and on an older
    # image `pacman -Sy <pkg>` fails on file conflicts
    # (https://wiki.archlinux.org/title/System_maintenance#Partial_upgrades_are_unsupported).
    pacman -Syu --noconfirm --needed python >/dev/null

    if [[ "${REPO_MODE}" == "local" ]]; then
        # Serve the repository over HTTP, as the real one is served.
        cd /srv/repo
        PORT=$(python -c "import socket; s=socket.socket(); s.bind((str(), 0)); print(s.getsockname()[1]); s.close()")
        python -m http.server "${PORT}" >/dev/null 2>&1 &
        HTTP_PID=$!
        sleep 2
        if ! kill -0 "${HTTP_PID}" 2>/dev/null; then
            echo "ERROR: Failed to start HTTP server on port ${PORT}" >&2
            exit 1
        fi
        REPO_URL="http://127.0.0.1:${PORT}"
        echo "      Local repository served at ${REPO_URL}"
    fi

    echo "[2/6] Configuring GPG key trust..."
    KEY_FILE=/tmp/agent-harbor-gpg-key.asc
    if ! curl -fsSL "${REPO_URL}/gpg-key.asc" -o "${KEY_FILE}" 2>/dev/null; then
        KEY_FILE=""
    fi
    if [[ -n "${KEY_FILE}" ]]; then
        pacman-key --add "${KEY_FILE}"
        KEY_ID=$(gpg --show-keys --with-colons "${KEY_FILE}" | grep -m1 "^fpr:" | cut -d: -f10)
        pacman-key --lsign-key "${KEY_ID}"
        echo "      GPG key imported and trusted: ${KEY_ID}"
        SIG_LEVEL="Required DatabaseOptional"
    else
        # The repository is unsigned today: the release builds it with
        # build-arch-repo-unsigned. Until it is signed
        # (issues/2026-11-12-the-arch-and-alpine-repositories-are-unsigned-x86-64-only-and-their-documented-key-urls-answer-404.org,
        # IS-M4), the only way to install from it is to skip the checks.
        echo "      WARNING: no gpg-key.asc: the repository is unsigned, so SigLevel = Never"
        SIG_LEVEL="Never"
    fi

    echo "[3/6] Configuring pacman repository..."
    # The Server line install/install-native.sh (plan_pacman) writes: the
    # repository is <url>/<arch>/agent-harbor.db and pacman expands $arch.
    printf "\n[agent-harbor]\nSigLevel = %s\nServer = %s/\$arch\n" "${SIG_LEVEL}" "${REPO_URL}" >>/etc/pacman.conf
    tail -3 /etc/pacman.conf | sed "s/^/        /"

    echo "[4/6] Running pacman -Sy..."
    pacman -Sy --noconfirm

    echo "[5/6] Verifying packages are available..."
    PACKAGES="agent-harbor agent-harbor-fs agent-harbor-cli"
    [[ "${SKIP_GUI}" == "true" ]] || PACKAGES="${PACKAGES} agent-harbor-gui"
    for pkg in ${PACKAGES}; do
        if pacman -Si "agent-harbor/${pkg}" >/dev/null 2>&1; then
            echo "      Found: ${pkg}"
        else
            echo "      WARNING: not in the repository: ${pkg}" >&2
        fi
    done
    if ! pacman -Si "agent-harbor/${PACKAGE}" >/dev/null 2>&1; then
        echo "ERROR: ${PACKAGE} is not in the agent-harbor repository. It holds:" >&2
        pacman -Sl agent-harbor >&2 || true
        exit 1
    fi

    echo "[6/6] Installing ${PACKAGE} and verifying it..."
    # As install/install-native.sh does: one full upgrade that installs it.
    pacman -Syu --noconfirm --needed "agent-harbor/${PACKAGE}"
    . /opt/ah-verify/verify-installed-cli.sh
    verify_installed_cli pacman "${PACKAGE}"

    if [[ -n "${HTTP_PID:-}" ]]; then kill "${HTTP_PID}" 2>/dev/null || true; fi
    echo ""
    echo "=== Arch Linux repository verification passed: ${PACKAGE} ==="
  '

echo ""
log_info "SUCCESS: Arch Linux repository verification complete."
echo ""

if [[ "${REPO_MODE}" == "local" ]]; then
  echo "Next steps:"
  echo "  1. Upload the repository: ./scripts/upload-repo-cloudflare.sh --arch-only"
  echo "  2. Test the remote repository: ./scripts/verify-arch-repo.sh https://arch.agent-harbor.com"
fi
