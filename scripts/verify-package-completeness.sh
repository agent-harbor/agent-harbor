#!/usr/bin/env bash
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# M3: Verify package completeness for Agent Harbor distribution artifacts.
#
# Checks that a built package (or directory) contains all expected components:
#   - Core binaries (ah, agentharborfs-fuse, agentharborfs-daemon, ah-fs-snapshots-daemon)
#   - ah-lib standard library (review agents, skills, agent prompts, workflows)
#   - Hard dependency declarations (for .deb/.rpm)
#
# Supported targets:
#   - Directory (Nix output, extracted package, portable tarball)
#   - .deb package file
#   - .rpm package file
#   - .tar.gz tarball
#   - Docker image (by name/tag)
#
# Usage:
#   ./scripts/verify-package-completeness.sh <target>
#   ./scripts/verify-package-completeness.sh /nix/store/xxx-agent-harbor
#   ./scripts/verify-package-completeness.sh dist/agent-harbor_1.0.0_amd64.deb
#   ./scripts/verify-package-completeness.sh agent-harbor-portable-1.0.0-x86_64-linux.tar.gz
#   ./scripts/verify-package-completeness.sh --docker ghcr.io/agent-harbor/agent-harbor:latest

set -euo pipefail

# Color helpers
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

pass() { echo -e "  ${GREEN}[PASS]${NC} $*"; }
fail() {
  echo -e "  ${RED}[FAIL]${NC} $*"
  FAILURES=$((FAILURES + 1))
}
warn() { echo -e "  ${YELLOW}[WARN]${NC} $*"; }
info() { echo -e "${BLUE}[INFO]${NC} $*"; }

FAILURES=0
CHECK_DOCKER=false
TARGET=""

# Parse arguments
while [[ $# -gt 0 ]]; do
  case "$1" in
  --docker)
    CHECK_DOCKER=true
    TARGET="${2:-}"
    shift 2
    ;;
  -h | --help)
    echo "Usage: $0 [--docker] <target>"
    echo ""
    echo "Targets:"
    echo "  <directory>     Nix output or extracted package directory"
    echo "  <file.deb>      Debian package"
    echo "  <file.rpm>      RPM package"
    echo "  <file.tar.gz>   Portable tarball"
    echo "  --docker <img>  Docker image name"
    exit 0
    ;;
  *)
    TARGET="$1"
    shift
    ;;
  esac
done

if [[ -z "${TARGET}" ]]; then
  echo "Error: no target specified" >&2
  echo "Usage: $0 [--docker] <target>" >&2
  exit 1
fi

# Expected ah-lib files (relative paths within ah-lib/)
EXPECTED_AHLIB_DIRS=(
  "review-agents"
  "skills"
  "agents"
)

EXPECTED_AHLIB_FILES=(
  "README.md"
)

# Expected binaries
EXPECTED_BINARIES=(
  "ah"
)

# Optional binaries (present in full packages but not all formats)
OPTIONAL_BINARIES=(
  "agentharborfs-fuse"
  "agentharborfs-daemon"
  "ah-fs-snapshots-daemon"
  "llm-api-proxy"
  "appium"
)

# Hard dependencies expected in .deb Depends field
EXPECTED_DEB_DEPENDS=(
  "fuse3"
  "sway"
  "at-spi2-core"
  "ffmpeg"
  "grim"
  "tesseract-ocr"
  "nodejs"
)

# Soft dependencies expected in .deb Recommends field
EXPECTED_DEB_RECOMMENDS=(
  "zellij"
  "xvfb"
  "wf-recorder"
)

# ---------------------------------------------------------------------------
# Check functions
# ---------------------------------------------------------------------------

# Check if a file/dir exists in a root directory
check_path_in_dir() {
  local root="$1"
  local relpath="$2"
  local description="$3"

  if [[ -e "${root}/${relpath}" ]]; then
    pass "${description}: ${relpath}"
  else
    fail "${description}: ${relpath} not found"
  fi
}

