#!/usr/bin/env bash
# Copyright 2025 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# Verify M21: Linux System Dependencies and systemd Service
#
# This script tests the systemd service unit file and package dependencies
# added in milestone M21. It validates:
#   - systemd unit file is installed correctly
#   - systemd unit file passes systemd-analyze verify
#   - postinstall script calls systemctl daemon-reload
#   - preremove script stops and disables the service
#   - tmux is declared as a hard dependency (deb: Depends, rpm: Requires)
#   - zellij is declared as a soft dependency (deb: Recommends, rpm: Recommends)
#   - zellij optdepends for Arch
#
# Usage:
#   ./scripts/verify-m21-systemd-deps.sh --deb <path-to-deb>
#   ./scripts/verify-m21-systemd-deps.sh --rpm <path-to-rpm>
#   ./scripts/verify-m21-systemd-deps.sh --arch <path-to-pkg.tar.zst>
#   ./scripts/verify-m21-systemd-deps.sh --unit-file    # Validate unit file locally
#   ./scripts/verify-m21-systemd-deps.sh --scripts      # Validate scripts contain expected commands
#
# Exit codes:
#   0 - All tests passed
#   1 - Test failure
#
# Verification tests covered:
#   - verify_systemd_unit_installed: Package installs .service file to /usr/lib/systemd/system/
#   - verify_systemd_unit_valid: systemd-analyze verify reports no errors
#   - verify_daemon_reload_on_install: postinstall script calls systemctl daemon-reload
#   - verify_service_stopped_on_remove: preremove script stops and disables the service
#   - verify_tmux_hard_dependency_deb: .deb declares Depends: tmux
#   - verify_tmux_hard_dependency_rpm: .rpm declares Requires: tmux
#   - verify_zellij_soft_dependency_deb: .deb declares Recommends: zellij
#   - verify_zellij_soft_dependency_rpm: .rpm declares Recommends: zellij
#   - verify_zellij_optdepends_arch: zellij is an Arch optdepend

set -euo pipefail

# Script directory for relative path resolution
SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd "${SCRIPT_DIR}/.." && pwd)"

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

# Print usage information
usage() {
  cat <<EOF
Usage: $0 [OPTIONS]

Options:
  --deb PATH         Test a .deb package for M21 compliance
  --rpm PATH         Test an .rpm package for M21 compliance
  --arch PATH        Test an Arch .pkg.tar.zst package for M21 compliance
  --unit-file        Validate the systemd unit file locally (no package required)
  --scripts          Validate postinstall/preremove scripts contain expected commands
  --all-local        Run all local validation tests (unit-file + scripts)
  --help             Show this help message

Examples:
  $0 --unit-file
  $0 --scripts
  $0 --all-local
  $0 --deb dist/agent-harbor-cli_1.0.0_amd64.deb
  $0 --rpm dist/agent-harbor-cli-1.0.0-1.x86_64.rpm
  $0 --arch dist/agent-harbor-cli-1.0.0-1-x86_64.pkg.tar.zst
EOF
}

# Track test results
TESTS_PASSED=0
TESTS_FAILED=0
TESTS_SKIPPED=0

test_pass() {
  local test_name="$1"
  success "${test_name}"
  TESTS_PASSED=$((TESTS_PASSED + 1))
}

test_fail() {
  local test_name="$1"
  local reason="${2:-}"
  if [[ -n "${reason}" ]]; then
    error "${test_name}: ${reason}"
  else
    error "${test_name}"
  fi
  TESTS_FAILED=$((TESTS_FAILED + 1))
}

test_skip() {
  local test_name="$1"
  local reason="${2:-}"
  if [[ -n "${reason}" ]]; then
    warn "SKIP: ${test_name}: ${reason}"
  else
    warn "SKIP: ${test_name}"
  fi
  TESTS_SKIPPED=$((TESTS_SKIPPED + 1))
}

