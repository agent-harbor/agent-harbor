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
#   5. On every host, the repository is trusted through the keyring package
#      (specs/Packaging.md § "The release key and its keyring package" and §
#      "Signed Arch and Alpine repositories"): the bundle pins the throwaway
#      keys the test repositories are signed with (--keys-dir, from
#      scripts/build-test-repos.sh), the format's keyring package owns its
#      files, and the package manager then verifies the repository through
#      them: `apt-get update` or `dnf makecache` through the APT or YUM
#      keyring file, `pacman -Syy` through the keys agent-harbor-keyring
#      populated into pacman's keyring, `apk update` through the key files
#      agent-harbor-keys installs. Where a negative control is possible, the
#      same check fails once those keys are taken away.
#
# Usage:
#   ./scripts/verify-install-script-e2e.sh [OPTIONS] <distro>
#
# Options:
#   --repo-url URL          Base URL for test repositories (default: http://host.docker.internal:8080)
#   --install-script PATH   Script to test (default: the bundle of install/, built here)
#   --keys-dir DIR          The trusted keys the bundle pins (build-test-repos.sh's
#                           <output-dir>/keys); required to bundle
#   --skip-webui            Skip the webui smoke test
#   -h, --help              Show this help message
#
# Supported Distros:
#   ubuntu:24.04, ubuntu:22.04, debian:12
#   fedora:40, fedora:41, rockylinux:9, almalinux:9
#   archlinux:latest
#   alpine:latest, alpine:3.19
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
KEYS_DIR=""       # the keys the bundle pins (build-test-repos.sh's keys/)
SKIP_WEBUI=false
TEST_ALL=false

# Supported distros grouped by package manager
DEBIAN_DISTROS=("ubuntu:24.04" "ubuntu:22.04" "debian:12")
RHEL_DISTROS=("fedora:40" "fedora:41" "rockylinux:9" "almalinux:9")
ARCH_DISTROS=("archlinux:latest")
ALPINE_DISTROS=("alpine:latest" "alpine:3.19")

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
  --keys-dir DIR          The trusted keys to bundle (build-test-repos.sh's <output-dir>/keys)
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

  # The script under test: the bundle of install/ unless one was given. For
  # the signed APT and YUM test repositories it pins their throwaway key.
  if [[ -z "${INSTALL_SCRIPT}" ]]; then
    local keys_args=()
    if [[ -n "${KEYS_DIR}" ]]; then
      keys_args=(--keys-dir "${KEYS_DIR}")
    else
      log_error "--keys-dir is required: every test repository is signed with a throwaway key"
      return 1
    fi
    BUNDLE_DIR="$(mktemp -d)"
    trap 'rm -rf "${BUNDLE_DIR:?}"' EXIT
    if ! "${SCRIPT_DIR}/bundle-install-script.sh" "${keys_args[@]}" "${BUNDLE_DIR}" >&2; then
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

    # When using --network=host, translate host.docker.internal and
    # localhost to 127.0.0.1, where serve-test-repos.sh listens (0.0.0.0).
    # Busybox wget, the Alpine image's only downloader, takes the first
    # address of `localhost`, ::1, and does not fall back to IPv4.
    effective_repo_url="${REPO_BASE_URL//host.docker.internal/127.0.0.1}"
    effective_repo_url="${effective_repo_url//localhost/127.0.0.1}"
  fi

  # Prepare environment variables for the container: the repository URL of
  # the family. No variable skips a signature check: there is none.
  local env_vars=()
  env_vars+=("-e" "NO_COLOR=true")

  # The keyring checks after the install (specs/Packaging.md § "The release
  # key and its keyring package", Checks): the configuration names the
  # package's file, the package owns it, and the package manager verifies the
  # repository through it.
  local keyring_test=""
  case "${distro_type}" in
  apt)
    env_vars+=("-e" "APT_REPO_URL=${effective_repo_url}/apt")
    keyring_test='
