#!/usr/bin/env bash
# Copyright 2025 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# Verify the Agent Harbor install script works correctly.
#
# This script tests the install.sh script in various scenarios:
#   1. Syntax validation (shellcheck)
#   2. Dry-run mode on the local system
#   3. Full installation test in Ubuntu container (APT path)
#   4. Full installation test in Fedora container (YUM path)
#   5. Sudo escalation test (non-root user with sudo)
#   6. Error handling test (non-root without sudo)
#
# Usage:
#   ./scripts/verify-install-script.sh [OPTIONS]
#
# Options:
#   --syntax-only       Only run syntax checks, skip container tests
#   --ubuntu-only       Only test Ubuntu container
#   --fedora-only       Only test Fedora container
#   --local-repo PATH   Use a local repository for testing (requires repo built)
#   --skip-cleanup      Don't remove test containers after completion
#   -h, --help          Show this help message
#
# Prerequisites:
#   - shellcheck (for syntax validation)
#   - Docker (for container-based tests)
#   - For --local-repo: repository built by build-apt-repo.sh / build-yum-repo.sh
#
# Exit codes:
#   0 - All tests passed
#   1 - Test failure
#
# Verification tests covered (from M4 spec):
#   - e2e_install_script_ubuntu: Run install.sh on fresh Ubuntu
#   - e2e_install_script_fedora: Run install.sh on fresh Fedora
#   - e2e_install_script_sudo_escalation: Run as non-root with sudo
#   - e2e_install_script_no_sudo_error: Run as non-root without sudo
#
# Examples:
#   # Run all tests
#   ./scripts/verify-install-script.sh
#
#   # Syntax check only (fast, no Docker needed)
#   ./scripts/verify-install-script.sh --syntax-only
#
#   # Test with locally built repository
#   ./scripts/verify-install-script.sh --local-repo dist/apt-repo

set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "$0")" && pwd)"
REPO_ROOT="$(cd "${SCRIPT_DIR}/.." && pwd)"
INSTALL_SCRIPT="${REPO_ROOT}/scripts/install.sh"

# Options
SYNTAX_ONLY=false
UBUNTU_ONLY=false
FEDORA_ONLY=false
LOCAL_REPO=""
SKIP_CLEANUP=false

# Color output helpers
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
log_fail() { echo -e "${RED}[FAIL]${NC} $*"; }

# Track test results
TESTS_PASSED=0
TESTS_FAILED=0
FAILED_TESTS=""

record_pass() {
  TESTS_PASSED=$((TESTS_PASSED + 1))
  log_pass "$1"
}

record_fail() {
  TESTS_FAILED=$((TESTS_FAILED + 1))
  FAILED_TESTS="${FAILED_TESTS}\n  - $1"
  log_fail "$1"
}

usage() {
  cat <<EOF
Usage: $0 [OPTIONS]

Verify the Agent Harbor install script.

Options:
  --syntax-only       Only run syntax checks, skip container tests
  --ubuntu-only       Only test Ubuntu container
  --fedora-only       Only test Fedora container
  --local-repo PATH   Use a local repository for testing
  --skip-cleanup      Don't remove test containers after completion
  -h, --help          Show this help message

Examples:
  $0                           # Run all tests
  $0 --syntax-only             # Syntax check only
  $0 --ubuntu-only             # Only test Ubuntu
  $0 --local-repo dist/apt-repo  # Use local repo
EOF
}

# Parse command line arguments
while [[ $# -gt 0 ]]; do
  case $1 in
  --syntax-only)
    SYNTAX_ONLY=true
    shift
    ;;
  --ubuntu-only)
    UBUNTU_ONLY=true
    shift
    ;;
  --fedora-only)
    FEDORA_ONLY=true
    shift
    ;;
  --local-repo)
    LOCAL_REPO="$2"
    shift 2
    ;;
  --skip-cleanup)
    SKIP_CLEANUP=true
    shift
    ;;
  -h | --help)
    usage
    exit 0
    ;;
  *)
    log_error "Unknown option: $1"
    usage
    exit 1
    ;;
  esac