# Validate the systemd unit file exists and has correct structure
verify_systemd_unit_file() {
  info "Validating systemd unit file..."

  local unit_file="${REPO_ROOT}/packaging/systemd/ah-fs-snapshots-daemon.service"

  if [[ ! -f "${unit_file}" ]]; then
    test_fail "verify_systemd_unit_file_exists" "Unit file not found: ${unit_file}"
    return 1
  fi
  test_pass "verify_systemd_unit_file_exists"

  # Check for required sections
  if ! grep -q '^\[Unit\]' "${unit_file}"; then
    test_fail "verify_systemd_unit_has_unit_section" "[Unit] section missing"
    return 1
  fi
  test_pass "verify_systemd_unit_has_unit_section"

  if ! grep -q '^\[Service\]' "${unit_file}"; then
    test_fail "verify_systemd_unit_has_service_section" "[Service] section missing"
    return 1
  fi
  test_pass "verify_systemd_unit_has_service_section"

  if ! grep -q '^\[Install\]' "${unit_file}"; then
    test_fail "verify_systemd_unit_has_install_section" "[Install] section missing"
    return 1
  fi
  test_pass "verify_systemd_unit_has_install_section"

  # Check for required directives
  if ! grep -q '^ExecStart=/usr/bin/ah-fs-snapshots-daemon' "${unit_file}"; then
    test_fail "verify_systemd_unit_execstart" "ExecStart directive missing or incorrect"
    return 1
  fi
  test_pass "verify_systemd_unit_execstart"

  if ! grep -q '^Restart=on-failure' "${unit_file}"; then
    test_fail "verify_systemd_unit_restart" "Restart=on-failure directive missing"
    return 1
  fi
  test_pass "verify_systemd_unit_restart"

  if ! grep -q '^WantedBy=multi-user.target' "${unit_file}"; then
    test_fail "verify_systemd_unit_wantedby" "WantedBy=multi-user.target directive missing"
    return 1
  fi
  test_pass "verify_systemd_unit_wantedby"

  # Run systemd-analyze verify if available
  if command -v systemd-analyze >/dev/null 2>&1; then
    info "Running systemd-analyze verify..."
    # systemd-analyze verify returns non-zero for warnings too, so capture output
    local verify_output
    if verify_output=$(systemd-analyze verify "${unit_file}" 2>&1); then
      test_pass "verify_systemd_unit_valid"
    else
      # Check if it's just warnings (unit not found, etc.) or actual errors
      if echo "${verify_output}" | grep -qi "error"; then
        test_fail "verify_systemd_unit_valid" "systemd-analyze found errors: ${verify_output}"
        return 1
      else
        # Just warnings about missing unit references, that's OK
        warn "systemd-analyze warnings (non-fatal): ${verify_output}"
        test_pass "verify_systemd_unit_valid"
      fi
    fi
  else
    test_skip "verify_systemd_unit_valid" "systemd-analyze not available"
  fi

  return 0
}

# Validate the postinstall script contains daemon-reload
verify_postinstall_script() {
  info "Validating postinstall script..."

  local postinstall="${REPO_ROOT}/packaging/nfpm/scripts/postinstall.sh"

  if [[ ! -f "${postinstall}" ]]; then
    test_fail "verify_postinstall_exists" "postinstall.sh not found"
    return 1
  fi
  test_pass "verify_postinstall_exists"

  # Check for systemctl daemon-reload command
  if ! grep -q 'systemctl daemon-reload' "${postinstall}"; then
    test_fail "verify_daemon_reload_on_install" "systemctl daemon-reload not found in postinstall.sh"
    return 1
  fi
  test_pass "verify_daemon_reload_on_install"

  # Check for systemd availability check (defensive programming)
  if ! grep -q 'command -v systemctl' "${postinstall}"; then
    test_fail "verify_postinstall_checks_systemctl" "postinstall.sh doesn't check for systemctl availability"
    return 1
  fi
  test_pass "verify_postinstall_checks_systemctl"

  return 0
}

# Validate the preremove script stops and disables the service
verify_preremove_script() {
  info "Validating preremove script..."

  local preremove="${REPO_ROOT}/packaging/nfpm/scripts/preremove.sh"

  if [[ ! -f "${preremove}" ]]; then
    test_fail "verify_preremove_exists" "preremove.sh not found"
    return 1
  fi
  test_pass "verify_preremove_exists"

  # Check for systemctl stop command
  if ! grep -q 'systemctl stop ah-fs-snapshots-daemon' "${preremove}"; then
    test_fail "verify_service_stopped_on_remove" "systemctl stop ah-fs-snapshots-daemon not found in preremove.sh"
    return 1
  fi
  test_pass "verify_service_stopped_on_remove"

  # Check for systemctl disable command
  if ! grep -q 'systemctl disable ah-fs-snapshots-daemon' "${preremove}"; then
    test_fail "verify_service_disabled_on_remove" "systemctl disable ah-fs-snapshots-daemon not found in preremove.sh"
    return 1
  fi
  test_pass "verify_service_disabled_on_remove"

  # Check for systemd availability check (defensive programming)
  if ! grep -q 'command -v systemctl' "${preremove}"; then
    test_fail "verify_preremove_checks_systemctl" "preremove.sh doesn't check for systemctl availability"
    return 1
  fi
  test_pass "verify_preremove_checks_systemctl"

  return 0
}

