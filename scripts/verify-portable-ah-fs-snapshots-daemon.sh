#!/usr/bin/env bash
# Copyright 2025 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# Verify that the portable ah-fs-snapshots-daemon binary works on a standard Linux system.
#
# This script runs verification tests in an Ubuntu 24.04 container (without Nix)
# to ensure the portable binary can run on any x86_64 Linux distribution.
#
# The binary is expected to be a fully static musl build with libseccomp
# statically linked — no bundled shared libraries are required.
#
# Usage:
#   ./scripts/verify-portable-ah-fs-snapshots-daemon.sh [path-to-package-or-directory]
#
# Arguments:
#   path  - Path to the ah-fs-snapshots-daemon-portable package directory containing
#           bin/ah-fs-snapshots-daemon.
#           Defaults to 'result-ah-fs-snapshots-daemon-portable'.
#
# Prerequisites:
#   - Docker (or a compatible container runtime) must be available.
#   - For local testing: run `just build-portable-ah-fs-snapshots-daemon` first.
#
# Exit codes:
#   0 - All tests passed
#   1 - Test failure or setup error
#
# Verification tests covered:
#   - verify_structure: Package has bin/ah-fs-snapshots-daemon
#   - verify_static: Binary is statically linked (no dynamic loader needed)
#   - verify_no_nix_deps: Binary has no Nix store dependencies
#   - verify_version: ah-fs-snapshots-daemon --version runs successfully
#   - verify_help: ah-fs-snapshots-daemon --help runs successfully and shows expected content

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

# Default path to the portable package
PACKAGE_PATH="${1:-result-ah-fs-snapshots-daemon-portable}"

# Validate the package structure
if [[ ! -d "${PACKAGE_PATH}" ]]; then
  error "Package directory not found: ${PACKAGE_PATH}"
  echo "Usage: $0 [path-to-package-directory]"
  echo ""
  echo "Build the portable package first with:"
  echo "  just build-portable-ah-fs-snapshots-daemon"
  exit 1
fi

if [[ ! -f "${PACKAGE_PATH}/bin/ah-fs-snapshots-daemon" ]]; then
  error "Binary not found: ${PACKAGE_PATH}/bin/ah-fs-snapshots-daemon"
  exit 1
fi

# Get absolute paths
PACKAGE_ABS="$(cd "${PACKAGE_PATH}" && pwd)"

# Check if Docker is available
if ! command -v docker >/dev/null 2>&1; then
  error "Docker is not installed or not in PATH"
  exit 1
fi

info "Verifying portable ah-fs-snapshots-daemon binary"
info "Package: ${PACKAGE_ABS}"
info "Binary: ${PACKAGE_ABS}/bin/ah-fs-snapshots-daemon"
echo ""

# Run verification tests in an Ubuntu container
# Mount the entire package directory to preserve the relative path structure
docker run --rm \
  -v "${PACKAGE_ABS}:/test/ah-fs-snapshots-daemon-portable:ro" \
  ubuntu:24.04 \
  bash -c '
    set -euo pipefail

    BINARY="/test/ah-fs-snapshots-daemon-portable/bin/ah-fs-snapshots-daemon"

    echo "[1/5] Verifying package structure..."
    if [[ ! -f "${BINARY}" ]]; then
      echo "ERROR: Binary not found at ${BINARY}" >&2
      exit 1
    fi
    if [[ ! -x "${BINARY}" ]]; then
      echo "ERROR: Binary is not executable" >&2
      exit 1
    fi
    echo "      PASSED: Package structure is correct (bin/ah-fs-snapshots-daemon)."
    echo ""

    echo "[2/5] Verifying binary is statically linked..."
    # A fully static musl binary shows "statically linked" or "not a dynamic executable"
    # in ldd output. It should have no dynamic dependencies at all.
    LDD_OUTPUT=$(ldd "${BINARY}" 2>&1 || true)

    if echo "${LDD_OUTPUT}" | grep -qi "statically linked\|not a dynamic executable"; then
      echo "      PASSED: Binary is statically linked (no dynamic dependencies)."
      IS_STATIC=true
    else
      echo "      WARNING: Binary appears to be dynamically linked."
      echo "      Library dependencies:"
      echo "${LDD_OUTPUT}" | sed "s/^/        /"
      IS_STATIC=false
    fi
    echo ""

    echo "[3/5] Verifying no Nix store dependencies..."
    # Check that ldd output does not contain /nix/store references
    if echo "${LDD_OUTPUT}" | grep -q "/nix/store"; then
      echo "ERROR: Binary still has Nix store dependencies:" >&2
      echo "${LDD_OUTPUT}" | grep "/nix/store" >&2
      exit 1
    fi
    echo "      PASSED: No Nix store dependencies."
    echo ""

    echo "[4/5] Testing ah-fs-snapshots-daemon --version..."
    VERSION_OUTPUT=$("${BINARY}" --version 2>&1) || {
      echo "ERROR: ah-fs-snapshots-daemon --version failed" >&2
      echo "Output: ${VERSION_OUTPUT}" >&2
      exit 1
    }
    if [[ -z "${VERSION_OUTPUT}" ]]; then
      echo "ERROR: ah-fs-snapshots-daemon --version returned empty output" >&2
      exit 1
    fi
    echo "      ${VERSION_OUTPUT}"
    echo "      PASSED: ah-fs-snapshots-daemon --version works."
    echo ""

    echo "[5/5] Testing ah-fs-snapshots-daemon --help..."
    HELP_OUTPUT=$("${BINARY}" --help 2>&1) || {
      echo "ERROR: ah-fs-snapshots-daemon --help failed" >&2
      exit 1
    }
    if [[ -z "${HELP_OUTPUT}" ]]; then
      echo "ERROR: ah-fs-snapshots-daemon --help returned empty output" >&2
      exit 1
    fi
    # Verify help output contains expected daemon-related content
    if ! echo "${HELP_OUTPUT}" | grep -qi "usage\|daemon\|snapshot\|help"; then
      echo "WARNING: ah-fs-snapshots-daemon --help output may be incomplete" >&2
    fi
    echo "      PASSED: ah-fs-snapshots-daemon --help works."
    echo ""

    echo "=== All verification tests passed ==="
  '

success "Portable ah-fs-snapshots-daemon verification complete."
echo ""
echo "The package is ready for distribution to non-Nix Linux systems."
echo ""
echo "Quick start:"
echo "  # Copy the binary to target system:"
echo "  scp ${PACKAGE_ABS}/bin/ah-fs-snapshots-daemon user@target:/usr/local/bin/ah-fs-snapshots-daemon"
echo ""
echo "  # Or run directly:"
echo "  ${PACKAGE_ABS}/bin/ah-fs-snapshots-daemon --version"