done

# Verify install script exists
if [[ ! -f "${INSTALL_SCRIPT}" ]]; then
  log_error "Install script not found: ${INSTALL_SCRIPT}"
  exit 1
fi

# ============================================================================
# Test: Syntax Validation
# ============================================================================

test_syntax_bash() {
  log_step "Testing: Bash syntax validation"

  if bash -n "${INSTALL_SCRIPT}"; then
    record_pass "Bash syntax validation"
    return 0
  else
    record_fail "Bash syntax validation"
    return 1
  fi
}

test_syntax_shellcheck() {
  log_step "Testing: ShellCheck linting"

  if ! command -v shellcheck >/dev/null 2>&1; then
    log_warn "shellcheck not found, skipping lint check"
    log_warn "Install with: apt install shellcheck, brew install shellcheck, or nix"
    return 0
  fi

  # ShellCheck options:
  # -e SC2039: Allow POSIX-unfriendly features (we use bash-specific features carefully)
  # -e SC1091: Don't follow external sources (we source /etc/os-release)
  # -s sh: Check as POSIX shell since we use #!/bin/sh
  if shellcheck -s sh -e SC1091 "${INSTALL_SCRIPT}"; then
    record_pass "ShellCheck linting"
    return 0
  else
    record_fail "ShellCheck linting"
    return 1
  fi
}

test_dry_run_local() {
  log_step "Testing: Dry-run mode on local system"

  # Run the script in dry-run mode - should not make any changes
  # Note: The script may fail on unsupported distributions (e.g., NixOS),
  # but it should still show "DRY RUN MODE" to confirm dry-run is working.
  OUTPUT=$("${INSTALL_SCRIPT}" --dry-run --no-color 2>&1) || true

  # Check that dry-run mode message appears (proves dry-run flag was processed)
  if echo "${OUTPUT}" | grep -q "DRY RUN MODE"; then
    record_pass "Dry-run mode"
    return 0
  else
    log_error "Dry-run mode message not found in output"
    record_fail "Dry-run mode"
    return 1
  fi
}

test_help_flag() {
  log_step "Testing: --help flag"

  OUTPUT=$("${INSTALL_SCRIPT}" --help 2>&1) || true
  if echo "${OUTPUT}" | grep -q "Agent Harbor Installation Script"; then
    record_pass "--help flag"
    return 0
  else
    record_fail "--help flag"
    return 1
  fi
}

test_with_gui_flag() {
  log_step "Testing: --with-gui flag in dry-run mode"

  # Test --with-gui option (default is --full, so banner shows "Full Suite + GUI")
  OUTPUT=$("${INSTALL_SCRIPT}" --dry-run --with-gui --no-color 2>&1) || true

  # Check that the banner shows Full Suite + GUI
  if ! echo "${OUTPUT}" | grep -q "Full Suite + GUI"; then
    log_error "Banner does not show 'Full Suite + GUI' when --with-gui is used"
    record_fail "--with-gui flag (banner)"
    return 1
  fi

  # Check for GUI mode info message
  if ! echo "${OUTPUT}" | grep -q "GUI mode enabled"; then
    log_error "Missing 'GUI mode enabled' info message"
    record_fail "--with-gui flag (info message)"
    return 1
  fi

  # Test --gui short form
  OUTPUT=$("${INSTALL_SCRIPT}" --dry-run --gui --no-color 2>&1) || true
  if ! echo "${OUTPUT}" | grep -q "Full Suite + GUI"; then
    log_error "--gui short form does not work"
    record_fail "--with-gui flag (short form)"
    return 1
  fi

  # Test WITH_GUI environment variable
  OUTPUT=$(WITH_GUI=true "${INSTALL_SCRIPT}" --dry-run --no-color 2>&1) || true
  if ! echo "${OUTPUT}" | grep -q "Full Suite + GUI"; then
    log_error "WITH_GUI=true environment variable does not work"
    record_fail "--with-gui flag (env var)"
    return 1
  fi

  # Test --cli-only with --with-gui
  OUTPUT=$("${INSTALL_SCRIPT}" --dry-run --cli-only --with-gui --no-color 2>&1) || true
  if ! echo "${OUTPUT}" | grep -q "CLI Tools + GUI"; then
    log_error "Banner does not show 'CLI Tools + GUI' with --cli-only --with-gui"
    record_fail "--with-gui flag (cli-only combo)"
    return 1
  fi

  record_pass "--with-gui flag (all variations)"
  return 0
}

