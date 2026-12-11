#!/usr/bin/env bash
# Copyright 2025 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# Verify an Alpine APK repository works correctly in an Alpine Linux container.
#
# This script tests the complete APK repository workflow, with signature
# checking on and never --allow-untrusted (specs/Packaging.md § "Signed Arch
# and Alpine repositories"):
#   1. For a local repository, check every signature on the host first: each
#      APKINDEX.tar.gz and each .apk must carry an RSA256 signature by a key
#      of the trusted keys directory (--keys-dir, default packaging/keys/apk/;
#      scripts/apk_keys.py). A missing or invalid one fails here.
#   2. Download each trusted key from the repository's keys/, require it to
#      be byte for byte the trusted file, and install it in /etc/apk/keys, as
#      install/install-native.sh does
#   3. Configure the repository line install/install-native.sh writes
#   4. Run apk update (an unsigned or untrusted index fails here), and, for a
#      local repository, `apk verify` every package
#   5. Install agent-harbor-keys and one package from the repository
#   6. Verify that `ah --version` and `oq --version` work, that /usr/bin/ah
#      and /usr/bin/oq belong to that package (scripts/lib/verify-installed-cli.sh),
#      and that agent-harbor-keys owns each key file
#
# Usage:
#   ./scripts/verify-alpine-repo.sh [--skip-gui] [--package NAME] [--keys-dir DIR] <repo-path-or-url>
#
# Arguments:
#   --skip-gui          Optional. Do not look for the agent-harbor-gui package.
#                       Useful for local testing when GUI package is not built.
#   --package NAME      Optional. The package to install (default:
#                       agent-harbor, the one Agent Harbor package; BPP-M2p).
#                       Exactly this package is installed, and a missing one
#                       fails instead of falling back to another.
#   --keys-dir DIR      Optional. The trusted keys the repository must be
#                       signed with (default: packaging/keys/apk). It must
#                       hold a key: until the production key is minted the
#                       release's own directory holds none, and this fails.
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

USAGE="Usage: $0 [--skip-gui] [--package NAME] [--keys-dir DIR] <repo-path-or-url>"
APK_KEYS="${SCRIPT_DIR}/apk_keys.py"