# Verify ah-lib contents in a directory
check_ahlib_in_dir() {
  local ahlib_dir="$1"

  info "Checking ah-lib at: ${ahlib_dir}"

  if [[ ! -d "${ahlib_dir}" ]]; then
    fail "ah-lib directory not found: ${ahlib_dir}"
    return
  fi

  pass "ah-lib directory exists"

  for dir in "${EXPECTED_AHLIB_DIRS[@]}"; do
    if [[ -d "${ahlib_dir}/${dir}" ]]; then
      local count
      count=$(find "${ahlib_dir}/${dir}" -type f | wc -l)
      if [[ "${count}" -gt 0 ]]; then
        pass "ah-lib/${dir}/ contains ${count} files"
      else
        fail "ah-lib/${dir}/ exists but is empty"
      fi
    else
      fail "ah-lib/${dir}/ not found"
    fi
  done

  for file in "${EXPECTED_AHLIB_FILES[@]}"; do
    check_path_in_dir "${ahlib_dir}" "${file}" "ah-lib file"
  done
}

# Verify binaries in a directory
check_binaries_in_dir() {
  local root="$1"

  info "Checking binaries..."

  # Find bin directory (could be bin/, usr/bin/, or just the root)
  local bin_dir=""
  for candidate in "${root}/bin" "${root}/usr/bin"; do
    if [[ -d "${candidate}" ]]; then
      bin_dir="${candidate}"
      break
    fi
  done

  if [[ -z "${bin_dir}" ]]; then
    fail "No bin/ directory found"
    return
  fi

  for bin in "${EXPECTED_BINARIES[@]}"; do
    if [[ -e "${bin_dir}/${bin}" ]] || [[ -L "${bin_dir}/${bin}" ]]; then
      pass "Binary: ${bin}"
    else
      fail "Binary: ${bin} not found in ${bin_dir}"
    fi
  done

  for bin in "${OPTIONAL_BINARIES[@]}"; do
    if [[ -e "${bin_dir}/${bin}" ]] || [[ -L "${bin_dir}/${bin}" ]]; then
      pass "Optional binary: ${bin}"
    else
      warn "Optional binary: ${bin} not found (may be expected)"
    fi
  done
}

# Check a directory target (Nix output or extracted package)
check_directory() {
  local dir="$1"

  info "Verifying directory: ${dir}"

  check_binaries_in_dir "${dir}"

  # Find ah-lib (could be in several locations)
  local ahlib_found=false
  for candidate in \
    "${dir}/share/agent-harbor/ah-lib" \
    "${dir}/usr/share/agent-harbor/ah-lib" \
    "${dir}/share/ah-lib" \
    "${dir}/Resources/ah-lib" \
    "${dir}/ah-lib"; do
    if [[ -d "${candidate}" ]]; then
      check_ahlib_in_dir "${candidate}"
      ahlib_found=true
      break
    fi
  done

  if [[ "${ahlib_found}" == "false" ]]; then
    fail "ah-lib directory not found in any expected location"
  fi
}

# Check a .deb package
check_deb() {
  local deb_file="$1"

  info "Verifying .deb package: ${deb_file}"

  if ! command -v dpkg-deb >/dev/null 2>&1; then
    warn "dpkg-deb not available, skipping .deb content checks"
    return
  fi

  # Check contents
  local contents
  contents=$(dpkg-deb -c "${deb_file}")

  for bin in "${EXPECTED_BINARIES[@]}"; do
    if echo "${contents}" | grep -q "/usr/bin/${bin}"; then
      pass "Binary in .deb: ${bin}"
    else
      fail "Binary in .deb: ${bin} not found"
    fi
  done

  if echo "${contents}" | grep -q "share/agent-harbor/ah-lib/"; then
    pass "ah-lib/ directory present in .deb"
  else
    fail "ah-lib/ directory not found in .deb"
  fi

  # Check review-agents subdirectory
  if echo "${contents}" | grep -q "ah-lib/review-agents/"; then
    pass "ah-lib/review-agents/ present in .deb"
  else
    fail "ah-lib/review-agents/ not found in .deb"
  fi

  # Check dependencies
  info "Checking .deb dependency declarations..."
  local control
  control=$(dpkg-deb -f "${deb_file}")

  local depends_line
  depends_line=$(echo "${control}" | grep "^Depends:" || true)

  for dep in "${EXPECTED_DEB_DEPENDS[@]}"; do
    if echo "${depends_line}" | grep -qi "${dep}"; then
      pass "Hard dep in Depends: ${dep}"
    else
      fail "Hard dep missing from Depends: ${dep}"
    fi
  done

  local recommends_line
  recommends_line=$(echo "${control}" | grep "^Recommends:" || true)

  for dep in "${EXPECTED_DEB_RECOMMENDS[@]}"; do
    if echo "${recommends_line}" | grep -qi "${dep}"; then
      pass "Soft dep in Recommends: ${dep}"
    else
      fail "Soft dep missing from Recommends: ${dep}"
    fi
  done
}