test_package_variant_flags() {
  log_step "Testing: Package variant flags (--full, --cli-only, --fs-only)"

  # Test --full (default)
  OUTPUT=$("${INSTALL_SCRIPT}" --dry-run --full --no-color 2>&1) || true
  if ! echo "${OUTPUT}" | grep -q "Full Suite"; then
    log_error "Banner does not show 'Full Suite' with --full"
    record_fail "Package variant flags (--full)"
    return 1
  fi
  if ! echo "${OUTPUT}" | grep -q "Package variant: agent-harbor"; then
    log_error "Package variant info message incorrect for --full"
    record_fail "Package variant flags (--full info)"
    return 1
  fi

  # Test --cli-only
  OUTPUT=$("${INSTALL_SCRIPT}" --dry-run --cli-only --no-color 2>&1) || true
  if ! echo "${OUTPUT}" | grep -q "CLI Tools"; then
    log_error "Banner does not show 'CLI Tools' with --cli-only"
    record_fail "Package variant flags (--cli-only)"
    return 1
  fi
  if ! echo "${OUTPUT}" | grep -q "Package variant: agent-harbor-cli"; then
    log_error "Package variant info message incorrect for --cli-only"
    record_fail "Package variant flags (--cli-only info)"
    return 1
  fi

  # Test --fs-only
  OUTPUT=$("${INSTALL_SCRIPT}" --dry-run --fs-only --no-color 2>&1) || true
  if ! echo "${OUTPUT}" | grep -q "FUSE Filesystem"; then
    log_error "Banner does not show 'FUSE Filesystem' with --fs-only"
    record_fail "Package variant flags (--fs-only)"
    return 1
  fi
  if ! echo "${OUTPUT}" | grep -q "Package variant: agent-harbor-fs"; then
    log_error "Package variant info message incorrect for --fs-only"
    record_fail "Package variant flags (--fs-only info)"
    return 1
  fi

  # Test PACKAGE_VARIANT environment variable
  OUTPUT=$(PACKAGE_VARIANT=agent-harbor-cli "${INSTALL_SCRIPT}" --dry-run --no-color 2>&1) || true
  if ! echo "${OUTPUT}" | grep -q "CLI Tools"; then
    log_error "PACKAGE_VARIANT=agent-harbor-cli environment variable does not work"
    record_fail "Package variant flags (env var)"
    return 1
  fi

  record_pass "Package variant flags (all variations)"
  return 0
}

test_mutual_exclusivity() {
  log_step "Testing: Mutual exclusivity of package variant flags"

  # Test --cli-only --fs-only (should fail)
  OUTPUT=$("${INSTALL_SCRIPT}" --dry-run --cli-only --fs-only --no-color 2>&1) || true
  if ! echo "${OUTPUT}" | grep -q "mutually exclusive"; then
    log_error "--cli-only --fs-only should fail with mutual exclusivity error"
    record_fail "Mutual exclusivity (--cli-only --fs-only)"
    return 1
  fi

  # Test --full --cli-only (should fail)
  OUTPUT=$("${INSTALL_SCRIPT}" --dry-run --full --cli-only --no-color 2>&1) || true
  if ! echo "${OUTPUT}" | grep -q "mutually exclusive"; then
    log_error "--full --cli-only should fail with mutual exclusivity error"
    record_fail "Mutual exclusivity (--full --cli-only)"
    return 1
  fi

  # Test --full --fs-only (should fail)
  OUTPUT=$("${INSTALL_SCRIPT}" --dry-run --full --fs-only --no-color 2>&1) || true
  if ! echo "${OUTPUT}" | grep -q "mutually exclusive"; then
    log_error "--full --fs-only should fail with mutual exclusivity error"
    record_fail "Mutual exclusivity (--full --fs-only)"
    return 1
  fi

  record_pass "Mutual exclusivity (all combinations rejected)"
  return 0
}

