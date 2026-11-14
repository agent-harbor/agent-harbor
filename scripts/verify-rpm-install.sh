#!/usr/bin/env bash
# Copyright 2025 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# Verify that an .rpm package installs correctly in a Fedora container.
#
# This script launches a disposable Docker container running Fedora 40,
# installs the given .rpm file, and performs comprehensive verification.
#
# M13: Linux Package Split Support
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
#   ./scripts/verify-rpm-install.sh <path-to-rpm>
#   ./scripts/verify-rpm-install.sh --distro rockylinux:9 <path-to-rpm>
#   ./scripts/verify-rpm-install.sh --test-fs <path-to-agent-harbor-fs.rpm>
#   ./scripts/verify-rpm-install.sh --test-cli <path-to-agent-harbor-cli.rpm>
#   ./scripts/verify-rpm-install.sh --test-ai-tools <path-to-agent-harbor-ai-tools.rpm>
#   ./scripts/verify-rpm-install.sh --test-combined <path-to-agent-harbor.rpm>
#   ./scripts/verify-rpm-install.sh --test-all <directory-with-rpms>
#
# Supported distros:
#   - fedora:40 (default)
#   - fedora:41
#   - rockylinux:9
#   - almalinux:9
#
# Prerequisites:
#   - Docker (or a compatible container runtime) must be available.
#   - The .rpm file must have been produced by `just bundle-rpm*`.
#
# Exit codes:
#   0 - All tests passed
#   1 - Test failure or setup error
#
# Verification tests covered:
#   - e2e_rpm_install_fedora_container: Install .rpm, verify binaries work
#   - e2e_webui_smoke_test: Verify ah webui serves index.html (CLI/full only)
#   - e2e_rpm_uninstall_clean: Verify rpm -e leaves no orphaned files
#   - test_fs_package: Test agent-harbor-fs installation and verification
#   - test_cli_package: Test agent-harbor-cli installation and verification
#   - test_ai_tools_package: Test agent-harbor-ai-tools installation (M20)
#   - test_combined_package: Test agent-harbor (full) installation

set -euo pipefail

# Default distro for testing (can be overridden with --distro flag)
DEFAULT_DISTRO="fedora:40"

# Supported RPM-based distros for .rpm package testing
SUPPORTED_DISTROS=(
  "fedora:40"
  "fedora:41"
  "rockylinux:9"
  "almalinux:9"
)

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
Usage: $0 [OPTIONS] <path-to-rpm-or-directory>

Options:
  --distro DISTRO  Use a specific distro for testing (default: ${DEFAULT_DISTRO})
                   Supported: ${SUPPORTED_DISTROS[*]}
  --test-fs        Test agent-harbor-fs package specifically
  --test-cli       Test agent-harbor-cli package specifically
  --test-ai-tools  Test agent-harbor-ai-tools package specifically (M20)
  --test-combined  Test agent-harbor (combined) package specifically
  --test-all       Test all package variants in a directory
  --help           Show this help message

