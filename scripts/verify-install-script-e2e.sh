#!/usr/bin/env bash
# Copyright 2025 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# End-to-end verification of the install script using test repositories.
#
# This script bundles install/ (scripts/bundle-install-script.sh), the script
# served at install.agent-harbor.com, and pipes it into `sh` inside a Docker
# container, as `curl -fsSL https://install.agent-harbor.com | sh -s -- --yes`
# does, with repository URLs pointing to a local test repository server. The
# container's own sh runs it: dash on Debian and Ubuntu, busybox ash on Alpine
# (which has no bash until the script installs it). It verifies that:
#   1. the script correctly detects the distribution
#   2. The repository is properly configured
#   3. Packages are installed successfully
#   4. Installed binaries work (ah --version, ah webui smoke test)
#
# Usage:
#   ./scripts/verify-install-script-e2e.sh [OPTIONS] <distro>
#
# Options:
#   --repo-url URL          Base URL for test repositories (default: http://host.docker.internal:8080)
#   --install-script PATH   Script to test (default: the bundle of install/, built here)
#   --skip-webui            Skip the webui smoke test
#   -h, --help              Show this help message
#
# Supported Distros:
#   ubuntu:24.04, ubuntu:22.04, debian:12, debian:11
#   fedora:40, fedora:41, rockylinux:9, almalinux:9
#   archlinux:latest
#   alpine:latest
#
# Example:
#   # Test on Ubuntu 24.04 with local repo server
#   ./scripts/serve-test-repos.sh -d dist/test-repos -p 8080 --background
#   ./scripts/verify-install-script-e2e.sh --repo-url http://host.docker.internal:8080 ubuntu:24.04
#
#   # Test all supported distros
#   ./scripts/verify-install-script-e2e.sh --test-all --repo-url http://host.docker.internal:8080
#
# References:
#   - M19: Install Script CI Verification

set -euo pipefail

# Script directory for locating other scripts
SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"

# Default values
REPO_BASE_URL="http://host.docker.internal:8080"
INSTALL_SCRIPT="" # empty: bundle install/ into a scratch directory
SKIP_WEBUI=false
TEST_ALL=false

# Supported distros grouped by package manager
DEBIAN_DISTROS=("ubuntu:24.04" "ubuntu:22.04" "debian:12" "debian:11")
RHEL_DISTROS=("fedora:40" "fedora:41" "rockylinux:9" "almalinux:9")
ARCH_DISTROS=("archlinux:latest")
ALPINE_DISTROS=("alpine:latest")

ALL_DISTROS=("${DEBIAN_DISTROS[@]}" "${RHEL_DISTROS[@]}" "${ARCH_DISTROS[@]}" "${ALPINE_DISTROS[@]}")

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
log_step() { echo -e "\n${BLUE}==>${NC} $*"; }
log_pass() { echo -e "${GREEN}[PASS]${NC} $*"; }
log_fail() { echo -e "${RED}[FAIL]${NC} $*" >&2; }

usage() {
  cat <<EOF
Usage: $0 [OPTIONS] <distro>

End-to-end verification of install.sh using test repositories.

Options:
  --repo-url URL          Base URL for test repositories (default: http://host.docker.internal:8080)
  --install-script PATH   Script to test (default: the bundle of install/, built here)
  --skip-webui            Skip the webui smoke test
  --test-all              Test all supported distros
  -h, --help              Show this help message

Supported Distros:
  Debian/Ubuntu: ${DEBIAN_DISTROS[*]}
  RHEL/Fedora:   ${RHEL_DISTROS[*]}
  Arch Linux:    ${ARCH_DISTROS[*]}
  Alpine:        ${ALPINE_DISTROS[*]}

Example:
  # Start test repo server first
  ./scripts/serve-test-repos.sh -d dist/test-repos -p 8080 --background

  # Test on Ubuntu 24.04
  $0 --repo-url http://host.docker.internal:8080 ubuntu:24.04

  # Test all distros
  $0 --test-all --repo-url http://host.docker.internal:8080
EOF
}

# Determine package manager type from distro name
get_distro_type() {
  local distro="$1"

  for d in "${DEBIAN_DISTROS[@]}"; do
    if [[ "${distro}" == "${d}" ]]; then
      echo "apt"
      return
    fi
  done

  for d in "${RHEL_DISTROS[@]}"; do
    if [[ "${distro}" == "${d}" ]]; then
      echo "yum"
      return
    fi
  done

  for d in "${ARCH_DISTROS[@]}"; do
    if [[ "${distro}" == "${d}" ]]; then
      echo "arch"
      return
    fi
  done

  for d in "${ALPINE_DISTROS[@]}"; do
    if [[ "${distro}" == "${d}" ]]; then
      echo "apk"
      return
    fi
  done

  echo "unknown"
}

# Get the repository URL for a distro type
get_repo_url() {
  local distro_type="$1"

  case "${distro_type}" in
  apt)
    echo "${REPO_BASE_URL}/apt"
    ;;
  yum)
    echo "${REPO_BASE_URL}/yum"
    ;;
  arch)
    echo "${REPO_BASE_URL}/arch"
    ;;
  apk)
    echo "${REPO_BASE_URL}/apk"
    ;;
  *)
    echo ""
    ;;
  esac
}

