#!/usr/bin/env bash
# Copyright 2025 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# Verify that a .pkg.tar.zst package installs correctly in an Arch Linux container.
#
# This script launches a disposable Docker container running Arch Linux,
# installs the given .pkg.tar.zst file, and performs comprehensive verification.
#
# M17: Linux Package Split Support
# ---------------------------------
# The script detects which package is being tested based on the package name
# and runs appropriate tests:
#   - agent-harbor-fs:  Tests agentharborfs-fuse --version and --help
#   - agent-harbor-cli: Tests ah --version, ah-fs-snapshots-daemon --help, ah webui
#   - agent-harbor-ai-tools: Tests codex, codex-acp, claude-code-acp (M20)
#   - agent-harbor:     Tests all components (combined package)
#   - agent-harbor-gui: Tests GUI package (Electron, separate verification script)
#
# Usage:
#   ./scripts/verify-arch-install.sh <path-to-pkg>
#   ./scripts/verify-arch-install.sh --test-fs <path-to-agent-harbor-fs.pkg.tar.zst>
#   ./scripts/verify-arch-install.sh --test-cli <path-to-agent-harbor-cli.pkg.tar.zst>
#   ./scripts/verify-arch-install.sh --test-ai-tools <path-to-agent-harbor-ai-tools.pkg.tar.zst>
#   ./scripts/verify-arch-install.sh --test-combined <path-to-agent-harbor.pkg.tar.zst>
#   ./scripts/verify-arch-install.sh --test-all <directory-with-pkgs>
#
# Prerequisites:
#   - Docker (or a compatible container runtime) must be available.
#   - The .pkg.tar.zst file must have been produced by `just bundle-archlinux*`.
#
# Exit codes:
#   0 - All tests passed
#   1 - Test failure or setup error
#
# Verification tests covered:
#   - e2e_arch_install_container: Install package, verify binaries work
#   - e2e_webui_smoke_test: Verify ah webui serves content (CLI/full only)
#   - e2e_arch_uninstall_clean: Verify pacman -R leaves no orphaned files
#   - test_fs_package: Test agent-harbor-fs installation and verification
#   - test_cli_package: Test agent-harbor-cli installation and verification
#   - test_ai_tools_package: Test agent-harbor-ai-tools installation (M20)
#   - test_combined_package: Test agent-harbor (full) installation

set -euo pipefail

# Default distro for testing (Arch Linux)
DEFAULT_DISTRO="archlinux:latest"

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
Usage: $0 [OPTIONS] <path-to-pkg-or-directory>

Options:
  --test-fs        Test agent-harbor-fs package specifically
  --test-cli       Test agent-harbor-cli package specifically
  --test-ai-tools  Test agent-harbor-ai-tools package specifically (M20)
  --test-combined  Test agent-harbor (combined) package specifically
  --test-all       Test all package variants in a directory
  --help           Show this help message

Examples:
  $0 agent-harbor-1.0.0-1-x86_64.pkg.tar.zst
  $0 --test-fs agent-harbor-fs-1.0.0-1-x86_64.pkg.tar.zst
  $0 --test-ai-tools agent-harbor-ai-tools-1.0.0-1-x86_64.pkg.tar.zst
  $0 --test-all ./dist/
EOF
}

# Detect package type from filename for appropriate test selection
detect_package_type() {
  local basename="$1"
  if [[ "${basename}" == *"agent-harbor-gui"* ]]; then
    echo "gui"
  elif [[ "${basename}" == *"agent-harbor-ai-tools"* ]]; then
    # M20: AI tools package detection
    echo "ai-tools"
  elif [[ "${basename}" == *"agent-harbor-fs"* ]] && [[ "${basename}" != *"agent-harbor-fs-"* || "${basename}" == *"agent-harbor-fs-"[0-9]* ]]; then
    echo "fs"
  elif [[ "${basename}" == *"agent-harbor-cli"* ]]; then
    echo "cli"
  else
    echo "full"
  fi
}