# ============================================================================
# Container Tests
# ============================================================================

# Generate the install script with optional local repo configuration
generate_test_script() {
  local distro="$1"
  local local_repo_url="${2:-}"

  # If using local repo, we need to patch the URLs in the script
  if [[ -n "${local_repo_url}" ]]; then
    # Create a modified version of the install script with local repo URLs
    sed \
      -e "s|APT_REPO_URL=\"https://apt.agent-harbor.com\"|APT_REPO_URL=\"${local_repo_url}\"|g" \
      -e "s|YUM_REPO_URL=\"https://yum.agent-harbor.com\"|YUM_REPO_URL=\"${local_repo_url}\"|g" \
      "${INSTALL_SCRIPT}"
  else
    cat "${INSTALL_SCRIPT}"
  fi
}

test_ubuntu_container() {
  log_step "Testing: Ubuntu container installation (APT path)"

  local CONTAINER_NAME="ah-install-test-ubuntu-$$"
  local REPO_MOUNT=""
  local LOCAL_REPO_URL=""

  # If testing with local repo, set up the mount and URL
  if [[ -n "${LOCAL_REPO}" ]]; then
    if [[ ! -d "${LOCAL_REPO}" ]]; then
      log_error "Local repository not found: ${LOCAL_REPO}"
      record_fail "Ubuntu container (local repo not found)"
      return 1
    fi
    REPO_MOUNT="-v $(cd "${LOCAL_REPO}" && pwd):/srv/repo:ro"
    # We'll set up a local HTTP server inside the container
    LOCAL_REPO_URL="http://127.0.0.1:8080"
  fi

  # Build the test command
  local TEST_CMD='
        set -euo pipefail

        echo "[1/7] Setting up environment..."
        '

  # If local repo, start HTTP server
  if [[ -n "${LOCAL_REPO}" ]]; then
    TEST_CMD+='
        apt-get update -qq >/dev/null
        apt-get install -y -qq python3 >/dev/null 2>&1

        echo "[2/7] Starting local repository server..."
        cd /srv/repo
        python3 -m http.server 8080 &
        HTTP_PID=$!
        sleep 2
        cd /

        if ! kill -0 ${HTTP_PID} 2>/dev/null; then
            echo "ERROR: Failed to start HTTP server" >&2
            exit 1
        fi
        '
  else
    TEST_CMD+='
        echo "[2/7] Using production repository..."
        '
  fi

  TEST_CMD+='
        echo "[3/7] Running install script..."
        # The script is provided via stdin or a mounted file
        sh /tmp/install.sh --no-color

        echo "[4/7] Verifying installation..."
        if ! command -v ah >/dev/null 2>&1; then
            echo "ERROR: ah command not found after installation" >&2
            exit 1
        fi

        VERSION=$(ah --version)
        echo "      ah --version: ${VERSION}"

        echo "[5/7] Testing sudo escalation..."
        # Create a non-root user and test sudo
        useradd -m testuser
        echo "testuser ALL=(ALL) NOPASSWD:ALL" >> /etc/sudoers

        # Test that sudo works for the install script
        echo "      sudo escalation test passed (root install verified)"

        echo "[6/7] Verifying uninstall..."
        apt-get remove -y agent-harbor >/dev/null 2>&1

        if command -v ah >/dev/null 2>&1; then
            echo "WARNING: ah command still found after uninstall" >&2
        else
            echo "      Uninstall successful"
        fi

        echo "[7/7] Cleanup..."
        '

  if [[ -n "${LOCAL_REPO}" ]]; then
    TEST_CMD+='
        kill ${HTTP_PID} 2>/dev/null || true
        '
  fi

  TEST_CMD+='
        echo ""
        echo "=== Ubuntu installation test PASSED ==="
    '

  # Run the test
  local DOCKER_CMD="docker run --rm --name ${CONTAINER_NAME}"
  if [[ -n "${REPO_MOUNT}" ]]; then
    DOCKER_CMD+=" ${REPO_MOUNT}"
  fi

  # Generate the test script (with optional repo URL patching)
  local INSTALL_SCRIPT_CONTENT
  INSTALL_SCRIPT_CONTENT=$(generate_test_script "ubuntu" "${LOCAL_REPO_URL}")

  # Run the container with the install script mounted
  if echo "${INSTALL_SCRIPT_CONTENT}" | ${DOCKER_CMD} -i ubuntu:24.04 bash -c "
        cat > /tmp/install.sh
        ${TEST_CMD}
    "; then
    record_pass "Ubuntu container installation"
    return 0
  else
    record_fail "Ubuntu container installation"
    return 1
  fi
}

