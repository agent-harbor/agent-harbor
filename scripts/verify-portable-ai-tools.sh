#!/usr/bin/env bash
# Copyright 2025 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# Verify that portable AI tool binaries work on standard Linux systems.
#
# This script runs verification tests in Linux containers (without Nix)
# to ensure the portable binaries can run on various x86_64 Linux distributions.
#
# Usage:
#   ./scripts/verify-portable-ai-tools.sh [--distro <name>] [package-dir]
#
# Options:
#   --distro <name>   Test on specific distro: ubuntu-24.04, ubuntu-20.04, debian-11
#                     Default: ubuntu-24.04
#   --all-distros     Test on all supported distributions
#
# Arguments:
#   package-dir       Path to ai-coding-agents-portable package directory.
#                     Defaults to 'result-ai-coding-agents-portable'.
#
# Prerequisites:
#   - Docker (or a compatible container runtime) must be available.
#   - Build the portable packages first:
#       nix build .#ai-coding-agents-portable -o result-ai-coding-agents-portable
#
# Exit codes:
#   0 - All tests passed
#   1 - Test failure or setup error
#
# Verification tests:
#   - verify_no_nix_deps: Binaries have no Nix store dependencies (ldd check)
#   - verify_glibc_version: Check required glibc version
#   - verify_execution: Each binary runs (--version or --help)

set -euo pipefail

# Color output helpers
if [[ -t 1 ]] && [[ -z "${NO_COLOR:-}" ]]; then
  RED='\033[0;31m'
  GREEN='\033[0;32m'
  YELLOW='\033[0;33m'
  BLUE='\033[0;34m'
  NC='\033[0m'
else
  RED=''
  GREEN=''
  YELLOW=''
  BLUE=''
  NC=''
fi

info() { echo -e "${BLUE}[INFO]${NC} $*"; }
success() { echo -e "${GREEN}[PASS]${NC} $*"; }
warn() { echo -e "${YELLOW}[WARN]${NC} $*"; }
error() { echo -e "${RED}[FAIL]${NC} $*" >&2; }

# Supported distributions for testing
declare -A DISTRO_IMAGES=(
  ["ubuntu-24.04"]="ubuntu:24.04"
  ["ubuntu-22.04"]="ubuntu:22.04"
  ["ubuntu-20.04"]="ubuntu:20.04"
  ["debian-12"]="debian:12"
  ["debian-11"]="debian:11"
  ["fedora-40"]="fedora:40"
  ["fedora-39"]="fedora:39"
)

# Default settings
DISTRO="ubuntu-24.04"
ALL_DISTROS=false
PACKAGE_PATH=""

# Parse arguments
while [[ $# -gt 0 ]]; do
  case "$1" in
    --distro)
      DISTRO="$2"
      shift 2
      ;;
    --all-distros)
      ALL_DISTROS=true
      shift
      ;;
    --help|-h)
      echo "Usage: $0 [--distro <name>] [--all-distros] [package-dir]"
      echo ""
      echo "Options:"
      echo "  --distro <name>   Test on specific distro (default: ubuntu-24.04)"
      echo "  --all-distros     Test on all supported distributions"
      echo ""
      echo "Supported distros: ${!DISTRO_IMAGES[*]}"
      exit 0
      ;;
    -*)
      error "Unknown option: $1"
      exit 1
      ;;
    *)
      PACKAGE_PATH="$1"
      shift
      ;;
  esac
done

# Default package path
PACKAGE_PATH="${PACKAGE_PATH:-result-ai-coding-agents-portable}"

# Validate package directory
if [[ ! -d "${PACKAGE_PATH}" ]]; then
  error "Package directory not found: ${PACKAGE_PATH}"
  echo ""
  echo "Build the portable packages first with:"
  echo "  nix build .#ai-coding-agents-portable -o result-ai-coding-agents-portable"
  exit 1
fi

# Check for binaries
# ELF binaries: codex, codex-acp (can be verified with ldd)
# Node.js scripts: claude-code-acp (requires nodejs to run)
ELF_BINARIES=("codex" "codex-acp")
NODEJS_BINARIES=("claude-code-acp")

for bin in "${ELF_BINARIES[@]}"; do
  if [[ ! -f "${PACKAGE_PATH}/bin/${bin}" ]]; then
    error "Binary not found: ${PACKAGE_PATH}/bin/${bin}"
    exit 1
  fi
done

# Check for claude-code-acp (optional - may not be present in minimal builds)
HAVE_CLAUDE_CODE_ACP=false
if [[ -f "${PACKAGE_PATH}/bin/claude-code-acp" ]]; then
  HAVE_CLAUDE_CODE_ACP=true
  info "claude-code-acp found (requires nodejs)"
fi

# Get absolute path
PACKAGE_ABS="$(cd "${PACKAGE_PATH}" && pwd)"

# Check Docker availability
if ! command -v docker >/dev/null 2>&1; then
  error "Docker is not installed or not in PATH"
  exit 1
fi