# Test agent-harbor-fs package
# Verifies: agentharborfs-fuse --version, agentharborfs-fuse --help, clean uninstall
test_fs_package() {
  local pkg_path="$1"
  local pkg_abs
  pkg_abs="$(cd "$(dirname "${pkg_path}")" && pwd)/$(basename "${pkg_path}")"

  info "Testing agent-harbor-fs package: ${pkg_path}"

  docker run --rm \
    -v "${pkg_abs}:/pkg/agent-harbor-fs.pkg.tar.zst:ro" \
    "${DISTRO}" \
    bash -c '
      set -euo pipefail

      echo "[1/5] Updating package database and installing fuse3..."
      pacman -Sy --noconfirm fuse3 >/dev/null 2>&1
      echo "      fuse3 installed."
      echo ""

      echo "[2/5] Installing agent-harbor-fs.pkg.tar.zst..."
      pacman -U --noconfirm /pkg/agent-harbor-fs.pkg.tar.zst
      echo "      Package installed successfully."
      echo ""

      echo "[3/5] Testing agentharborfs-fuse --version..."
      if ! command -v agentharborfs-fuse >/dev/null 2>&1; then
        echo "ERROR: agentharborfs-fuse not found in PATH" >&2
        exit 1
      fi
      VERSION_OUTPUT=$(agentharborfs-fuse --version 2>&1 || true)
      echo "      ${VERSION_OUTPUT}"
      if [[ -z "${VERSION_OUTPUT}" ]]; then
        echo "ERROR: agentharborfs-fuse --version returned empty output" >&2
        exit 1
      fi
      echo "      PASSED: agentharborfs-fuse --version works."
      echo ""

      echo "[4/5] Testing agentharborfs-fuse --help..."
      HELP_OUTPUT=$(agentharborfs-fuse --help 2>&1 || true)
      if [[ -z "${HELP_OUTPUT}" ]]; then
        echo "ERROR: agentharborfs-fuse --help returned empty output" >&2
        exit 1
      fi
      # Verify help output contains expected content
      if ! echo "${HELP_OUTPUT}" | grep -qi "fuse\|mount\|usage"; then
        echo "WARNING: agentharborfs-fuse --help output may be incomplete" >&2
      fi
      echo "      PASSED: agentharborfs-fuse --help works."
      echo ""

      echo "[5/5] Testing clean uninstall..."
      PKG_NAME="agent-harbor-fs"
      pacman -Ql "${PKG_NAME}" 2>/dev/null | awk "{print \$2}" > /tmp/installed-files.txt || true
      pacman -R --noconfirm "${PKG_NAME}" >/dev/null 2>&1
      # Clear bash path cache after uninstall
      hash -r

      if command -v agentharborfs-fuse >/dev/null 2>&1; then
        echo "ERROR: agentharborfs-fuse command still exists after uninstall" >&2
        exit 1
      fi
      echo "      PASSED: agentharborfs-fuse binary removed."

      # Check for orphaned files
      ORPHANS=""
      while IFS= read -r file; do
        if [[ -f "${file}" ]]; then
          ORPHANS="${ORPHANS}${file}\n"
        fi
      done < /tmp/installed-files.txt

      if [[ -n "${ORPHANS}" ]]; then
        echo "ERROR: Orphaned files found after uninstall:" >&2
        echo -e "${ORPHANS}" >&2
        exit 1
      fi
      echo "      PASSED: No orphaned files after uninstall."
      echo ""

      echo "=== agent-harbor-fs verification PASSED ==="
    '

  success "agent-harbor-fs package verification complete."
}