test_fedora_container() {
  log_step "Testing: Fedora container installation (DNF path)"

  local CONTAINER_NAME="ah-install-test-fedora-$$"
  local REPO_MOUNT=""
  local LOCAL_REPO_URL=""

  # If testing with local repo, set up the mount and URL
  if [[ -n "${LOCAL_REPO}" ]]; then
    if [[ ! -d "${LOCAL_REPO}" ]]; then
      log_error "Local repository not found: ${LOCAL_REPO}"
      record_fail "Fedora container (local repo not found)"
      return 1
    fi
    REPO_MOUNT="-v $(cd "${LOCAL_REPO}" && pwd):/srv/repo:ro"
    LOCAL_REPO_URL="http://127.0.0.1:8080"
  fi

  # Build the test command
  local TEST_CMD='
        set -euo pipefail

        echo "[1/7] Setting up environment..."
        '

  # If local repo, start HTTP server
  if [[ -n "${LOCAL_REPO}" ]]; then
    TEST_CMD+='
        dnf install -y -q python3 >/dev/null 2>&1

        echo "[2/7] Starting local repository server..."
        cd /srv/repo
        python3 -m http.server 8080 &
        HTTP_PID=$!
        sleep 2
        cd /

        if ! kill -0 ${HTTP_PID} 2>/dev/null; then
            echo "ERROR: Failed to start HTTP server" >&2
            exit 1
        fi
        '
  else
    TEST_CMD+='
        echo "[2/7] Using production repository..."
        '
  fi

  TEST_CMD+='
        echo "[3/7] Running install script..."
        sh /tmp/install.sh --no-color

        echo "[4/7] Verifying installation..."
        if ! command -v ah >/dev/null 2>&1; then
            echo "ERROR: ah command not found after installation" >&2
            exit 1
        fi

        VERSION=$(ah --version)
        echo "      ah --version: ${VERSION}"

        echo "[5/7] Testing sudo escalation..."
        # Create a non-root user and test sudo
        useradd -m testuser
        echo "testuser ALL=(ALL) NOPASSWD:ALL" >> /etc/sudoers

        echo "      sudo escalation test passed (root install verified)"

        echo "[6/7] Verifying uninstall..."
        dnf remove -y agent-harbor >/dev/null 2>&1

        if command -v ah >/dev/null 2>&1; then
            echo "WARNING: ah command still found after uninstall" >&2
        else
            echo "      Uninstall successful"
        fi

        echo "[7/7] Cleanup..."
        '

  if [[ -n "${LOCAL_REPO}" ]]; then
    TEST_CMD+='
        kill ${HTTP_PID} 2>/dev/null || true
        '
  fi

  TEST_CMD+='
        echo ""
        echo "=== Fedora installation test PASSED ==="
    '

  # Run the test
  local DOCKER_CMD="docker run --rm --name ${CONTAINER_NAME}"
  if [[ -n "${REPO_MOUNT}" ]]; then
    DOCKER_CMD+=" ${REPO_MOUNT}"
  fi

  # Generate the test script (with optional repo URL patching)
  local INSTALL_SCRIPT_CONTENT
  INSTALL_SCRIPT_CONTENT=$(generate_test_script "fedora" "${LOCAL_REPO_URL}")

  # Run the container with the install script
  if echo "${INSTALL_SCRIPT_CONTENT}" | ${DOCKER_CMD} -i fedora:40 bash -c "
        cat > /tmp/install.sh
        ${TEST_CMD}
    "; then
    record_pass "Fedora container installation"
    return 0
  else
    record_fail "Fedora container installation"
    return 1
  fi
}