# Check a .rpm package
check_rpm() {
  local rpm_file="$1"

  info "Verifying .rpm package: ${rpm_file}"

  if ! command -v rpm >/dev/null 2>&1; then
    warn "rpm not available, skipping .rpm content checks"
    return
  fi

  local contents
  contents=$(rpm -qlp "${rpm_file}" 2>/dev/null || true)

  for bin in "${EXPECTED_BINARIES[@]}"; do
    if echo "${contents}" | grep -q "/usr/bin/${bin}"; then
      pass "Binary in .rpm: ${bin}"
    else
      fail "Binary in .rpm: ${bin} not found"
    fi
  done

  if echo "${contents}" | grep -q "share/agent-harbor/ah-lib/"; then
    pass "ah-lib/ directory present in .rpm"
  else
    fail "ah-lib/ directory not found in .rpm"
  fi
}

# Check a .tar.gz tarball
check_tarball() {
  local tarball="$1"

  info "Verifying tarball: ${tarball}"

  local contents
  contents=$(tar -tzf "${tarball}")

  # Check for binaries
  for bin in "${EXPECTED_BINARIES[@]}"; do
    if echo "${contents}" | grep -q "bin/${bin}$"; then
      pass "Binary in tarball: ${bin}"
    else
      fail "Binary in tarball: ${bin} not found"
    fi
  done

  # Check for ah-lib (portable tarballs use share/ah-lib/)
  if echo "${contents}" | grep -q "ah-lib/"; then
    pass "ah-lib/ present in tarball"

    for dir in "${EXPECTED_AHLIB_DIRS[@]}"; do
      if echo "${contents}" | grep -q "ah-lib/${dir}/"; then
        pass "ah-lib/${dir}/ present in tarball"
      else
        fail "ah-lib/${dir}/ not found in tarball"
      fi
    done
  else
    fail "ah-lib/ not found in tarball"
  fi
}

# Check a Docker image
check_docker_image() {
  local image="$1"

  info "Verifying Docker image: ${image}"

  if ! command -v docker >/dev/null 2>&1; then
    warn "docker not available, skipping Docker image checks"
    return
  fi

  # Check for binaries
  for bin in "${EXPECTED_BINARIES[@]}"; do
    if docker run --rm --entrypoint ls "${image}" "/bin/${bin}" >/dev/null 2>&1; then
      pass "Binary in Docker image: ${bin}"
    else
      fail "Binary in Docker image: ${bin} not found"
    fi
  done

  # Check for ah-lib
  if docker run --rm --entrypoint ls "${image}" /usr/share/agent-harbor/ah-lib/ >/dev/null 2>&1; then
    pass "ah-lib/ present in Docker image"
  else
    fail "ah-lib/ not found in Docker image at /usr/share/agent-harbor/ah-lib/"
  fi
}

# ---------------------------------------------------------------------------
# Main
# ---------------------------------------------------------------------------

echo ""
info "Agent Harbor Package Completeness Verification"
info "================================================"
echo ""

if [[ "${CHECK_DOCKER}" == "true" ]]; then
  check_docker_image "${TARGET}"
elif [[ -d "${TARGET}" ]]; then
  check_directory "${TARGET}"
elif [[ -f "${TARGET}" ]]; then
  case "${TARGET}" in
  *.deb)
    check_deb "${TARGET}"
    ;;
  *.rpm)
    check_rpm "${TARGET}"
    ;;
  *.tar.gz | *.tgz)
    check_tarball "${TARGET}"
    ;;
  *.pkg.tar.zst)
    # Arch Linux package - extract and check like a directory
    _temp_dir=$(mktemp -d)
    tar -xf "${TARGET}" -C "${_temp_dir}"
    check_directory "${_temp_dir}"
    rm -rf "${_temp_dir}"
    ;;
  *)
    echo "Error: unsupported file type: ${TARGET}" >&2
    exit 1
    ;;
  esac
else
  echo "Error: target not found: ${TARGET}" >&2
  exit 1
fi

echo ""
if [[ "${FAILURES}" -eq 0 ]]; then
  info "${GREEN}All checks passed!${NC}"
  exit 0
else
  info "${RED}${FAILURES} check(s) failed.${NC}"
  exit 1
fi