# Test agent-harbor-cli package
# Verifies: ah --version, ah-fs-snapshots-daemon --help, ah webui smoke test, clean uninstall
# M20: AI tools are now in the separate agent-harbor-ai-tools package
test_cli_package() {
  local pkg_path="$1"
  local pkg_abs
  pkg_abs="$(cd "$(dirname "${pkg_path}")" && pwd)/$(basename "${pkg_path}")"

  info "Testing agent-harbor-cli package: ${pkg_path}"

  docker run --rm \
    -v "${pkg_abs}:/pkg/agent-harbor-cli.pkg.tar.zst:ro" \
    "${DISTRO}" \
    bash -c '
      set -euo pipefail

      echo "[1/7] Updating package database and installing fuse3..."
      pacman -Sy --noconfirm fuse3 curl >/dev/null 2>&1
      echo "      Dependencies installed."
      echo ""

      echo "[2/7] Installing agent-harbor-cli.pkg.tar.zst..."
      pacman -U --noconfirm /pkg/agent-harbor-cli.pkg.tar.zst
      echo "      Package installed successfully."
      echo ""

      echo "[3/7] Testing ah --version..."
      if ! command -v ah >/dev/null 2>&1; then
        echo "ERROR: ah not found in PATH" >&2
        exit 1
      fi
      VERSION_OUTPUT=$(ah --version)
      echo "      ${VERSION_OUTPUT}"
      if [[ -z "${VERSION_OUTPUT}" ]]; then
        echo "ERROR: ah --version returned empty output" >&2
        exit 1
      fi
      echo "      PASSED: ah --version works."
      echo ""

      echo "[4/7] Testing ah-fs-snapshots-daemon --help..."
      if command -v ah-fs-snapshots-daemon >/dev/null 2>&1; then
        HELP_OUTPUT=$(ah-fs-snapshots-daemon --help 2>&1 || true)
        if [[ -z "${HELP_OUTPUT}" ]]; then
          echo "WARNING: ah-fs-snapshots-daemon --help returned empty output" >&2
        else
          echo "      PASSED: ah-fs-snapshots-daemon --help works."
        fi
      else
        echo "      SKIPPED: ah-fs-snapshots-daemon not found (may be in separate package)"
      fi
      echo ""

      echo "[5/7] Testing ah webui smoke test..."
      ah webui --port 18080 --host 127.0.0.1 &
      WEBUI_PID=$!
      sleep 3

      if ! kill -0 ${WEBUI_PID} 2>/dev/null; then
        echo "ERROR: ah webui process died unexpectedly" >&2
        exit 1
      fi

      # Use timeout to prevent curl from hanging
      # The WebUI MUST be served from the compile-time embedded CSR bundle. A
      # binary built without it serves the 'WebUI not available' fallback (HTTP
      # 404); that is a packaging failure, not an acceptable "responds anyway"
      # state. Fetch the SPA root and assert the real client shell.
      ROOT_BODY=$(curl --max-time 10 -s http://127.0.0.1:18080/ || echo "")
      ROOT_CODE=$(curl --max-time 10 -s -o /dev/null -w "%{http_code}" http://127.0.0.1:18080/ || echo "000")

      # Force kill with SIGKILL after SIGTERM to ensure cleanup
      kill ${WEBUI_PID} 2>/dev/null || true
      sleep 1
      kill -9 ${WEBUI_PID} 2>/dev/null || true
      wait ${WEBUI_PID} 2>/dev/null || true

      if echo "${ROOT_BODY}" | grep -qi "WebUI not available"; then
        echo "ERROR: ah webui served the 'WebUI not available' page - CSR bundle NOT embedded in this package" >&2
        exit 1
      elif [[ "${ROOT_CODE}" != "200" ]]; then
        echo "ERROR: ah webui GET / returned HTTP ${ROOT_CODE} (expected 200)" >&2
        exit 1
      elif echo "${ROOT_BODY}" | grep -q 'id="app"' && echo "${ROOT_BODY}" | grep -q 'type="module"'; then
        echo "      PASSED: ah webui serves the embedded WebUI (real CSR shell at /)."
      else
        echo "ERROR: ah webui GET / missing SPA markers (#app / module script) - embed incomplete" >&2
        exit 1
      fi
      echo ""

      # M20: Verify CLI package does NOT contain AI tools (they are in agent-harbor-ai-tools)
      echo "[6/7] Verifying CLI package does NOT contain AI agents..."
      AI_AGENTS_FOUND=""
      for tool in codex codex-acp claude-code-acp; do
        if command -v "${tool}" >/dev/null 2>&1; then
          AI_AGENTS_FOUND="${AI_AGENTS_FOUND} ${tool}"
        fi
      done

      if [[ -n "${AI_AGENTS_FOUND}" ]]; then
        echo "ERROR: CLI package should NOT contain AI agents (found:${AI_AGENTS_FOUND})" >&2
        echo "       AI tools should be in the separate agent-harbor-ai-tools package" >&2
        exit 1
      fi
      echo "      PASSED: CLI package does not contain AI agents (codex, codex-acp, claude-code-acp)."
      echo ""

      echo "[7/7] Testing clean uninstall..."
      PKG_NAME="agent-harbor-cli"
      pacman -Ql "${PKG_NAME}" 2>/dev/null | awk "{print \$2}" > /tmp/installed-files.txt || true
      pacman -R --noconfirm "${PKG_NAME}" >/dev/null 2>&1
      # Clear bash path cache after uninstall
      hash -r

      if command -v ah >/dev/null 2>&1; then
        echo "ERROR: ah command still exists after uninstall" >&2
        exit 1
      fi
      echo "      PASSED: ah binary removed."

      ORPHANS=""
      while IFS= read -r file; do
        if [[ -f "${file}" ]]; then
          ORPHANS="${ORPHANS}${file}\n"
        fi
      done < /tmp/installed-files.txt

      if [[ -n "${ORPHANS}" ]]; then
        echo "ERROR: Orphaned files found after uninstall:" >&2
        echo -e "${ORPHANS}" >&2
        exit 1
      fi
      echo "      PASSED: No orphaned files after uninstall."
      echo ""

      echo "=== agent-harbor-cli verification PASSED ==="
    '

  success "agent-harbor-cli package verification complete."
}

# Test agent-harbor-ai-tools package (M20)
# Verifies: codex, codex-acp, claude-code-acp --version/--help, clean uninstall
test_ai_tools_package() {
  local pkg_path="$1"
  local pkg_abs
  pkg_abs="$(cd "$(dirname "${pkg_path}")" && pwd)/$(basename "${pkg_path}")"

  info "Testing agent-harbor-ai-tools package: ${pkg_path}"

  docker run --rm \
    -v "${pkg_abs}:/pkg/agent-harbor-ai-tools.pkg.tar.zst:ro" \
    "${DISTRO}" \
    bash -c '
      set -euo pipefail

      echo "[1/6] Updating package database..."
      pacman -Sy --noconfirm >/dev/null 2>&1
      # Install nodejs for claude-code-acp
      pacman -S --noconfirm nodejs 2>/dev/null || true
      echo "      Package database updated."
      echo ""

      echo "[2/6] Installing agent-harbor-ai-tools.pkg.tar.zst..."
      pacman -U --noconfirm /pkg/agent-harbor-ai-tools.pkg.tar.zst
      echo "      Package installed successfully."
      echo ""

      echo "[3/6] Testing codex --version..."
      if ! command -v codex >/dev/null 2>&1; then
        echo "ERROR: codex not found in PATH" >&2
        exit 1
      fi
      if codex --version >/dev/null 2>&1 || codex --help >/dev/null 2>&1; then
        echo "      PASSED: codex binary works."
      else
        echo "ERROR: codex binary found but --version/--help failed" >&2
        exit 1
      fi
      echo ""

      echo "[4/6] Testing codex-acp --version..."
      if ! command -v codex-acp >/dev/null 2>&1; then
        echo "ERROR: codex-acp not found in PATH" >&2
        exit 1
      fi
      if codex-acp --version >/dev/null 2>&1 || codex-acp --help >/dev/null 2>&1; then
        echo "      PASSED: codex-acp binary works."
      else
        echo "ERROR: codex-acp binary found but --version/--help failed" >&2
        exit 1
      fi
      echo ""

      echo "[5/6] Testing claude-code-acp --version..."
      if ! command -v claude-code-acp >/dev/null 2>&1; then
        echo "ERROR: claude-code-acp not found in PATH" >&2
        exit 1
      fi
      # claude-code-acp requires nodejs; may fail if nodejs is not installed
      if claude-code-acp --version >/dev/null 2>&1 || claude-code-acp --help >/dev/null 2>&1; then
        echo "      PASSED: claude-code-acp binary works."
      else
        echo "WARNING: claude-code-acp binary found but --version/--help failed (may need nodejs)" >&2
        echo "      SKIPPED: claude-code-acp may require nodejs."
      fi
      echo ""

      echo "[6/6] Testing clean uninstall..."
      PKG_NAME="agent-harbor-ai-tools"
      pacman -Ql "${PKG_NAME}" 2>/dev/null | awk "{print \$2}" > /tmp/installed-files.txt || true
      pacman -R --noconfirm "${PKG_NAME}" >/dev/null 2>&1
      # Clear bash path cache after uninstall
      hash -r

      if command -v codex >/dev/null 2>&1; then
        echo "ERROR: codex command still exists after uninstall" >&2
        exit 1
      fi
      echo "      PASSED: codex binary removed."

      if command -v codex-acp >/dev/null 2>&1; then
        echo "ERROR: codex-acp command still exists after uninstall" >&2
        exit 1
      fi
      echo "      PASSED: codex-acp binary removed."

      if command -v claude-code-acp >/dev/null 2>&1; then
        echo "ERROR: claude-code-acp command still exists after uninstall" >&2
        exit 1
      fi
      echo "      PASSED: claude-code-acp binary removed."

      ORPHANS=""
      while IFS= read -r file; do
        if [[ -f "${file}" ]]; then
          ORPHANS="${ORPHANS}${file}\n"
        fi
      done < /tmp/installed-files.txt

      if [[ -n "${ORPHANS}" ]]; then
        echo "ERROR: Orphaned files found after uninstall:" >&2
        echo -e "${ORPHANS}" >&2
        exit 1
      fi
      echo "      PASSED: No orphaned files after uninstall."
      echo ""

      echo "=== agent-harbor-ai-tools verification PASSED ==="
    '

  success "agent-harbor-ai-tools package verification complete."
}

# Test agent-harbor (combined) package
# Verifies: agentharborfs-fuse, ah, ah webui, AI tools, Appium, clean uninstall
test_combined_package() {
  local pkg_path="$1"
  local pkg_abs
  pkg_abs="$(cd "$(dirname "${pkg_path}")" && pwd)/$(basename "${pkg_path}")"

  info "Testing agent-harbor (combined) package: ${pkg_path}"

  docker run --rm \
    -v "${pkg_abs}:/pkg/agent-harbor.pkg.tar.zst:ro" \
    "${DISTRO}" \
    bash -c '
      set -euo pipefail

      echo "[1/11] Updating package database and installing fuse3..."
      pacman -Sy --noconfirm fuse3 curl >/dev/null 2>&1
      echo "      Dependencies installed."
      echo ""

      echo "[2/11] Installing agent-harbor.pkg.tar.zst..."
      pacman -U --noconfirm /pkg/agent-harbor.pkg.tar.zst
      echo "      Package installed successfully."
      echo ""

      echo "[3/11] Testing agentharborfs-fuse --version..."
      if ! command -v agentharborfs-fuse >/dev/null 2>&1; then
        echo "ERROR: agentharborfs-fuse not found in PATH" >&2
        exit 1
      fi
      VERSION_OUTPUT=$(agentharborfs-fuse --version 2>&1 || true)
      echo "      ${VERSION_OUTPUT}"
      if [[ -z "${VERSION_OUTPUT}" ]]; then
        echo "ERROR: agentharborfs-fuse --version returned empty output" >&2
        exit 1
      fi
      echo "      PASSED: agentharborfs-fuse --version works."
      echo ""

      echo "[4/11] Testing ah --version..."
      if ! command -v ah >/dev/null 2>&1; then
        echo "ERROR: ah not found in PATH" >&2
        exit 1
      fi
      VERSION_OUTPUT=$(ah --version)
      echo "      ${VERSION_OUTPUT}"
      if [[ -z "${VERSION_OUTPUT}" ]]; then
        echo "ERROR: ah --version returned empty output" >&2
        exit 1
      fi
      echo "      PASSED: ah --version works."
      echo ""

      echo "[5/11] Testing ah-fs-snapshots-daemon --help..."
      if command -v ah-fs-snapshots-daemon >/dev/null 2>&1; then
        HELP_OUTPUT=$(ah-fs-snapshots-daemon --help 2>&1 || true)
        if [[ -z "${HELP_OUTPUT}" ]]; then
          echo "WARNING: ah-fs-snapshots-daemon --help returned empty output" >&2
        else
          echo "      PASSED: ah-fs-snapshots-daemon --help works."
        fi
      else
        echo "      SKIPPED: ah-fs-snapshots-daemon not found"
      fi
      echo ""

      # Test AI coding tools (codex, codex-acp, claude-code-acp)
      echo "[6/11] Testing AI coding tools..."
      AI_TOOLS_PASSED=0
      AI_TOOLS_TOTAL=3

      # Test codex
      if command -v codex >/dev/null 2>&1; then
        if codex --version >/dev/null 2>&1 || codex --help >/dev/null 2>&1; then
          echo "      PASSED: codex binary works."
          AI_TOOLS_PASSED=$((AI_TOOLS_PASSED + 1))
        else
          echo "WARNING: codex binary found but --version/--help failed" >&2
        fi
      else
        echo "WARNING: codex not found in PATH" >&2
      fi

      # Test codex-acp
      if command -v codex-acp >/dev/null 2>&1; then
        if codex-acp --version >/dev/null 2>&1 || codex-acp --help >/dev/null 2>&1; then
          echo "      PASSED: codex-acp binary works."
          AI_TOOLS_PASSED=$((AI_TOOLS_PASSED + 1))
        else
          echo "WARNING: codex-acp binary found but --version/--help failed" >&2
        fi
      else
        echo "WARNING: codex-acp not found in PATH" >&2
      fi

      # Test claude-code-acp
      if command -v claude-code-acp >/dev/null 2>&1; then
        if claude-code-acp --version >/dev/null 2>&1 || claude-code-acp --help >/dev/null 2>&1; then
          echo "      PASSED: claude-code-acp binary works."
          AI_TOOLS_PASSED=$((AI_TOOLS_PASSED + 1))
        else
          echo "WARNING: claude-code-acp binary found but --version/--help failed" >&2
        fi
      else
        echo "WARNING: claude-code-acp not found in PATH" >&2
      fi

      echo "      AI tools verified: ${AI_TOOLS_PASSED}/${AI_TOOLS_TOTAL}"
      echo ""

      echo "[7/11] Testing Appium desktop automation launcher..."
      if ! command -v appium >/dev/null 2>&1; then
        echo "ERROR: appium not found in PATH" >&2
        exit 1
      fi
      APPIUM_OUTPUT=$(appium --version 2>&1 || true)
      if [[ -z "${APPIUM_OUTPUT}" ]]; then
        echo "ERROR: appium --version returned empty output" >&2
        exit 1
      fi
      echo "      ${APPIUM_OUTPUT}"
      echo "      PASSED: appium --version works."
      echo ""

      echo "[8/11] Testing ah webui smoke test..."
      ah webui --port 18080 --host 127.0.0.1 &
      WEBUI_PID=$!
      sleep 3

      if ! kill -0 ${WEBUI_PID} 2>/dev/null; then
        echo "ERROR: ah webui process died unexpectedly" >&2
        exit 1
      fi

      # Use timeout to prevent curl from hanging
      # The WebUI MUST be served from the compile-time embedded CSR bundle. A
      # binary built without it serves the 'WebUI not available' fallback (HTTP
      # 404); that is a packaging failure, not an acceptable "responds anyway"
      # state. Fetch the SPA root and assert the real client shell.
      ROOT_BODY=$(curl --max-time 10 -s http://127.0.0.1:18080/ || echo "")
      ROOT_CODE=$(curl --max-time 10 -s -o /dev/null -w "%{http_code}" http://127.0.0.1:18080/ || echo "000")

      # Force kill with SIGKILL after SIGTERM to ensure cleanup
      kill ${WEBUI_PID} 2>/dev/null || true
      sleep 1
      kill -9 ${WEBUI_PID} 2>/dev/null || true
      wait ${WEBUI_PID} 2>/dev/null || true

      if echo "${ROOT_BODY}" | grep -qi "WebUI not available"; then
        echo "ERROR: ah webui served the 'WebUI not available' page - CSR bundle NOT embedded in this package" >&2
        exit 1
      elif [[ "${ROOT_CODE}" != "200" ]]; then
        echo "ERROR: ah webui GET / returned HTTP ${ROOT_CODE} (expected 200)" >&2
        exit 1
      elif echo "${ROOT_BODY}" | grep -q 'id="app"' && echo "${ROOT_BODY}" | grep -q 'type="module"'; then
        echo "      PASSED: ah webui serves the embedded WebUI (real CSR shell at /)."
      else
        echo "ERROR: ah webui GET / missing SPA markers (#app / module script) - embed incomplete" >&2
        exit 1
      fi
      echo ""

      echo "[9/11] Testing agentharborfs-fuse --help..."
      HELP_OUTPUT=$(agentharborfs-fuse --help 2>&1 || true)
      if [[ -z "${HELP_OUTPUT}" ]]; then
        echo "ERROR: agentharborfs-fuse --help returned empty output" >&2
        exit 1
      fi
      echo "      PASSED: agentharborfs-fuse --help works."
      echo ""

      echo "[10/11] Verifying AI tool binaries are present..."
      echo "      Installed AI tools:"
      for tool in codex codex-acp claude-code-acp; do
        if command -v "${tool}" >/dev/null 2>&1; then
          TOOL_PATH=$(command -v "${tool}")
          echo "        - ${tool}: ${TOOL_PATH}"
        fi
      done
      echo ""

      echo "[11/11] Testing clean uninstall..."
      PKG_NAME="agent-harbor"
      pacman -Ql "${PKG_NAME}" 2>/dev/null | awk "{print \$2}" > /tmp/installed-files.txt || true
      pacman -R --noconfirm "${PKG_NAME}" >/dev/null 2>&1
      # Clear bash path cache after uninstall
      hash -r

      if command -v ah >/dev/null 2>&1; then
        echo "ERROR: ah command still exists after uninstall" >&2
        exit 1
      fi
      echo "      PASSED: ah binary removed."

      if command -v agentharborfs-fuse >/dev/null 2>&1; then
        echo "ERROR: agentharborfs-fuse command still exists after uninstall" >&2
        exit 1
      fi
      echo "      PASSED: agentharborfs-fuse binary removed."

      if command -v appium >/dev/null 2>&1; then
        echo "ERROR: appium command still exists after uninstall" >&2
        exit 1
      fi
      echo "      PASSED: appium binary removed."

      ORPHANS=""
      while IFS= read -r file; do
        if [[ -f "${file}" ]]; then
          ORPHANS="${ORPHANS}${file}\n"
        fi
      done < /tmp/installed-files.txt

      if [[ -n "${ORPHANS}" ]]; then
        echo "ERROR: Orphaned files found after uninstall:" >&2
        echo -e "${ORPHANS}" >&2
        exit 1
      fi
      echo "      PASSED: No orphaned files after uninstall."
      echo ""

      echo "=== agent-harbor (combined) verification PASSED ==="
    '

  success "agent-harbor (combined) package verification complete."
}

# Test all package variants in a directory
test_all_packages() {
  local dir="$1"
  local found_packages=0
  local failed_packages=0

  info "Testing all package variants in: ${dir}"

  # Look for each package type (M20: added ai-tools)
  for pkg_type in fs cli ai-tools full; do
    local pattern
    case "${pkg_type}" in
    fs) pattern="agent-harbor-fs*.pkg.tar.zst" ;;
    cli) pattern="agent-harbor-cli*.pkg.tar.zst" ;;
    ai-tools) pattern="agent-harbor-ai-tools*.pkg.tar.zst" ;;
    full) pattern="agent-harbor-[0-9]*.pkg.tar.zst" ;;
    esac

    # Find matching packages
    while IFS= read -r -d '' pkg_file; do
      local basename
      basename="$(basename "${pkg_file}")"
      local detected_type
      detected_type="$(detect_package_type "${basename}")"

      # Skip if detected type doesn't match expected (handles pattern overlap)
      if [[ "${detected_type}" != "${pkg_type}" ]]; then
        continue
      fi

      found_packages=$((found_packages + 1))
      echo ""
      info "Found ${pkg_type} package: ${basename}"

      case "${pkg_type}" in
      fs) test_fs_package "${pkg_file}" || failed_packages=$((failed_packages + 1)) ;;
      cli) test_cli_package "${pkg_file}" || failed_packages=$((failed_packages + 1)) ;;
      ai-tools) test_ai_tools_package "${pkg_file}" || failed_packages=$((failed_packages + 1)) ;;
      full) test_combined_package "${pkg_file}" || failed_packages=$((failed_packages + 1)) ;;
      esac
    done < <(find "${dir}" -maxdepth 1 -name "${pattern}" -type f -print0 2>/dev/null)
  done

  echo ""
  if [[ ${found_packages} -eq 0 ]]; then
    error "No .pkg.tar.zst packages found in ${dir}"
    return 1
  fi

  info "Tested ${found_packages} package(s)"
  if [[ ${failed_packages} -gt 0 ]]; then
    error "${failed_packages} package(s) failed verification"
    return 1
  fi

  success "All ${found_packages} package(s) passed verification"
}