# Run install.sh test on a specific distro
test_distro() {
  local distro="$1"
  local distro_type
  distro_type=$(get_distro_type "${distro}")

  if [[ "${distro_type}" == "unknown" ]]; then
    log_error "Unknown distro: ${distro}"
    return 1
  fi

  log_step "Testing install.sh on ${distro}"
  log_info "Distro type: ${distro_type}"

  # The script under test: the bundle of install/ unless one was given.
  if [[ -z "${INSTALL_SCRIPT}" ]]; then
    BUNDLE_DIR="$(mktemp -d)"
    trap 'rm -rf "${BUNDLE_DIR:?}"' EXIT
    if ! "${SCRIPT_DIR}/bundle-install-script.sh" "${BUNDLE_DIR}" >&2; then
      log_error "bundle-install-script.sh failed"
      return 1
    fi
    INSTALL_SCRIPT="${BUNDLE_DIR}/install.sh"
  fi

  # Validate install script exists
  if [[ ! -f "${INSTALL_SCRIPT}" ]]; then
    log_error "install.sh not found: ${INSTALL_SCRIPT}"
    return 1
  fi

  # Get absolute path to install script
  local install_script_abs
  install_script_abs="$(cd "$(dirname "${INSTALL_SCRIPT}")" && pwd)/$(basename "${INSTALL_SCRIPT}")"

  # Set up Docker networking and effective repo URL
  local docker_extra_args=()
  local effective_repo_url="${REPO_BASE_URL}"

  if [[ "$(uname -s)" == "Linux" ]]; then
    # On Linux, use --network=host for reliable host access
    # This is more reliable than --add-host=host.docker.internal:host-gateway
    # which can fail due to firewall rules or Docker networking issues
    docker_extra_args+=("--network=host")

    # When using --network=host, translate host.docker.internal to localhost
    effective_repo_url="${REPO_BASE_URL//host.docker.internal/localhost}"
  fi

  # Prepare environment variables for the container
  local env_vars=()
  env_vars+=("-e" "SKIP_GPG_CHECK=true")
  env_vars+=("-e" "NO_COLOR=true")

  case "${distro_type}" in
  apt)
    env_vars+=("-e" "APT_REPO_URL=${effective_repo_url}/apt")
    ;;
  yum)
    env_vars+=("-e" "YUM_REPO_URL=${effective_repo_url}/yum")
    ;;
  arch)
    env_vars+=("-e" "ARCH_REPO_URL=${effective_repo_url}/arch")
    ;;
  apk)
    env_vars+=("-e" "APK_REPO_URL=${effective_repo_url}/apk")
    ;;
  esac

  # Build the test script to run inside the container
  local webui_test=""
  if [[ "${SKIP_WEBUI}" != "true" ]]; then
    webui_test='
echo "[4/5] Testing ah webui smoke test..."
# Install curl if not present
if ! command -v curl >/dev/null 2>&1; then
  if command -v apt-get >/dev/null 2>&1; then
    apt-get install -y -qq curl >/dev/null 2>&1
  elif command -v dnf >/dev/null 2>&1; then
    dnf install -y -q curl >/dev/null 2>&1
  elif command -v yum >/dev/null 2>&1; then
    yum install -y -q curl >/dev/null 2>&1
  elif command -v apk >/dev/null 2>&1; then
    apk add --quiet curl >/dev/null 2>&1
  elif command -v pacman >/dev/null 2>&1; then
    pacman -S --noconfirm curl >/dev/null 2>&1
  fi
fi

ah webui --port 18080 --host 127.0.0.1 &
WEBUI_PID=$!
sleep 3

if ! kill -0 ${WEBUI_PID} 2>/dev/null; then
  echo "ERROR: ah webui process died unexpectedly" >&2
  exit 1