# Test .deb package dependencies and systemd service
verify_deb_package() {
  local deb_path="$1"

  if [[ ! -f "${deb_path}" ]]; then
    error "DEB file not found: ${deb_path}"
    return 1
  fi

  info "Validating .deb package: ${deb_path}"

  # Extract control file info using dpkg-deb
  if ! command -v dpkg-deb >/dev/null 2>&1; then
    test_skip "verify_deb_dependencies" "dpkg-deb not available"
    return 0
  fi

  # Get package info
  local control_info
  control_info=$(dpkg-deb --info "${deb_path}" 2>/dev/null)

  # Check for tmux hard dependency
  if echo "${control_info}" | grep -q 'Depends:.*tmux'; then
    test_pass "verify_tmux_hard_dependency_deb"
  else
    test_fail "verify_tmux_hard_dependency_deb" "tmux not found in Depends"
  fi

  # Check for zellij soft dependency
  if echo "${control_info}" | grep -q 'Recommends:.*zellij'; then
    test_pass "verify_zellij_soft_dependency_deb"
  else
    test_fail "verify_zellij_soft_dependency_deb" "zellij not found in Recommends"
  fi

  # Check that the systemd service file is in the package contents
  local contents
  contents=$(dpkg-deb --contents "${deb_path}" 2>/dev/null)
  if echo "${contents}" | grep -q 'ah-fs-snapshots-daemon.service'; then
    test_pass "verify_systemd_unit_installed_deb"
  else
    test_fail "verify_systemd_unit_installed_deb" "ah-fs-snapshots-daemon.service not in package contents"
  fi

  # Check the service file is in the correct location
  if echo "${contents}" | grep -q '/usr/lib/systemd/system/ah-fs-snapshots-daemon.service'; then
    test_pass "verify_systemd_unit_path_deb"
  else
    test_fail "verify_systemd_unit_path_deb" "Service file not at /usr/lib/systemd/system/"
  fi

  return 0
}

# Test .rpm package dependencies and systemd service
verify_rpm_package() {
  local rpm_path="$1"

  if [[ ! -f "${rpm_path}" ]]; then
    error "RPM file not found: ${rpm_path}"
    return 1
  fi

  info "Validating .rpm package: ${rpm_path}"

  # Check if rpm command is available
  if ! command -v rpm >/dev/null 2>&1; then
    test_skip "verify_rpm_dependencies" "rpm command not available"
    return 0
  fi

  # Get package requires
  local requires
  requires=$(rpm -qp --requires "${rpm_path}" 2>/dev/null || true)

  # Check for tmux hard dependency
  if echo "${requires}" | grep -q 'tmux'; then
    test_pass "verify_tmux_hard_dependency_rpm"
  else
    test_fail "verify_tmux_hard_dependency_rpm" "tmux not found in Requires"
  fi

  # Get package recommends (RPM 4.12+)
  local recommends
  recommends=$(rpm -qp --recommends "${rpm_path}" 2>/dev/null || true)

  # Check for zellij soft dependency
  if echo "${recommends}" | grep -q 'zellij'; then
    test_pass "verify_zellij_soft_dependency_rpm"
  else
    # Some older rpm versions don't support --recommends
    if [[ -z "${recommends}" ]]; then
      test_skip "verify_zellij_soft_dependency_rpm" "rpm --recommends not supported"
    else
      test_fail "verify_zellij_soft_dependency_rpm" "zellij not found in Recommends"
    fi
  fi

  # Check that the systemd service file is in the package contents
  local contents
  contents=$(rpm -qpl "${rpm_path}" 2>/dev/null || true)
  if echo "${contents}" | grep -q 'ah-fs-snapshots-daemon.service'; then
    test_pass "verify_systemd_unit_installed_rpm"
  else
    test_fail "verify_systemd_unit_installed_rpm" "ah-fs-snapshots-daemon.service not in package contents"
  fi

  # Check the service file is in the correct location
  if echo "${contents}" | grep -q '/usr/lib/systemd/system/ah-fs-snapshots-daemon.service'; then
    test_pass "verify_systemd_unit_path_rpm"
  else
    test_fail "verify_systemd_unit_path_rpm" "Service file not at /usr/lib/systemd/system/"
  fi

  return 0
}