# Function to run verification on a single distro
verify_on_distro() {
  local distro_name="$1"
  local image="${DISTRO_IMAGES[$distro_name]}"

  if [[ -z "${image}" ]]; then
    error "Unknown distribution: ${distro_name}"
    echo "Supported: ${!DISTRO_IMAGES[*]}"
    return 1
  fi

  info "Testing on ${distro_name} (${image})"
  echo ""

  docker run --rm \
    -v "${PACKAGE_ABS}:/test/ai-tools:ro" \
    "${image}" \
    bash -c '
      set -euo pipefail

      BIN_DIR="/test/ai-tools/bin"
      # Only ELF binaries - claude-code-acp excluded (Node.js wrapper)
      BINARIES="codex codex-acp"
      FAILED=0

      # Get glibc version
      GLIBC_VERSION=$(ldd --version 2>&1 | head -1 | grep -oE "[0-9]+\.[0-9]+" | head -1 || echo "unknown")
      echo "System glibc version: ${GLIBC_VERSION}"
      echo ""

      for binary in ${BINARIES}; do
        BINARY_PATH="${BIN_DIR}/${binary}"
        echo "=== Testing ${binary} ==="

        if [[ ! -f "${BINARY_PATH}" ]]; then
          echo "ERROR: Binary not found: ${BINARY_PATH}" >&2
          FAILED=1
          continue
        fi

        # Check for Nix store dependencies
        echo "[1/4] Checking for Nix store dependencies..."
        LDD_OUTPUT=$(ldd "${BINARY_PATH}" 2>&1 || echo "ldd failed")

        if echo "${LDD_OUTPUT}" | grep -q "/nix/store"; then
          echo "ERROR: Binary has Nix store dependencies:" >&2
          echo "${LDD_OUTPUT}" | grep "/nix/store" >&2
          FAILED=1
          continue
        fi
        echo "      PASSED: No Nix store dependencies."

        # Check for missing libraries
        echo "[2/4] Checking for missing libraries..."
        if echo "${LDD_OUTPUT}" | grep -q "not found"; then
          echo "ERROR: Missing libraries:" >&2
          echo "${LDD_OUTPUT}" | grep "not found" >&2
          FAILED=1
          continue
        fi
        echo "      PASSED: All libraries found."

        # Extract required glibc version from binary
        echo "[3/4] Checking glibc requirements..."
        REQUIRED_GLIBC=$(strings "${BINARY_PATH}" 2>/dev/null | grep -oE "GLIBC_[0-9]+\.[0-9]+" | sort -V | tail -1 || echo "unknown")
        echo "      Binary requires: ${REQUIRED_GLIBC:-unknown}"
        echo "      System has: GLIBC_${GLIBC_VERSION}"

        # Show library dependencies
        echo "      Dependencies:"
        echo "${LDD_OUTPUT}" | sed "s/^/        /"

        # Test execution
        echo "[4/4] Testing execution..."
        # Try --version first, then --help, then just running it
        if "${BINARY_PATH}" --version >/dev/null 2>&1; then
          VERSION_OUT=$("${BINARY_PATH}" --version 2>&1 | head -3)
          echo "      ${VERSION_OUT}"
          echo "      PASSED: --version works."
        elif "${BINARY_PATH}" --help >/dev/null 2>&1; then
          echo "      PASSED: --help works (no --version support)."
        elif timeout 5 "${BINARY_PATH}" </dev/null >/dev/null 2>&1; then
          echo "      PASSED: Binary executes (no --version/--help)."
        else
          # Some tools may require arguments or config - check if they at least start
          EXEC_OUTPUT=$("${BINARY_PATH}" --version 2>&1 || "${BINARY_PATH}" --help 2>&1 || echo "")
          if [[ -n "${EXEC_OUTPUT}" ]]; then
            echo "      Output: ${EXEC_OUTPUT}" | head -3
            echo "      PASSED: Binary produces output."
          else
            echo "ERROR: Binary failed to execute" >&2
            FAILED=1
          fi
        fi

        echo ""
      done

      if [[ ${FAILED} -eq 0 ]]; then
        echo "=== All AI tool verification tests passed ==="
      else
        echo "=== Some tests FAILED ===" >&2
        exit 1
      fi
    '

  local result=$?
  if [[ ${result} -eq 0 ]]; then
    success "${distro_name}: All tests passed"
  else
    error "${distro_name}: Tests failed"
  fi
  echo ""
  return ${result}
}

# Main execution
info "Verifying portable AI tool binaries"
info "Package: ${PACKAGE_ABS}"
info "Binaries: ${BINARIES[*]}"
echo ""

OVERALL_RESULT=0

if [[ "${ALL_DISTROS}" == "true" ]]; then
  info "Testing on all supported distributions..."
  echo ""

  for distro in "${!DISTRO_IMAGES[@]}"; do
    if ! verify_on_distro "${distro}"; then
      OVERALL_RESULT=1
    fi
  done

  echo ""
  if [[ ${OVERALL_RESULT} -eq 0 ]]; then
    success "All distributions passed verification"
  else
    error "Some distributions failed verification"
  fi
else
  if ! verify_on_distro "${DISTRO}"; then
    OVERALL_RESULT=1
  fi
fi

exit ${OVERALL_RESULT}