fi

HTTP_CODE=$(curl --max-time 10 -s -o /dev/null -w "%{http_code}" http://127.0.0.1:18080/health || echo "000")

kill ${WEBUI_PID} 2>/dev/null || true
sleep 1
kill -9 ${WEBUI_PID} 2>/dev/null || true
wait ${WEBUI_PID} 2>/dev/null || true

if [ "${HTTP_CODE}" = "200" ]; then
  echo "      PASSED: ah webui serves content (HTTP 200)."
elif [ "${HTTP_CODE}" != "000" ]; then
  echo "      PASSED: ah webui responds (HTTP ${HTTP_CODE})."
else
  echo "ERROR: ah webui not responding (HTTP ${HTTP_CODE})" >&2
  exit 1
fi
echo ""
'
  else
    webui_test='
echo "[4/5] SKIPPED: ah webui test (--skip-webui)"
echo ""
'
  fi

  # Run the test in a Docker container
  docker run --rm \
    "${docker_extra_args[@]}" \
    -v "${install_script_abs}:/install.sh:ro" \
    "${env_vars[@]}" \
    "${distro}" \
    sh -c '
set -eu

echo "=== Testing install.sh on '"${distro}"' ==="
echo ""

echo "[1/5] Running the install script, piped into sh as curl | sh does..."
sh -s -- --yes < /install.sh
echo ""

echo "[2/5] Verifying ah --version..."
if ! command -v ah >/dev/null 2>&1; then
  echo "ERROR: ah not found in PATH after installation" >&2
  exit 1
fi
VERSION_OUTPUT=$(ah --version 2>&1)
echo "      ${VERSION_OUTPUT}"
if [ -z "${VERSION_OUTPUT}" ]; then
  echo "ERROR: ah --version returned empty output" >&2
  exit 1
fi
echo "      PASSED: ah --version works."
echo ""

echo "[3/5] Verifying ah --help..."
HELP_OUTPUT=$(ah --help 2>&1 || true)
if [ -z "${HELP_OUTPUT}" ]; then
  echo "ERROR: ah --help returned empty output" >&2
  exit 1
fi
echo "      PASSED: ah --help works."
echo ""

'"${webui_test}"'

echo "[5/5] Summary"
echo "      Distribution: '"${distro}"'"
echo "      Package manager: '"${distro_type}"'"
echo "      ah binary: $(command -v ah)"
echo ""

echo "=== install.sh verification PASSED on '"${distro}"' ==="
'

  local exit_code=$?
  if [[ ${exit_code} -eq 0 ]]; then
    log_pass "install.sh verification passed on ${distro}"
    return 0
  else
    log_fail "install.sh verification failed on ${distro}"
    return 1
  fi
}

# Test all supported distros
test_all_distros() {
  local passed=0
  local failed=0
  local total=${#ALL_DISTROS[@]}

  log_step "Testing install.sh on all ${total} supported distros"
  echo ""

  for distro in "${ALL_DISTROS[@]}"; do
    echo ""
    if test_distro "${distro}"; then
      passed=$((passed + 1))
    else
      failed=$((failed + 1))
    fi
  done

  echo ""
  log_step "Test Summary"
  echo "  Total:  ${total}"
  echo "  Passed: ${passed}"
  echo "  Failed: ${failed}"
  echo ""

  if [[ ${failed} -gt 0 ]]; then
    log_fail "${failed} distro(s) failed verification"
    return 1
  else
    log_pass "All ${total} distros passed verification"
    return 0
  fi
}

# Parse command line arguments
DISTRO=""

while [[ $# -gt 0 ]]; do
  case $1 in
  --repo-url)
    REPO_BASE_URL="$2"
    shift 2
    ;;
  --install-script)
    INSTALL_SCRIPT="$2"
    shift 2
    ;;
  --skip-webui)
    SKIP_WEBUI=true
    shift
    ;;
  --test-all)
    TEST_ALL=true
    shift
    ;;
  -h | --help)
    usage
    exit 0
    ;;
  -*)
    log_error "Unknown option: $1"
    usage
    exit 1
    ;;
  *)
    DISTRO="$1"
    shift
    ;;
  esac
done

# Validate arguments
if [[ "${TEST_ALL}" == "true" ]]; then
  test_all_distros
elif [[ -z "${DISTRO}" ]]; then
  log_error "Missing required argument: distro"
  echo ""
  usage
  exit 1
else
  test_distro "${DISTRO}"
fi