echo "[keyring] Verifying the repository through the keyring package..."
keyring=/usr/share/keyrings/agent-harbor-archive-keyring.pgp
grep -qxF "deb [signed-by=${keyring}] ${APT_REPO_URL} stable main" /etc/apt/sources.list.d/agent-harbor.list
owner="$(dpkg-query -S "${keyring}" | cut -d: -f1)"
[ "${owner}" = agent-harbor-archive-keyring ] || { echo "ERROR: ${keyring} belongs to ${owner:-no package}" >&2; exit 1; }
dpkg-query -W -f="\${Status}" agent-harbor-archive-keyring | grep -q "install ok installed"
# Only the Agent Harbor source, read afresh: what is checked is its signature.
update_ours() {
  rm -rf /var/lib/apt/lists/*
  apt-get update -o Dir::Etc::sourcelist=/etc/apt/sources.list.d/agent-harbor.list \
    -o Dir::Etc::sourceparts=- -o APT::Get::List-Cleanup=0 >/tmp/apt-update.log 2>&1 &&
    ! grep -E "^(W|E|Err):" /tmp/apt-update.log
}
update_ours || { cat /tmp/apt-update.log >&2; echo "ERROR: apt-get update did not verify the repository" >&2; exit 1; }
# Negative control: without the package'"'"'s file, the same update fails, so
# it was that file that verified the repository.
mv "${keyring}" /tmp/keyring.moved
if update_ours; then echo "ERROR: apt-get update passed without ${keyring}" >&2; exit 1; fi
mv /tmp/keyring.moved "${keyring}"
echo "      PASSED: apt-get update verifies the repository through ${keyring}, owned by agent-harbor-archive-keyring, and fails without it."
'
    ;;
  yum)
    env_vars+=("-e" "YUM_REPO_URL=${effective_repo_url}/yum")
    keyring_test='
echo "[keyring] Verifying the repository through the keyring package..."
keyring=/etc/pki/rpm-gpg/RPM-GPG-KEY-agent-harbor
grep -qxF "gpgkey=file://${keyring}" /etc/yum.repos.d/agent-harbor.repo
grep -qx "gpgcheck=1" /etc/yum.repos.d/agent-harbor.repo
grep -qx "repo_gpgcheck=1" /etc/yum.repos.d/agent-harbor.repo
owner="$(rpm -qf --queryformat "%{NAME}" "${keyring}")"
[ "${owner}" = agent-harbor-archive-keyring ] || { echo "ERROR: ${keyring} belongs to ${owner:-no package}" >&2; exit 1; }
dnf clean all >/dev/null 2>&1 || true
dnf makecache --repo=agent-harbor >/tmp/makecache.log 2>&1 || { cat /tmp/makecache.log >&2; exit 1; }
echo "      PASSED: dnf makecache verifies the repository through ${keyring}, owned by agent-harbor-archive-keyring."
'
    ;;
  arch)
    env_vars+=("-e" "ARCH_REPO_URL=${effective_repo_url}/arch")
    keyring_test='
echo "[keyring] Verifying the repository through agent-harbor-keyring..."
grep -qx "SigLevel = Required DatabaseRequired" /etc/pacman.conf
owner="$(pacman -Qqo /usr/share/pacman/keyrings/agent-harbor.gpg)"
[ "${owner}" = agent-harbor-keyring ] || { echo "ERROR: agent-harbor.gpg belongs to ${owner:-no package}" >&2; exit 1; }
for f in agent-harbor-trusted agent-harbor-revoked; do
  [ "$(pacman -Qqo "/usr/share/pacman/keyrings/${f}")" = agent-harbor-keyring ]
done
pacman -Syy --noconfirm >/tmp/sync.log 2>&1 || { cat /tmp/sync.log >&2; echo "ERROR: pacman -Syy did not verify the repository" >&2; exit 1; }
# Negative control: without the keys in pacman'"'"'s keyring the same sync
# fails; the keyring package'"'"'s populate step brings them back.
fprs="$(cut -d: -f1 /usr/share/pacman/keyrings/agent-harbor-trusted)"
for fpr in ${fprs}; do pacman-key --delete "${fpr}" >/dev/null 2>&1; done
if pacman -Syy --noconfirm >/tmp/sync.log 2>&1; then echo "ERROR: pacman -Syy passed without the keys" >&2; exit 1; fi
pacman-key --populate agent-harbor >/dev/null 2>&1
pacman -Syy --noconfirm >/tmp/sync.log 2>&1 || { cat /tmp/sync.log >&2; echo "ERROR: pacman -Syy failed after pacman-key --populate agent-harbor" >&2; exit 1; }
echo "      PASSED: pacman verifies the database through the keys agent-harbor-keyring populates, and fails without them."
'
    ;;
  apk)
    env_vars+=("-e" "APK_REPO_URL=${effective_repo_url}/apk")
    keyring_test='
echo "[keyring] Verifying the repository through agent-harbor-keys..."
keys="$(apk info -qL agent-harbor-keys | grep "^etc/apk/keys/")"
[ -n "${keys}" ] || { echo "ERROR: agent-harbor-keys installs no key" >&2; exit 1; }
for key in ${keys}; do
  owner="$(apk info -q --who-owns "/${key}")"
  [ "${owner}" = agent-harbor-keys ] || { echo "ERROR: /${key} belongs to ${owner:-no package}" >&2; exit 1; }
done
apk update >/tmp/apk-update.log 2>&1 || { cat /tmp/apk-update.log >&2; exit 1; }
if grep -q UNTRUSTED /tmp/apk-update.log; then cat /tmp/apk-update.log >&2; echo "ERROR: apk does not trust the index" >&2; exit 1; fi
# Negative control: without the package'"'"'s key files the index is untrusted.
mkdir -p /tmp/keys.moved
for key in ${keys}; do mv "/${key}" /tmp/keys.moved/; done
apk update >/tmp/apk-update.log 2>&1 || true
grep -q UNTRUSTED /tmp/apk-update.log || { cat /tmp/apk-update.log >&2; echo "ERROR: apk update trusted the index without the keys" >&2; exit 1; }
for key in ${keys}; do mv "/tmp/keys.moved/$(basename "${key}")" "/${key}"; done
apk update >/dev/null 2>&1
echo "      PASSED: apk verifies the index through the keys agent-harbor-keys owns, and refuses it without them."
'
    ;;
  esac
  env_vars+=("-e" "DISTRO_TYPE=${distro_type}")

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

'"${keyring_test}"'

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
  --keys-dir)
    KEYS_DIR="$2"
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
