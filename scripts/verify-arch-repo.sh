#!/usr/bin/env bash
# Copyright 2025 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# Verify an Arch Linux repository works correctly in an Arch Linux container.
#
# This script tests the complete Arch repository workflow, with signature
# checking on (specs/Packaging.md § "Signed Arch and Alpine repositories"):
#   1. For a local repository, check every signature on the host first: the
#      database's (agent-harbor.db.sig and agent-harbor.files.sig, regular
#      files) and each package's .sig, with gpgv against the keyring built
#      from the trusted keys (--keys-dir, default packaging/keys/). A missing
#      or invalid signature fails here, before any container starts.
#   2. Check that the served agent-harbor-archive-keyring.asc holds exactly
#      the trusted keys, add it to pacman's keyring and locally sign each key,
#      as install/install-native.sh does
#   3. Configure the repository with SigLevel = Required DatabaseRequired
#   4. Run pacman -Sy (an unsigned or badly signed database fails here)
#   5. Install agent-harbor-keyring and one package from the repository
#      (pacman checks each package's signature)
#   6. Verify that `ah --version` and `oq --version` work, that /usr/bin/ah
#      and /usr/bin/oq belong to that package (scripts/lib/verify-installed-cli.sh),
#      and that agent-harbor-keyring owns its keyring file
#
# Usage:
#   ./scripts/verify-arch-repo.sh [--skip-gui] [--package NAME] [--keys-dir DIR] <repo-path-or-url>
#
# Arguments:
#   --skip-gui          Optional. Do not look for the agent-harbor-gui package.
#                       Useful for local testing when GUI package is not built.
#   --package NAME      Optional. The package to install (default:
#                       agent-harbor, the one Agent Harbor package; BPP-M2p).
#                       Exactly this package is installed, and a missing one
#                       fails instead of falling back to another.
#   --keys-dir DIR      Optional. The trusted keys the repository must be
#                       signed with (default: packaging/keys). The tests pass
#                       their throwaway key's directory.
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
# shellcheck source=lib/repo-signing-keys.sh
source "${SCRIPT_DIR}/lib/repo-signing-keys.sh"

USAGE="Usage: $0 [--skip-gui] [--package NAME] [--keys-dir DIR] <repo-path-or-url>"

# Parse arguments
SKIP_GUI=false
PACKAGE=agent-harbor
KEYS_DIR="${REPO_DEFAULT_KEYS_DIR}"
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
    echo "  --keys-dir DIR    The trusted keys (default: packaging/keys)"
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

# The keys the repository must be signed with: the container accepts the
# served keyring only when it holds exactly these, and the host checks every
# signature of a local repository against the keyring built from them.
if ! EXPECTED_FPRS="$(python3 -I "${REPO_ARCHIVE_KEYRING}" fingerprints "${KEYS_DIR}" | tr '\n' ' ' | sed 's/ *$//')" ||
  [[ -z "${EXPECTED_FPRS}" ]]; then
  log_error "Cannot read the trusted keys in ${KEYS_DIR}"
  exit 1