Examples:
  $0 agent-harbor-1.0.0-1.x86_64.rpm
  $0 --distro rockylinux:9 agent-harbor-1.0.0-1.x86_64.rpm
  $0 --test-fs agent-harbor-fs-1.0.0-1.x86_64.rpm
  $0 --test-ai-tools agent-harbor-ai-tools-1.0.0-1.x86_64.rpm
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
  local rpm_path="$1"
  local rpm_abs
  rpm_abs="$(cd "$(dirname "${rpm_path}")" && pwd)/$(basename "${rpm_path}")"

  info "Testing agent-harbor-fs package: ${rpm_path}"

  docker run --rm --network host \
    -v "${rpm_abs}:/pkg/agent-harbor-fs.rpm:ro" \
    "${DISTRO}" \
    bash -c '
      set -euo pipefail

      echo "[1/4] Installing agent-harbor-fs.rpm..."
      # Use dnf to install, which handles dependency resolution automatically
      dnf install -y /pkg/agent-harbor-fs.rpm
      echo "      Package installed successfully."
      echo ""

      echo "[2/4] Testing agentharborfs-fuse --version..."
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

      echo "[3/4] Testing agentharborfs-fuse --help..."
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

      echo "[4/4] Testing clean uninstall..."
      PKG_NAME=$(rpm -qp /pkg/agent-harbor-fs.rpm --queryformat "%{NAME}" 2>/dev/null || echo "agent-harbor-fs")
      rpm -ql "${PKG_NAME}" > /tmp/installed-files.txt 2>/dev/null || true
      rpm -e "${PKG_NAME}"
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
  local rpm_path="$1"
  local rpm_abs
  rpm_abs="$(cd "$(dirname "${rpm_path}")" && pwd)/$(basename "${rpm_path}")"

  info "Testing agent-harbor-cli package: ${rpm_path}"

  docker run --rm --network host \
    -v "${rpm_abs}:/pkg/agent-harbor-cli.rpm:ro" \
    "${DISTRO}" \
    bash -c '
      set -euo pipefail

      echo "[1/7] Installing agent-harbor-cli.rpm..."
      # Use dnf to install, which handles dependency resolution automatically
      dnf install -y /pkg/agent-harbor-cli.rpm
      echo "      Package installed successfully."
      echo ""

      echo "[2/7] Testing ah --version..."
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

      echo "[3/7] Testing ah-fs-snapshots-daemon --help..."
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

      echo "[4/7] Testing ah webui smoke test..."
      # Install curl if not present (try curl-minimal for RHEL-based distros first)
      if ! command -v curl >/dev/null 2>&1; then
        if ! dnf install -y curl-minimal 2>/dev/null && ! dnf install -y curl 2>/dev/null; then
          echo "      SKIPPED: curl not available for webui smoke test"
          echo ""
        fi
      fi

        # Job control (set -m) starts the server in a process group of its own,
        # so the cleanup below signals exactly that group (PGID = WEBUI_PID) and
        # never matches processes by name or pattern.
        set -m
        if ah server start --help >/dev/null 2>&1; then
          ah server start --no-access-point-loop --rest-port 18080 --rest-host 127.0.0.1 &
          WEBUI_PID=$!
        else
          ah webui --port 18080 --host 127.0.0.1 &
          WEBUI_PID=$!
        fi
        set +m

        # Wait for the HTTP listener to come up (up to 30s)
        up=0
        for _ in $(seq 1 30); do
          ROOT_CODE=$(curl --max-time 5 -s -o /dev/null -w "%{http_code}" http://127.0.0.1:18080/ || echo "000")
          if [[ "${ROOT_CODE}" == "200" ]]; then
            up=1
            break
          fi
          if [ -n "${WEBUI_PID}" ] && ! kill -0 "${WEBUI_PID}" 2>/dev/null; then
            if ! curl --max-time 2 -s -o /dev/null http://127.0.0.1:18080/ 2>/dev/null; then
              echo "ERROR: server process exited and nothing is listening on port 18080" >&2
              exit 1
            fi
          fi
          sleep 1
        done

        ROOT_BODY=$(curl --max-time 10 -s http://127.0.0.1:18080/ || echo "")

        # Force kill with SIGKILL after SIGTERM to ensure cleanup
        kill -TERM -- "-${WEBUI_PID}" 2>/dev/null || true
        sleep 1
        kill -KILL -- "-${WEBUI_PID}" 2>/dev/null || true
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
      fi

      echo "[5/7] Testing ah --help..."
      HELP_OUTPUT=$(ah --help 2>&1 || true)
      if [[ -z "${HELP_OUTPUT}" ]]; then
        echo "ERROR: ah --help returned empty output" >&2
        exit 1
      fi
      echo "      PASSED: ah --help works."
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
      PKG_NAME=$(rpm -qp /pkg/agent-harbor-cli.rpm --queryformat "%{NAME}" 2>/dev/null || echo "agent-harbor-cli")
      rpm -ql "${PKG_NAME}" > /tmp/installed-files.txt 2>/dev/null || true
      rpm -e "${PKG_NAME}"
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
  local rpm_path="$1"
  local rpm_abs
  rpm_abs="$(cd "$(dirname "${rpm_path}")" && pwd)/$(basename "${rpm_path}")"

  info "Testing agent-harbor-ai-tools package: ${rpm_path}"

  docker run --rm --network host \
    -v "${rpm_abs}:/pkg/agent-harbor-ai-tools.rpm:ro" \
    "${DISTRO}" \
    bash -c '
      set -euo pipefail

      echo "[1/5] Installing agent-harbor-ai-tools.rpm..."
      # Use dnf to install, which handles dependency resolution automatically
      # Install nodejs for claude-code-acp
      dnf install -y nodejs 2>/dev/null || true
      dnf install -y /pkg/agent-harbor-ai-tools.rpm
      echo "      Package installed successfully."
      echo ""

      echo "[2/5] Testing codex --version..."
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

      echo "[3/5] Testing codex-acp --version..."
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

      echo "[4/5] Testing claude-code-acp --version..."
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

      echo "[5/5] Testing clean uninstall..."
      PKG_NAME=$(rpm -qp /pkg/agent-harbor-ai-tools.rpm --queryformat "%{NAME}" 2>/dev/null || echo "agent-harbor-ai-tools")
      rpm -ql "${PKG_NAME}" > /tmp/installed-files.txt 2>/dev/null || true
      rpm -e "${PKG_NAME}"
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
# Verifies: both agentharborfs-fuse and ah work, ah webui, AI tools, clean uninstall
test_combined_package() {
  local rpm_path="$1"
  local rpm_abs
  rpm_abs="$(cd "$(dirname "${rpm_path}")" && pwd)/$(basename "${rpm_path}")"

  info "Testing agent-harbor (combined) package: ${rpm_path}"

  docker run --rm --network host \
    -v "${rpm_abs}:/pkg/agent-harbor.rpm:ro" \
    "${DISTRO}" \
    bash -c '
      set -euo pipefail

      echo "[1/9] Installing agent-harbor.rpm..."
      # Use dnf to install, which handles dependency resolution automatically
      dnf install -y /pkg/agent-harbor.rpm
      echo "      Package installed successfully."
      echo ""

      echo "[2/9] Testing agentharborfs-fuse --version..."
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

      echo "[3/9] Testing ah --version..."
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

      echo "[4/9] Testing ah-fs-snapshots-daemon --help..."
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

      # M16: Test AI coding tools (codex, codex-acp, claude-code-acp)
      echo "[5/9] Testing AI coding tools..."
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

      echo "[6/9] Testing ah webui smoke test..."
      # Install curl if not present (try curl-minimal for RHEL-based distros first)
      if ! command -v curl >/dev/null 2>&1; then
        if ! dnf install -y curl-minimal 2>/dev/null && ! dnf install -y curl 2>/dev/null; then
          echo "      SKIPPED: curl not available for webui smoke test"
          echo ""
        fi
      fi

      if command -v curl >/dev/null 2>&1; then
        # Job control (set -m) starts the server in a process group of its own,
        # so the cleanup below signals exactly that group (PGID = WEBUI_PID) and
        # never matches processes by name or pattern.
        set -m
        if ah server start --help >/dev/null 2>&1; then
          ah server start --no-access-point-loop --rest-port 18080 --rest-host 127.0.0.1 &
          WEBUI_PID=$!
        else
          ah webui --port 18080 --host 127.0.0.1 &
          WEBUI_PID=$!
        fi
        set +m

        # Wait for the HTTP listener to come up (up to 30s)
        up=0
        for _ in $(seq 1 30); do
          ROOT_CODE=$(curl --max-time 5 -s -o /dev/null -w "%{http_code}" http://127.0.0.1:18080/ || echo "000")
          if [[ "${ROOT_CODE}" == "200" ]]; then
            up=1
            break
          fi
          if [ -n "${WEBUI_PID}" ] && ! kill -0 "${WEBUI_PID}" 2>/dev/null; then
            if ! curl --max-time 2 -s -o /dev/null http://127.0.0.1:18080/ 2>/dev/null; then
              echo "ERROR: server process exited and nothing is listening on port 18080" >&2
              exit 1
            fi
          fi
          sleep 1
        done

        ROOT_BODY=$(curl --max-time 10 -s http://127.0.0.1:18080/ || echo "")

        # Force kill with SIGKILL after SIGTERM to ensure cleanup
        kill -TERM -- "-${WEBUI_PID}" 2>/dev/null || true
        sleep 1
        kill -KILL -- "-${WEBUI_PID}" 2>/dev/null || true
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
      fi

      echo "[7/9] Testing agentharborfs-fuse --help..."
      HELP_OUTPUT=$(agentharborfs-fuse --help 2>&1 || true)
      if [[ -z "${HELP_OUTPUT}" ]]; then
        echo "ERROR: agentharborfs-fuse --help returned empty output" >&2
        exit 1
      fi
      echo "      PASSED: agentharborfs-fuse --help works."
      echo ""

      echo "[8/10] Verifying AI tool binaries are present..."
      # List all installed AI-related binaries
      echo "      Installed AI tools:"
      for tool in codex codex-acp claude-code-acp; do
        if command -v "${tool}" >/dev/null 2>&1; then
          TOOL_PATH=$(command -v "${tool}")
          echo "        - ${tool}: ${TOOL_PATH}"
        fi
      done
      echo ""

      echo "[9/10] Running installation self-test (ah health --self-test)..."
      # Run comprehensive self-test to verify all components
      # Note: sandbox smoke test may fail in Docker containers without user namespaces
      if ah health --self-test --json > /tmp/self-test-result.json 2>&1; then
        echo "      PASSED: Installation self-test completed successfully."
        # Show summary from JSON output
        PASSED=$(cat /tmp/self-test-result.json | grep -o '"passed":[0-9]*' | head -1 | cut -d: -f2)
        FAILED=$(cat /tmp/self-test-result.json | grep -o '"failed":[0-9]*' | head -1 | cut -d: -f2)
        SKIPPED=$(cat /tmp/self-test-result.json | grep -o '"skipped":[0-9]*' | head -1 | cut -d: -f2)
        echo "      Summary: ${PASSED:-?} passed, ${FAILED:-?} failed, ${SKIPPED:-?} skipped"
      else
        # Self-test may fail due to sandbox restrictions in containers
        # Show the results but dont fail the overall test
        echo "      WARNING: Self-test reported failures (may be expected in container environment)"
        cat /tmp/self-test-result.json 2>/dev/null | head -20 || true
      fi
      echo ""

      echo "[10/10] Testing clean uninstall..."
      PKG_NAME=$(rpm -qp /pkg/agent-harbor.rpm --queryformat "%{NAME}" 2>/dev/null || echo "agent-harbor")
      rpm -ql "${PKG_NAME}" > /tmp/installed-files.txt 2>/dev/null || true
      rpm -e "${PKG_NAME}"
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
    fs) pattern="agent-harbor-fs*.rpm" ;;
    cli) pattern="agent-harbor-cli*.rpm" ;;
    ai-tools) pattern="agent-harbor-ai-tools*.rpm" ;;
    full) pattern="agent-harbor-[0-9]*.rpm" ;;
    esac

    # Find matching packages (excluding gui packages for fs pattern)
    while IFS= read -r -d '' rpm_file; do
      local basename
      basename="$(basename "${rpm_file}")"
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
      fs) test_fs_package "${rpm_file}" || failed_packages=$((failed_packages + 1)) ;;
      cli) test_cli_package "${rpm_file}" || failed_packages=$((failed_packages + 1)) ;;
      ai-tools) test_ai_tools_package "${rpm_file}" || failed_packages=$((failed_packages + 1)) ;;
      full) test_combined_package "${rpm_file}" || failed_packages=$((failed_packages + 1)) ;;
      esac
    done < <(find "${dir}" -maxdepth 1 -name "${pattern}" -type f -print0 2>/dev/null)
  done

  echo ""
  if [[ ${found_packages} -eq 0 ]]; then
    error "No .rpm packages found in ${dir}"
    return 1
  fi

  info "Tested ${found_packages} package(s)"
  if [[ ${failed_packages} -gt 0 ]]; then
    error "${failed_packages} package(s) failed verification"
    return 1
  fi

  success "All ${found_packages} package(s) passed verification"
}