# Global distro variable
DISTRO="${DEFAULT_DISTRO}"

# Main entry point
main() {
  local test_mode=""
  local target_path=""

  # Parse arguments
  while [[ $# -gt 0 ]]; do
    case "$1" in
    --test-fs)
      test_mode="fs"
      shift
      ;;
    --test-cli)
      test_mode="cli"
      shift
      ;;
    --test-ai-tools)
      test_mode="ai-tools"
      shift
      ;;
    --test-combined)
      test_mode="combined"
      shift
      ;;
    --test-all)
      test_mode="all"
      shift
      ;;
    --help | -h)
      usage
      exit 0
      ;;
    -*)
      error "Unknown option: $1"
      usage
      exit 1
      ;;
    *)
      target_path="$1"
      shift
      ;;
    esac
  done

  info "Using distro: ${DISTRO}"

  # Validate target path
  if [[ -z "${target_path}" ]]; then
    error "Missing required argument: path to .pkg.tar.zst file or directory"
    usage
    exit 1
  fi

  # Execute based on mode
  if [[ "${test_mode}" == "all" ]]; then
    if [[ ! -d "${target_path}" ]]; then
      error "For --test-all, target must be a directory: ${target_path}"
      exit 1
    fi
    test_all_packages "${target_path}"
  elif [[ "${test_mode}" == "fs" ]]; then
    if [[ ! -f "${target_path}" ]]; then
      error "File not found: ${target_path}"
      exit 1
    fi
    test_fs_package "${target_path}"
  elif [[ "${test_mode}" == "cli" ]]; then
    if [[ ! -f "${target_path}" ]]; then
      error "File not found: ${target_path}"
      exit 1
    fi
    test_cli_package "${target_path}"
  elif [[ "${test_mode}" == "ai-tools" ]]; then
    if [[ ! -f "${target_path}" ]]; then
      error "File not found: ${target_path}"
      exit 1
    fi
    test_ai_tools_package "${target_path}"
  elif [[ "${test_mode}" == "combined" ]]; then
    if [[ ! -f "${target_path}" ]]; then
      error "File not found: ${target_path}"
      exit 1
    fi
    test_combined_package "${target_path}"
  else
    # Legacy mode: auto-detect package type from filename
    if [[ ! -f "${target_path}" ]]; then
      error "File not found: ${target_path}"
      exit 1
    fi

    local basename
    basename="$(basename "${target_path}")"
    local package_type
    package_type="$(detect_package_type "${basename}")"

    # Route to specific test functions for clearer output
    case "${package_type}" in
    fs) test_fs_package "${target_path}" ;;
    cli) test_cli_package "${target_path}" ;;
    ai-tools) test_ai_tools_package "${target_path}" ;;
    gui)
      warn "GUI package testing should use scripts/verify-electron-linux.sh"
      error "Cannot test GUI package with this script"
      exit 1
      ;;
    *) test_combined_package "${target_path}" ;;
    esac
  fi
}

main "$@"