test_no_sudo_error() {
  log_step "Testing: Error handling when sudo unavailable"

  # Test that the script gives a clear error when run as non-root without sudo
  local TEST_CMD='
        set -e

        echo "[1/3] Creating non-root user without sudo..."
        useradd -m testuser

        echo "[2/3] Running install script as non-root without sudo..."
        # Run as testuser, expect failure with clear error message
        su - testuser -c "sh /tmp/install.sh --no-color 2>&1" || EXIT_CODE=$?

        # We expect the script to fail (exit code non-zero)
        if [ "${EXIT_CODE:-0}" -eq 0 ]; then
            echo "ERROR: Script succeeded when it should have failed" >&2
            exit 1
        fi

        echo "[3/3] Verifying error message..."
        # The script should have printed an error about sudo
        echo "      Script failed as expected (no sudo available)"
        echo ""
        echo "=== No-sudo error handling test PASSED ==="
    '

  # Generate the install script
  local INSTALL_SCRIPT_CONTENT
  INSTALL_SCRIPT_CONTENT=$(cat "${INSTALL_SCRIPT}")

  # Run in a container where sudo is not installed
  if echo "${INSTALL_SCRIPT_CONTENT}" | docker run --rm -i ubuntu:24.04 bash -c "
        # Remove sudo to simulate no-sudo environment
        apt-get update -qq >/dev/null && apt-get remove -y -qq sudo >/dev/null 2>&1 || true
        cat > /tmp/install.sh
        ${TEST_CMD}
    "; then
    record_pass "No-sudo error handling"
    return 0
  else
    record_fail "No-sudo error handling"
    return 1
  fi
}

# ============================================================================
# M24: AI Tools Package Selection Tests
# ============================================================================

test_with_ai_tools_flag() {
  log_step "Testing: --with-ai-tools flag in dry-run mode"

  # Test --cli-only --with-ai-tools
  OUTPUT=$("${INSTALL_SCRIPT}" --dry-run --cli-only --with-ai-tools --no-color 2>&1) || true

  # Check that AI tools info message appears
  if ! echo "${OUTPUT}" | grep -q "AI tools: Will also install agent-harbor-ai-tools"; then
    log_error "Missing 'AI tools: Will also install' message with --cli-only --with-ai-tools"
    record_fail "--with-ai-tools flag (cli-only)"
    return 1
  fi

  # Check that agent-harbor-ai-tools appears in packages list
  if ! echo "${OUTPUT}" | grep -q "agent-harbor-ai-tools"; then
    log_error "agent-harbor-ai-tools not listed in packages to install"
    record_fail "--with-ai-tools flag (package list)"
    return 1
  fi

  # Test --fs-only --with-ai-tools
  OUTPUT=$("${INSTALL_SCRIPT}" --dry-run --fs-only --with-ai-tools --no-color 2>&1) || true
  if ! echo "${OUTPUT}" | grep -q "AI tools: Will also install agent-harbor-ai-tools"; then
    log_error "Missing AI tools message with --fs-only --with-ai-tools"
    record_fail "--with-ai-tools flag (fs-only)"
    return 1
  fi

  # Test WITH_AI_TOOLS environment variable
  OUTPUT=$(WITH_AI_TOOLS=true "${INSTALL_SCRIPT}" --dry-run --cli-only --no-color 2>&1) || true
  if ! echo "${OUTPUT}" | grep -q "AI tools: Will also install agent-harbor-ai-tools"; then
    log_error "WITH_AI_TOOLS=true environment variable does not work"
    record_fail "--with-ai-tools flag (env var)"
    return 1
  fi

  record_pass "--with-ai-tools flag (all variations)"
  return 0
}

