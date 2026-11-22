#!/usr/bin/env bash
# Copyright 2025 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# Verify an Alpine APK repository works correctly in an Alpine Linux container.
#
# This script tests the complete APK repository workflow:
#   1. Install the repository public key (or, for an unsigned repository,
#      allow untrusted indexes)
#   2. Configure the repository line install/install-native.sh writes
#   3. Run apk update (a repository apk cannot read fails here)
#   4. Install one package variant from the repository
#   5. Verify that `ah --version` and `oq --version` work and that /usr/bin/ah
#      and /usr/bin/oq belong to that package (scripts/lib/verify-installed-cli.sh)
#
# Usage:
#   ./scripts/verify-alpine-repo.sh [--skip-gui] [--package NAME] <repo-path-or-url>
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
# Examples:
#   # Test a locally built repository
#   ./scripts/verify-alpine-repo.sh dist/apk-repo
#
#   # Test the unified package of a locally built repository, without the GUI
#   ./scripts/verify-alpine-repo.sh --skip-gui --package agent-harbor dist/apk-repo
#
#   # Test the production repository
#   ./scripts/verify-alpine-repo.sh https://apk.agent-harbor.com
#
# References:
#   - https://wiki.alpinelinux.org/wiki/Repositories
#   - https://wiki.alpinelinux.org/wiki/Alpine_Package_Keeper

set -euo pipefail

# The installed-package check shared by the four repository scripts; the
# docker run mounts it read-only at /opt/ah-verify.
SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
VERIFY_HELPER="${SCRIPT_DIR}/lib/verify-installed-cli.sh"

# The Alpine branch the repository is built for (build-alpine-repo.sh's
# default) and the installer's APK_ALPINE_BRANCH; the container runs it too.
ALPINE_BRANCH="v3.19"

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

  # build-alpine-repo.sh writes <branch>/main/<arch>/APKINDEX.tar.gz.
  FOUND_INDEX=false
  for index in "${REPO_DIR_ABS}/${ALPINE_BRANCH}"/main/*/APKINDEX.tar.gz; do
    if [[ -f "${index}" ]]; then
      FOUND_INDEX=true
      break
    fi
  done

  if [[ "${FOUND_INDEX}" == "false" ]]; then
    log_error "Repository appears incomplete: no APKINDEX.tar.gz found"
    log_error "Expected: ${REPO_DIR_ABS}/${ALPINE_BRANCH}/main/<arch>/APKINDEX.tar.gz"
    exit 1
  fi
  DOCKER_ARGS+=(-v "${REPO_DIR_ABS}:/srv/repo:ro")
fi

echo ""
log_info "=== Verifying Alpine APK Repository Installation of ${PACKAGE} in Alpine Linux ==="
echo ""

# One container script for both modes; only the repository URL differs. It is
# single-quoted, and every input reaches it as an environment variable, so
# nothing in it is expanded by this shell. Alpine's sh is busybox ash.
docker run --rm \
  "${DOCKER_ARGS[@]}" \
  -e "REPO_MODE=${REPO_MODE}" \
  -e "REPO_URL=${REPO_URL}" \
  -e "SKIP_GUI=${SKIP_GUI}" \
  -e "PACKAGE=${PACKAGE}" \
  -e "ALPINE_BRANCH=${ALPINE_BRANCH}" \
  "alpine:${ALPINE_BRANCH#v}" \
  sh -c '
    set -eu

    echo "[1/6] Installing prerequisites..."
    apk add --quiet curl python3 >/dev/null

    HTTP_PID=""
    if [ "${REPO_MODE}" = "local" ]; then
        # Serve the repository over HTTP, as the real one is served.
        cd /srv/repo
        PORT=$(python3 -c "import socket; s=socket.socket(); s.bind((str(), 0)); print(s.getsockname()[1]); s.close()")
        python3 -m http.server "${PORT}" >/dev/null 2>&1 &
        HTTP_PID=$!
        sleep 2
        if ! kill -0 "${HTTP_PID}" 2>/dev/null; then
            echo "ERROR: Failed to start HTTP server on port ${PORT}" >&2
            exit 1
        fi
        REPO_URL="http://127.0.0.1:${PORT}"
        echo "      Local repository served at ${REPO_URL}"
    fi

    echo "[2/6] Installing repository public key..."
    # /etc/apk/keys already holds the Alpine release keys, so what decides is
    # whether the repository publishes one (install/install-native.sh reads
    # the same URL).
    if curl -fsSL "${REPO_URL}/keys/agent-harbor.rsa.pub" -o /etc/apk/keys/agent-harbor.rsa.pub 2>/dev/null; then
        echo "      Installed /etc/apk/keys/agent-harbor.rsa.pub"
        APK_OPTS=""
    else
        rm -f /etc/apk/keys/agent-harbor.rsa.pub
        # The repository is unsigned today: the release builds it with
        # build-alpine-repo-unsigned. Until it is signed
        # (issues/2026-11-12-the-arch-and-alpine-repositories-are-unsigned-x86-64-only-and-their-documented-key-urls-answer-404.org,
        # IS-M4), the only way to install from it is --allow-untrusted.
        echo "      WARNING: no keys/agent-harbor.rsa.pub: the repository is unsigned, so --allow-untrusted"
        APK_OPTS="--allow-untrusted"
    fi

    echo "[3/6] Configuring APK repository..."
    # The line install/install-native.sh (plan_apk) writes.
    echo "${REPO_URL}/${ALPINE_BRANCH}/main" >>/etc/apk/repositories
    echo "      Repository added: ${REPO_URL}/${ALPINE_BRANCH}/main"

    echo "[4/6] Running apk update..."
    # shellcheck disable=SC2086 # APK_OPTS is empty or one flag
    apk update ${APK_OPTS}

    echo "[5/6] Verifying packages are available..."
    PACKAGES="agent-harbor agent-harbor-fs agent-harbor-cli"
    [ "${SKIP_GUI}" = "true" ] || PACKAGES="${PACKAGES} agent-harbor-gui"
    for pkg in ${PACKAGES}; do
        if [ -n "$(apk search ${APK_OPTS} -x "${pkg}")" ]; then
            echo "      Found: ${pkg}"
        else
            echo "      WARNING: not in the repository: ${pkg}" >&2
        fi
    done
    if [ -z "$(apk search ${APK_OPTS} -x "${PACKAGE}")" ]; then
        echo "ERROR: ${PACKAGE} is not in the repository. It holds:" >&2
        apk search ${APK_OPTS} agent-harbor >&2 || true
        exit 1
    fi

    echo "[6/6] Installing ${PACKAGE} and verifying it..."
    apk add ${APK_OPTS} "${PACKAGE}"
    . /opt/ah-verify/verify-installed-cli.sh
    verify_installed_cli apk "${PACKAGE}"

    if [ -n "${HTTP_PID}" ]; then kill "${HTTP_PID}" 2>/dev/null || true; fi
    echo ""
    echo "=== Alpine APK repository verification passed: ${PACKAGE} ==="
  '

echo ""
log_info "SUCCESS: Alpine APK repository verification complete."
echo ""

if [[ "${REPO_MODE}" == "local" ]]; then
  echo "Next steps:"
  echo "  1. Upload the repository: ./scripts/upload-repo-cloudflare.sh --apk-only"
  echo "  2. Test the remote repository: ./scripts/verify-alpine-repo.sh https://apk.agent-harbor.com"
fi