# Test Arch Linux package dependencies and systemd service
verify_arch_package() {
  local pkg_path="$1"

  if [[ ! -f "${pkg_path}" ]]; then
    error "Arch package not found: ${pkg_path}"
    return 1
  fi

  info "Validating Arch Linux package: ${pkg_path}"

  # Extract .PKGINFO from the package (it's a tarball)
  local pkginfo
  if command -v zstd >/dev/null 2>&1; then
    pkginfo=$(zstd -dc "${pkg_path}" 2>/dev/null | tar -xOf - .PKGINFO 2>/dev/null || true)
  elif command -v tar >/dev/null 2>&1; then
    # Try with tar auto-detection
    pkginfo=$(tar -xOf "${pkg_path}" .PKGINFO 2>/dev/null || true)
  fi

  if [[ -z "${pkginfo}" ]]; then
    test_skip "verify_arch_package" "Could not extract .PKGINFO from package"
    return 0
  fi

  # Check for tmux hard dependency (depend = tmux)
  if echo "${pkginfo}" | grep -q '^depend = tmux'; then
    test_pass "verify_tmux_hard_dependency_arch"
  else
    test_fail "verify_tmux_hard_dependency_arch" "tmux not found in depend"
  fi

  # zellij is an optional dependency on Arch (optdepend), as every soft
  # dependency is (specs/Packaging.md § System Dependencies).
  if echo "${pkginfo}" | grep -q '^optdepend = zellij'; then
    test_pass "verify_zellij_optdepends_arch"
  else
    test_fail "verify_zellij_optdepends_arch" "zellij not found in optdepend"
  fi

  # Check that the systemd service file is in the package
  local contents
  if command -v zstd >/dev/null 2>&1; then
    contents=$(zstd -dc "${pkg_path}" 2>/dev/null | tar -tf - 2>/dev/null || true)
  else
    contents=$(tar -tf "${pkg_path}" 2>/dev/null || true)
  fi

  if echo "${contents}" | grep -q 'ah-fs-snapshots-daemon.service'; then
    test_pass "verify_systemd_unit_installed_arch"
  else
    test_fail "verify_systemd_unit_installed_arch" "ah-fs-snapshots-daemon.service not in package contents"
  fi

  return 0
}

# Print test summary
print_summary() {
  echo ""
  echo "========================================="
  echo "M21 Verification Summary"
  echo "========================================="
  echo -e "Passed:  ${GREEN}${TESTS_PASSED}${NC}"
  echo -e "Failed:  ${RED}${TESTS_FAILED}${NC}"
  echo -e "Skipped: ${YELLOW}${TESTS_SKIPPED}${NC}"
  echo "========================================="

  if [[ ${TESTS_FAILED} -gt 0 ]]; then
    return 1
  fi
  return 0
}

# Main entry point
main() {
  local mode=""
  local target_path=""

  # Parse arguments
  while [[ $# -gt 0 ]]; do
    case "$1" in
    --deb)
      mode="deb"
      target_path="${2:-}"
      shift 2
      ;;
    --rpm)
      mode="rpm"
      target_path="${2:-}"
      shift 2
      ;;
    --arch)
      mode="arch"
      target_path="${2:-}"
      shift 2
      ;;
    --unit-file)
      mode="unit-file"
      shift
      ;;
    --scripts)
      mode="scripts"
      shift
      ;;
    --all-local)
      mode="all-local"
      shift
      ;;
    --help | -h)
      usage
      exit 0
      ;;
    *)
      error "Unknown option: $1"
      usage
      exit 1
      ;;
    esac
  done

  if [[ -z "${mode}" ]]; then
    error "No mode specified"
    usage
    exit 1
  fi

  case "${mode}" in
  unit-file)
    verify_systemd_unit_file
    ;;
  scripts)
    verify_postinstall_script
    verify_preremove_script
    ;;
  all-local)
    verify_systemd_unit_file
    verify_postinstall_script
    verify_preremove_script
    ;;
  deb)
    if [[ -z "${target_path}" ]]; then
      error "--deb requires a path argument"
      exit 1
    fi
    verify_deb_package "${target_path}"
    ;;
  rpm)
    if [[ -z "${target_path}" ]]; then
      error "--rpm requires a path argument"
      exit 1
    fi
    verify_rpm_package "${target_path}"
    ;;
  arch)
    if [[ -z "${target_path}" ]]; then
      error "--arch requires a path argument"
      exit 1
    fi
    verify_arch_package "${target_path}"
    ;;
  esac

  print_summary
}

main "$@"