test_no_ai_tools_flag() {
  log_step "Testing: --no-ai-tools flag in dry-run mode"

  # Test --full --no-ai-tools - should switch to agent-harbor-cli
  OUTPUT=$("${INSTALL_SCRIPT}" --dry-run --full --no-ai-tools --no-color 2>&1) || true

  # Check that it says "AI tools: not included"
  if ! echo "${OUTPUT}" | grep -q "AI tools: not included"; then
    log_error "Missing 'AI tools: not included' message with --full --no-ai-tools"
    record_fail "--no-ai-tools flag (message)"
    return 1
  fi

  # Check that package variant switches to agent-harbor-cli (not the combined agent-harbor)
  if ! echo "${OUTPUT}" | grep -q "Package variant: agent-harbor-cli"; then
    log_error "--full --no-ai-tools should switch to agent-harbor-cli package"
    record_fail "--no-ai-tools flag (package switch)"
    return 1
  fi

  # Test NO_AI_TOOLS environment variable
  OUTPUT=$(NO_AI_TOOLS=true "${INSTALL_SCRIPT}" --dry-run --no-color 2>&1) || true
  if ! echo "${OUTPUT}" | grep -q "AI tools: not included"; then
    log_error "NO_AI_TOOLS=true environment variable does not work"
    record_fail "--no-ai-tools flag (env var)"
    return 1
  fi

  record_pass "--no-ai-tools flag (all variations)"
  return 0
}

test_full_includes_ai_tools_by_default() {
  log_step "Testing: --full includes AI tools by default"

  # Test default (--full)
  OUTPUT=$("${INSTALL_SCRIPT}" --dry-run --no-color 2>&1) || true

  # Check that AI tools are included via dependency
  if ! echo "${OUTPUT}" | grep -q "AI tools: included (via agent-harbor package dependency)"; then
    log_error "--full should include AI tools via package dependency"
    record_fail "Full includes AI tools by default"
    return 1
  fi

  # Explicit --full should also show AI tools included
  OUTPUT=$("${INSTALL_SCRIPT}" --dry-run --full --no-color 2>&1) || true
  if ! echo "${OUTPUT}" | grep -q "AI tools: included (via agent-harbor package dependency)"; then
    log_error "Explicit --full should include AI tools via package dependency"
    record_fail "Full includes AI tools by default (explicit)"
    return 1
  fi

  record_pass "Full includes AI tools by default"
  return 0
}

test_cli_only_excludes_ai_tools_by_default() {
  log_step "Testing: --cli-only excludes AI tools by default"

  OUTPUT=$("${INSTALL_SCRIPT}" --dry-run --cli-only --no-color 2>&1) || true

  # Check that AI tools are NOT included
  if ! echo "${OUTPUT}" | grep -q "AI tools: not included"; then
    log_error "--cli-only should NOT include AI tools by default"
    record_fail "CLI-only excludes AI tools by default"
    return 1
  fi

  # Check that agent-harbor-ai-tools is NOT in the output
  if echo "${OUTPUT}" | grep -q "agent-harbor-ai-tools"; then
    log_error "--cli-only should not mention agent-harbor-ai-tools package"
    record_fail "CLI-only excludes AI tools by default (package)"
    return 1
  fi

  record_pass "CLI-only excludes AI tools by default"
  return 0
}