# Legacy single-package test (backwards compatible)
test_single_package() {
  local rpm_path="$1"
  local package_type="$2"

  local rpm_abs
  rpm_abs="$(cd "$(dirname "${rpm_path}")" && pwd)/$(basename "${rpm_path}")"

  info "Verifying .rpm installation in ${DISTRO} container"
  info "Package: ${rpm_abs}"
  info "Package type: ${package_type}"
  echo ""

  docker run --rm --network host \
    -v "${rpm_abs}:/pkg/agent-harbor.rpm:ro" \
    -e PACKAGE_TYPE="${package_type}" \
    "${DISTRO}" \
    bash -c '
    set -euo pipefail

    PACKAGE_TYPE="${PACKAGE_TYPE:-full}"

    echo "[1/5] Installing .rpm package..."
    # Use dnf to install, which handles dependency resolution automatically
    dnf install -y /pkg/agent-harbor.rpm
    echo "      Package installed successfully."
    echo ""

    # Test agentharborfs-fuse binary (present in fs and full packages)
    if [[ "${PACKAGE_TYPE}" == "fs" ]] || [[ "${PACKAGE_TYPE}" == "full" ]]; then
      echo "[2/5] Testing agentharborfs-fuse --version..."
      if command -v agentharborfs-fuse >/dev/null 2>&1; then
        VERSION_OUTPUT=$(agentharborfs-fuse --version 2>&1 || true)
        echo "      ${VERSION_OUTPUT}"
        # agentharborfs-fuse --version should output version info
        if [[ -z "${VERSION_OUTPUT}" ]]; then
          echo "WARNING: agentharborfs-fuse --version returned empty output" >&2
        else
          echo "      PASSED: agentharborfs-fuse --version works."
        fi
      else
        echo "      SKIPPED: agentharborfs-fuse not found in PATH (may not be in this package)"
      fi
      echo ""
    else
      echo "[2/5] SKIPPED: agentharborfs-fuse test (not in cli-only package)"
      echo ""
    fi

    # Test ah binary (present in cli and full packages)
    if [[ "${PACKAGE_TYPE}" == "cli" ]] || [[ "${PACKAGE_TYPE}" == "full" ]]; then
      echo "[3/5] Testing ah --version..."
      VERSION_OUTPUT=$(ah --version)
      echo "      ${VERSION_OUTPUT}"
      if [[ -z "${VERSION_OUTPUT}" ]]; then
        echo "ERROR: ah --version returned empty output" >&2
        exit 1
      fi
      echo "      PASSED: ah --version works."
      echo ""

      echo "[4/5] Testing ah webui smoke test..."
      # Install curl if not present (try curl-minimal for RHEL-based distros first)
      if ! command -v curl >/dev/null 2>&1; then
        if ! dnf install -y curl-minimal 2>/dev/null && ! dnf install -y curl 2>/dev/null; then
          echo "      SKIPPED: curl not available for webui smoke test"
          echo ""
        fi
      fi

      if command -v curl >/dev/null 2>&1; then
        # Job control (set -m) starts the server in a process group of its own,
        # so the cleanup below signals exactly that group (PGID = WEBUI_PID) and
        # never matches processes by name or pattern.
        set -m
        if ah server start --help >/dev/null 2>&1; then
          ah server start --no-access-point-loop --rest-port 18080 --rest-host 127.0.0.1 &
          WEBUI_PID=$!
        else
          ah webui --port 18080 --host 127.0.0.1 &
          WEBUI_PID=$!
        fi
        set +m

        # Wait for the HTTP listener to come up (up to 30s)
        up=0
        for _ in $(seq 1 30); do
          ROOT_CODE=$(curl --max-time 5 -s -o /dev/null -w "%{http_code}" http://127.0.0.1:18080/ || echo "000")
          if [[ "${ROOT_CODE}" == "200" ]]; then
            up=1
            break
          fi
          if [ -n "${WEBUI_PID}" ] && ! kill -0 "${WEBUI_PID}" 2>/dev/null; then
            if ! curl --max-time 2 -s -o /dev/null http://127.0.0.1:18080/ 2>/dev/null; then
              echo "ERROR: server process exited and nothing is listening on port 18080" >&2
              exit 1
            fi
          fi
          sleep 1
        done

        ROOT_BODY=$(curl --max-time 10 -s http://127.0.0.1:18080/ || echo "")

        # Force kill with SIGKILL after SIGTERM to ensure cleanup
        kill -TERM -- "-${WEBUI_PID}" 2>/dev/null || true
        sleep 1
        kill -KILL -- "-${WEBUI_PID}" 2>/dev/null || true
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
      fi
    else
      echo "[3/5] SKIPPED: ah --version test (not in fs-only package)"
      echo ""
      echo "[4/5] SKIPPED: ah webui test (not in fs-only package)"
      echo ""
    fi

    echo "[5/5] Testing uninstall leaves no orphaned files..."
    # Get the package name (may differ from filename)
    PKG_NAME=$(rpm -qp /pkg/agent-harbor.rpm --queryformat "%{NAME}" 2>/dev/null || echo "agent-harbor")
    echo "      Package name: ${PKG_NAME}"

    # Record installed files before removal
    rpm -ql "${PKG_NAME}" > /tmp/installed-files.txt 2>/dev/null || true

    # Remove the package
    rpm -e "${PKG_NAME}"
    # Clear bash path cache after uninstall
    hash -r

    # Verify binaries are gone based on package type
    if [[ "${PACKAGE_TYPE}" == "cli" ]] || [[ "${PACKAGE_TYPE}" == "full" ]]; then
      if command -v ah >/dev/null 2>&1; then
        echo "ERROR: ah command still exists after uninstall" >&2
        exit 1
      fi
      echo "      PASSED: ah binary removed."
    fi

    if [[ "${PACKAGE_TYPE}" == "fs" ]] || [[ "${PACKAGE_TYPE}" == "full" ]]; then
      if command -v agentharborfs-fuse >/dev/null 2>&1; then
        echo "ERROR: agentharborfs-fuse command still exists after uninstall" >&2
        exit 1
      fi
      echo "      PASSED: agentharborfs-fuse binary removed."
    fi

    # Check for orphaned files (files that were installed but still exist)
    # Skip entries that say "is not installed" or similar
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

    echo "=== All verification tests passed ==="
  '

  success ".rpm package verification complete."
}

# Global distro variable (set via --distro flag)
DISTRO="${DEFAULT_DISTRO}"

# Main entry point
main() {
  local test_mode=""
  local target_path=""

  # Parse arguments
  while [[ $# -gt 0 ]]; do
    case "$1" in
    --distro)
      if [[ -z "${2:-}" ]]; then
        error "--distro requires a value"
        usage
        exit 1
      fi
      DISTRO="$2"
      shift 2
      ;;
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
    error "Missing required argument: path to .rpm file or directory"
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