# Parse arguments
SKIP_GUI=false
PACKAGE=agent-harbor
KEYS_DIR="$(cd "${SCRIPT_DIR}/.." && pwd)/packaging/keys/apk"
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
  --keys-dir)
    if [[ $# -lt 2 || -z "$2" ]]; then
      echo "--keys-dir needs a directory" >&2
      exit 1
    fi
    KEYS_DIR="$2"
    shift 2
    ;;
  --help | -h)
    echo "$USAGE"
    echo ""
    echo "Options:"
    echo "  --skip-gui        Do not look for the agent-harbor-gui package"
    echo "  --package NAME    Install NAME (default: agent-harbor)"
    echo "  --keys-dir DIR    The trusted keys (default: packaging/keys/apk)"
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

# A missing repository is named before the keys are read.
if [[ ! "${REPO_ARG}" =~ ^https?:// && ! -d "${REPO_ARG}" ]]; then
  log_error "Repository directory does not exist: ${REPO_ARG}"
  exit 1
fi

# The keys the repository must be signed with, mounted read-only for the
# container to compare the served ones with.
if ! KEY_NAMES="$(python3 -I "${APK_KEYS}" names "${KEYS_DIR}" | tr '\n' ' ' | sed 's/ *$//')"; then
  log_error "Cannot read the trusted keys in ${KEYS_DIR}"
  exit 1
fi
if [[ -z "${KEY_NAMES}" ]]; then
  log_error "${KEYS_DIR} holds no key, so no Alpine repository can be verified (packaging/keys/apk/README.md)"
  exit 1
fi
KEYS_DIR_ABS="$(cd "${KEYS_DIR}" && pwd)"
DOCKER_ARGS+=(-v "${KEYS_DIR_ABS}:/opt/ah-keys:ro")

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

  # Every signature, on the host: each index and each package.
  log_info "Checking every signature against ${KEYS_DIR}..."
  shopt -s nullglob
  signed_files=("${REPO_DIR_ABS}/${ALPINE_BRANCH}"/main/*/APKINDEX.tar.gz "${REPO_DIR_ABS}/${ALPINE_BRANCH}"/main/*/*.apk)
  shopt -u nullglob
  if ! python3 -I "${APK_KEYS}" verify "${KEYS_DIR}" "${signed_files[@]}" >/dev/null; then
    log_error "A signature of the repository is missing or does not verify against ${KEYS_DIR}"
    exit 1
  fi
  log_info "  every index and package signature verifies"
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
  -e "KEY_NAMES=${KEY_NAMES}" \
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

    echo "[2/6] Installing the trusted keys after checking the served ones..."
    # Each key the repository serves at keys/<keyname>.rsa.pub must be byte
    # for byte the trusted file (install/install-native.sh pins its SHA-256).
    for name in ${KEY_NAMES}; do
        curl -fsSL "${REPO_URL}/keys/${name}" -o "/tmp/${name}"
        if ! cmp -s "/tmp/${name}" "/opt/ah-keys/${name}"; then
            echo "ERROR: the served keys/${name} is not the trusted key" >&2
            exit 1
        fi
        cp "/tmp/${name}" "/etc/apk/keys/${name}"
        echo "      Installed /etc/apk/keys/${name}"
    done

    echo "[3/6] Configuring APK repository..."
    # The line install/install-native.sh (plan_apk) writes.
    echo "${REPO_URL}/${ALPINE_BRANCH}/main" >>/etc/apk/repositories
    echo "      Repository added: ${REPO_URL}/${ALPINE_BRANCH}/main"

    echo "[4/6] Running apk update (the index signature is checked)..."
    # apk update skips an untrusted index with a warning; that is a failure here.
    apk update >/tmp/apk-update.log 2>&1 || { cat /tmp/apk-update.log >&2; exit 1; }
    cat /tmp/apk-update.log
    if grep -q "UNTRUSTED" /tmp/apk-update.log; then
        echo "ERROR: apk does not trust the repository index" >&2
        exit 1
    fi
    if [ "${REPO_MODE}" = "local" ]; then
        for package in /srv/repo/"${ALPINE_BRANCH}"/main/*/*.apk; do
            apk verify "${package}" >/dev/null || { echo "ERROR: apk verify refuses ${package}" >&2; exit 1; }
        done
        echo "      apk verify accepts every package"
    fi

    echo "[5/6] Verifying packages are available..."
    PACKAGES="agent-harbor agent-harbor-fs agent-harbor-ai-tools agent-harbor-keys"
    [ "${SKIP_GUI}" = "true" ] || PACKAGES="${PACKAGES} agent-harbor-gui"
    for pkg in ${PACKAGES}; do
        if [ -n "$(apk search -x "${pkg}")" ]; then
            echo "      Found: ${pkg}"
        else
            echo "      WARNING: not in the repository: ${pkg}" >&2
        fi
    done
    if [ -z "$(apk search -x "${PACKAGE}")" ]; then
        echo "ERROR: ${PACKAGE} is not in the repository. It holds:" >&2
        apk search agent-harbor >&2 || true
        exit 1
    fi

    echo "[6/6] Installing agent-harbor-keys and ${PACKAGE} and verifying them..."
    apk add agent-harbor-keys "${PACKAGE}"
    . /opt/ah-verify/verify-installed-cli.sh
    verify_installed_cli apk "${PACKAGE}"
    for name in ${KEY_NAMES}; do
        owner=$(apk info -q --who-owns "/etc/apk/keys/${name}")
        if [ "${owner}" != agent-harbor-keys ]; then
            echo "ERROR: /etc/apk/keys/${name} belongs to ${owner:-no package}" >&2
            exit 1
        fi
        echo "      agent-harbor-keys owns /etc/apk/keys/${name}"
    done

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