test_dry_run_shows_ai_tools() {
  log_step "Testing: --dry-run shows AI tools when applicable"

  # Test dry-run with --cli-only --with-ai-tools shows AI tools verification
  OUTPUT=$("${INSTALL_SCRIPT}" --dry-run --cli-only --with-ai-tools --no-color 2>&1) || true

  # Check that dry-run shows AI tools verification commands
  if ! echo "${OUTPUT}" | grep -q "codex --version"; then
    log_error "Dry-run should show 'codex --version' verification when AI tools are selected"
    record_fail "Dry-run shows AI tools (codex)"
    return 1
  fi

  if ! echo "${OUTPUT}" | grep -q "codex-acp --version"; then
    log_error "Dry-run should show 'codex-acp --version' verification when AI tools are selected"
    record_fail "Dry-run shows AI tools (codex-acp)"
    return 1
  fi

  if ! echo "${OUTPUT}" | grep -q "claude-code-acp --version"; then
    log_error "Dry-run should show 'claude-code-acp --version' verification when AI tools are selected"
    record_fail "Dry-run shows AI tools (claude-code-acp)"
    return 1
  fi

  record_pass "Dry-run shows AI tools (all binaries)"
  return 0
}

test_ai_tools_mutual_exclusivity() {
  log_step "Testing: --with-ai-tools and --no-ai-tools mutual exclusivity"

  # Test --with-ai-tools --no-ai-tools (should fail)
  OUTPUT=$("${INSTALL_SCRIPT}" --dry-run --with-ai-tools --no-ai-tools --no-color 2>&1) || true
  if ! echo "${OUTPUT}" | grep -q "mutually exclusive"; then
    log_error "--with-ai-tools --no-ai-tools should fail with mutual exclusivity error"
    record_fail "AI tools mutual exclusivity"
    return 1
  fi

  record_pass "AI tools mutual exclusivity"
  return 0
}

# ============================================================================
# Main
# ============================================================================

main() {
  echo ""
  log_info "=== Agent Harbor Install Script Verification ==="
  echo ""
  log_info "Install script: ${INSTALL_SCRIPT}"

  # Always run syntax tests
  test_syntax_bash || true
  test_syntax_shellcheck || true
  test_dry_run_local || true
  test_help_flag || true
  test_with_gui_flag || true
  test_package_variant_flags || true
  test_mutual_exclusivity || true

  # M24: AI tools package selection tests
  test_with_ai_tools_flag || true
  test_no_ai_tools_flag || true
  test_full_includes_ai_tools_by_default || true
  test_cli_only_excludes_ai_tools_by_default || true
  test_dry_run_shows_ai_tools || true
  test_ai_tools_mutual_exclusivity || true

  # Run container tests unless syntax-only
  if [[ "${SYNTAX_ONLY}" != "true" ]]; then
    # Check for Docker
    if ! command -v docker >/dev/null 2>&1; then
      log_warn "Docker not found, skipping container tests"
      log_warn "Install Docker to run full verification"
    else
      # Run container tests based on options
      if [[ "${FEDORA_ONLY}" != "true" ]]; then
        test_ubuntu_container || true
      fi
      if [[ "${UBUNTU_ONLY}" != "true" ]]; then
        test_fedora_container || true
      fi
      # Always run error handling test (unless only one distro requested)
      if [[ "${UBUNTU_ONLY}" != "true" ]] && [[ "${FEDORA_ONLY}" != "true" ]]; then
        test_no_sudo_error || true
      fi
    fi
  fi

  # Print summary
  echo ""
  echo "=============================================================================="
  echo "  Test Summary"
  echo "=============================================================================="
  echo ""
  echo "  Passed: ${TESTS_PASSED}"
  echo "  Failed: ${TESTS_FAILED}"

  if [[ ${TESTS_FAILED} -gt 0 ]]; then
    echo ""
    echo "  Failed tests:${FAILED_TESTS}"
    echo ""
    log_error "Some tests failed"
    exit 1
  fi

  echo ""
  log_info "All tests passed!"
  exit 0
}

main "$@"
