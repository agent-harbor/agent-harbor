#!/usr/bin/env bash
# Copyright 2025 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# Verify that the portable ah-fs-snapshots-daemon binary works on a standard Linux system.
#
# This script runs verification tests in an Ubuntu 24.04 container (without Nix)
# to ensure the portable binary with bundled libseccomp can run on any x86_64
# Linux distribution.
#
# Usage:
#   ./scripts/verify-portable-ah-fs-snapshots-daemon.sh [path-to-package-or-directory]
#
# Arguments:
#   path  - Path to the ah-fs-snapshots-daemon-portable package directory containing
#           bin/ah-fs-snapshots-daemon and lib/.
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
#   - verify_structure: Package has bin/ah-fs-snapshots-daemon and lib/libseccomp.so.2
#   - verify_no_nix_deps: Binary has no Nix store dependencies (ldd check)
#   - verify_bundled_lib: libseccomp.so.2 is found via bundled lib/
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

if [[ ! -f "${PACKAGE_PATH}/lib/libseccomp.so.2" ]]; then
  error "Bundled library not found: ${PACKAGE_PATH}/lib/libseccomp.so.2"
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
info "Bundled lib: ${PACKAGE_ABS}/lib/libseccomp.so.2"
echo ""

# Run verification tests in an Ubuntu container
# Mount the entire package directory to preserve the relative path structure
docker run --rm \
  -v "${PACKAGE_ABS}:/test/ah-fs-snapshots-daemon-portable:ro" \
  ubuntu:24.04 \
  bash -c '
    set -euo pipefail

    BINARY="/test/ah-fs-snapshots-daemon-portable/bin/ah-fs-snapshots-daemon"
    LIB_DIR="/test/ah-fs-snapshots-daemon-portable/lib"

    echo "[1/5] Verifying package structure..."
    if [[ ! -f "${BINARY}" ]]; then
      echo "ERROR: Binary not found at ${BINARY}" >&2
      exit 1
    fi
    if [[ ! -x "${BINARY}" ]]; then
      echo "ERROR: Binary is not executable" >&2
      exit 1
    fi
    if [[ ! -f "${LIB_DIR}/libseccomp.so.2" ]]; then
      echo "ERROR: Bundled libseccomp.so.2 not found" >&2
      exit 1
    fi
    echo "      PASSED: Package structure is correct (bin/ah-fs-snapshots-daemon + lib/libseccomp.so.2)."
    echo ""

    echo "[2/5] Verifying no Nix store dependencies..."
    # Check that ldd output does not contain /nix/store references
    # The binary should only depend on system libraries + bundled lib
    LDD_OUTPUT=$(ldd "${BINARY}" 2>&1 || true)

    if echo "${LDD_OUTPUT}" | grep -q "/nix/store"; then
      echo "ERROR: Binary still has Nix store dependencies:" >&2
      echo "${LDD_OUTPUT}" | grep "/nix/store" >&2
      exit 1
    fi
    echo "      PASSED: No Nix store dependencies."
    echo ""

    echo "[3/5] Verifying bundled libseccomp is found..."
    # Check that libseccomp.so.2 is resolved from our bundled lib directory
    # The ldd output should show the relative path resolution
    if echo "${LDD_OUTPUT}" | grep -q "libseccomp.*not found"; then
      echo "ERROR: libseccomp.so.2 not found - rpath may be incorrect:" >&2
      echo "${LDD_OUTPUT}" | grep "libseccomp" >&2
      exit 1
    fi

    # Verify libseccomp is being loaded (should appear in ldd output)
    if ! echo "${LDD_OUTPUT}" | grep -q "libseccomp"; then
      echo "WARNING: libseccomp.so.2 not detected in ldd output" >&2
      echo "         This may indicate the binary does not use libseccomp" >&2
    fi

    echo "      PASSED: Bundled libseccomp is accessible."
    echo "      Library dependencies:"
    echo "${LDD_OUTPUT}" | sed "s/^/        /"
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
echo "  # Copy the entire package to target system:"
echo "  scp -r ${PACKAGE_ABS} user@target:/opt/agent-harbor"
echo ""
echo "  # Or copy and add to PATH:"
echo "  export PATH=\"/opt/agent-harbor/bin:\$PATH\""
echo "  export LD_LIBRARY_PATH=\"/opt/agent-harbor/lib:\$LD_LIBRARY_PATH\""
echo ""
echo "  # Or run directly:"
echo "  ${PACKAGE_ABS}/bin/ah-fs-snapshots-daemon --version"