fi
CHECK_KEYRING_DIR="$(mktemp -d)"
trap 'rm -rf "${CHECK_KEYRING_DIR:?}"' EXIT
repo_write_served_keyring "${KEYS_DIR}" "${CHECK_KEYRING_DIR}"
CHECK_KEYRING="${CHECK_KEYRING_DIR}/${REPO_KEYRING_NAME}.pgp"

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

  # Every signature, on the host: the databases' (regular files, since
  # object storage keeps no symlink) and each package's.
  log_info "Checking every signature against the keyring of ${KEYS_DIR}..."
  for arch_dir in "${REPO_DIR_ABS}"/*/; do
    [[ -f "${arch_dir}agent-harbor.db" ]] || continue
    shopt -s nullglob
    signed_files=("${arch_dir}agent-harbor.db" "${arch_dir}agent-harbor.files" "${arch_dir}"*.pkg.tar.zst)
    shopt -u nullglob
    for signed in "${signed_files[@]}"; do
      if [[ ! -f "${signed}.sig" || -L "${signed}.sig" || -L "${signed}" ]]; then
        log_error "${signed}: no signature beside it as a regular file (${signed}.sig)"
        exit 1
      fi
      if ! repo_verify_signature "${CHECK_KEYRING}" "${signed}.sig" "${signed}" >/dev/null; then
        log_error "${signed}: its signature does not verify against the keyring of ${KEYS_DIR}"
        exit 1
      fi
    done
  done
  log_info "  every database and package signature verifies"
  DOCKER_ARGS+=(-v "${REPO_DIR_ABS}:/srv/repo:ro")
fi

echo ""
log_info "=== Verifying Arch Linux Repository Installation of ${PACKAGE} in Arch Linux ==="
echo ""

# One container script for both modes; only the repository URL differs. It
# is single-quoted, and every input reaches it as an environment variable, so
# nothing in it is expanded by this shell.
docker run --rm \
  "${DOCKER_ARGS[@]}" \
  -e "REPO_MODE=${REPO_MODE}" \
  -e "REPO_URL=${REPO_URL}" \
  -e "SKIP_GUI=${SKIP_GUI}" \
  -e "PACKAGE=${PACKAGE}" \
  -e "EXPECTED_FPRS=${EXPECTED_FPRS}" \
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

    echo "[2/6] Trusting the served keyring after checking its keys..."
    KEY_FILE=/tmp/agent-harbor-archive-keyring.asc
    if ! curl -fsSL "${REPO_URL}/agent-harbor-archive-keyring.asc" -o "${KEY_FILE}"; then
        echo "ERROR: the repository serves no agent-harbor-archive-keyring.asc" >&2
        exit 1
    fi
    SERVED_FPRS=$(GNUPGHOME=$(mktemp -d) gpg --batch --with-colons --show-keys "${KEY_FILE}" |
        awk -F: '"'"'$1 == "pub" { want = 1; next } want && $1 == "fpr" { print $10; want = 0 }'"'"' | sort | tr "\n" " " | sed "s/ *$//")
    if [[ "${SERVED_FPRS}" != "$(tr " " "\n" <<<"${EXPECTED_FPRS}" | sort | tr "\n" " " | sed "s/ *$//")" ]]; then
        echo "ERROR: the served keyring holds ${SERVED_FPRS:-no key}, not the trusted ${EXPECTED_FPRS}" >&2
        exit 1
    fi
    pacman-key --add "${KEY_FILE}" >/dev/null
    for fpr in ${EXPECTED_FPRS}; do
        pacman-key --lsign-key "${fpr}" >/dev/null
    done
    echo "      Trusted: ${EXPECTED_FPRS}"

    echo "[3/6] Configuring pacman repository..."
    # The section install/install-native.sh (plan_pacman) writes: signatures
    # required for the database and every package, and the repository at
    # <url>/<arch>/agent-harbor.db (pacman expands $arch).
    printf "\n[agent-harbor]\nSigLevel = Required DatabaseRequired\nServer = %s/\$arch\n" "${REPO_URL}" >>/etc/pacman.conf
    tail -3 /etc/pacman.conf | sed "s/^/        /"

    echo "[4/6] Running pacman -Sy (the database signature is checked)..."
    pacman -Sy --noconfirm

    echo "[5/6] Verifying packages are available..."
    PACKAGES="agent-harbor agent-harbor-fs agent-harbor-ai-tools agent-harbor-keyring"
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

    echo "[6/6] Installing agent-harbor-keyring and ${PACKAGE} and verifying them..."
    # As install/install-native.sh does: one full upgrade that installs them;
    # pacman checks every package signature.
    pacman -Syu --noconfirm --needed agent-harbor/agent-harbor-keyring "agent-harbor/${PACKAGE}"
    . /opt/ah-verify/verify-installed-cli.sh
    verify_installed_cli pacman "${PACKAGE}"
    OWNER=$(pacman -Qqo /usr/share/pacman/keyrings/agent-harbor.gpg)
    if [[ "${OWNER}" != agent-harbor-keyring ]]; then
        echo "ERROR: /usr/share/pacman/keyrings/agent-harbor.gpg belongs to ${OWNER:-no package}" >&2
        exit 1
    fi
    echo "      agent-harbor-keyring owns /usr/share/pacman/keyrings/agent-harbor.gpg"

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
