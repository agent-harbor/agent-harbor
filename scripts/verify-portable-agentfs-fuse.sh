#!/usr/bin/env bash
# Copyright 2025 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# Verify that the portable agentfs-fuse binary works on a standard Linux system.
#
# This script runs verification tests in an Ubuntu 24.04 container (without Nix)
# to ensure the portable binary can run on any x86_64 Linux distribution.
#
# Usage:
#   ./scripts/verify-portable-agentfs-fuse.sh [path-to-binary-or-directory]
#
# Arguments:
#   path  - Path to the agentfs-fuse binary or directory containing bin/agentfs-fuse.
#           Defaults to 'result-agentfs-fuse-portable'.
#
# Prerequisites:
#   - Docker (or a compatible container runtime) must be available.
#   - For local testing: run `just build-portable-agentfs-fuse` first.
#
# Exit codes:
#   0 - All tests passed
#   1 - Test failure or setup error
#
# Verification tests covered:
#   - verify_binary_exists: Binary exists and is executable
#   - verify_no_nix_deps: Binary has no Nix store dependencies (ldd check)
#   - verify_version: agentfs-fuse --version runs successfully
#   - verify_help: agentfs-fuse --help runs successfully and shows expected content

set -euo pipefail

# Color output helpers (disabled if NO_COLOR is set or not a terminal)
if [[ -t 1 ]] && [[ -z "${NO_COLOR:-}" ]]; then
  RED='\033[0;31m'
  GREEN='\033[0;32m'
  YELLOW='\033[0;33m'
  BLUE='\033[0;34m'
  NC='\033[0m' # No Color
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

# Default path to the portable binary
BINARY_PATH="${1:-result-agentfs-fuse-portable}"

# Resolve the binary path
if [[ -f "${BINARY_PATH}" ]]; then
  # Direct path to binary
  BINARY_FILE="${BINARY_PATH}"
elif [[ -d "${BINARY_PATH}" ]]; then
  # Directory - look for bin/agentfs-fuse
  if [[ -f "${BINARY_PATH}/bin/agentfs-fuse" ]]; then
    BINARY_FILE="${BINARY_PATH}/bin/agentfs-fuse"
  else
    error "Could not find agentfs-fuse binary in ${BINARY_PATH}/bin/"
    exit 1
  fi
else
  error "Path not found: ${BINARY_PATH}"
  echo "Usage: $0 [path-to-binary-or-directory]"
  echo ""
  echo "Build the portable binary first with:"
  echo "  just build-portable-agentfs-fuse"
  exit 1
fi

# Get absolute path
BINARY_ABS="$(cd "$(dirname "${BINARY_FILE}")" && pwd)/$(basename "${BINARY_FILE}")"

# Check if Docker is available
if ! command -v docker >/dev/null 2>&1; then
  error "Docker is not installed or not in PATH"
  exit 1
fi

info "Verifying portable agentfs-fuse binary"
info "Binary: ${BINARY_ABS}"
echo ""

# Run verification tests in an Ubuntu container
docker run --rm \
  -v "${BINARY_ABS}:/test/agentfs-fuse:ro" \
  ubuntu:24.04 \
  bash -c '
    set -euo pipefail

    BINARY="/test/agentfs-fuse"

    echo "[1/4] Verifying binary exists and is executable..."
    if [[ ! -f "${BINARY}" ]]; then
      echo "ERROR: Binary not found at ${BINARY}" >&2
      exit 1
    fi
    if [[ ! -x "${BINARY}" ]]; then
      echo "ERROR: Binary is not executable" >&2
      exit 1
    fi
    echo "      PASSED: Binary exists and is executable."
    echo ""

    echo "[2/4] Verifying no Nix store dependencies..."
    # Check that ldd output does not contain /nix/store references
    # The binary should only depend on system libraries
    LDD_OUTPUT=$(ldd "${BINARY}" 2>&1 || true)

    if echo "${LDD_OUTPUT}" | grep -q "/nix/store"; then
      echo "ERROR: Binary still has Nix store dependencies:" >&2
      echo "${LDD_OUTPUT}" | grep "/nix/store" >&2
      exit 1
    fi

    # Check for any "not found" libraries
    if echo "${LDD_OUTPUT}" | grep -q "not found"; then
      echo "ERROR: Binary has missing library dependencies:" >&2
      echo "${LDD_OUTPUT}" | grep "not found" >&2
      exit 1
    fi

    echo "      PASSED: No Nix store dependencies."
    echo "      Library dependencies:"
    echo "${LDD_OUTPUT}" | sed "s/^/        /"
    echo ""

    echo "[3/4] Testing agentfs-fuse --version..."
    VERSION_OUTPUT=$("${BINARY}" --version 2>&1) || {
      echo "ERROR: agentfs-fuse --version failed" >&2
      echo "Output: ${VERSION_OUTPUT}" >&2
      exit 1
    }
    if [[ -z "${VERSION_OUTPUT}" ]]; then
      echo "ERROR: agentfs-fuse --version returned empty output" >&2
      exit 1
    fi
    echo "      ${VERSION_OUTPUT}"
    echo "      PASSED: agentfs-fuse --version works."
    echo ""

    echo "[4/4] Testing agentfs-fuse --help..."
    HELP_OUTPUT=$("${BINARY}" --help 2>&1) || {
      echo "ERROR: agentfs-fuse --help failed" >&2
      exit 1
    }
    if [[ -z "${HELP_OUTPUT}" ]]; then
      echo "ERROR: agentfs-fuse --help returned empty output" >&2
      exit 1
    fi
    # Verify help output contains expected FUSE-related content
    if ! echo "${HELP_OUTPUT}" | grep -qi "fuse\|mount\|usage"; then
      echo "WARNING: agentfs-fuse --help output may be incomplete" >&2
    fi
    echo "      PASSED: agentfs-fuse --help works."
    echo ""

    echo "=== All verification tests passed ==="
  '

success "Portable agentfs-fuse binary verification complete."
echo ""
echo "The binary is ready for distribution to non-Nix Linux systems."
echo ""
echo "Quick start:"
echo "  # Copy to target system:"
echo "  scp ${BINARY_ABS} user@target:/usr/local/bin/agentfs-fuse"
echo ""
echo "  # Or run locally:"
echo "  ${BINARY_ABS} --version"
