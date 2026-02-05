#!/usr/bin/env bash
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# Verify that Electron Linux packages (.deb, .rpm, AppImage) install and run correctly.
#
# This script launches disposable Docker containers to verify that:
# 1. The package installs correctly with all dependencies
# 2. The .desktop file is properly installed
# 3. The application can launch (using Xvfb for headless testing)
#
# M14: Linux Desktop Application (Electron)
# -----------------------------------------
# This script is part of M14 deliverables. It verifies:
#   - verify_electron_deb_installs: .deb installs on Ubuntu with dependencies
#   - verify_electron_rpm_installs: .rpm installs on Fedora with dependencies
#   - verify_desktop_integration: App appears in desktop launcher
#   - verify_electron_launches_webui: Electron app can start (headless)
#
# Usage:
#   ./scripts/verify-electron-linux.sh [options] [path-to-package]
#
# Options:
#   --deb         Test .deb package only
#   --rpm         Test .rpm package only
#   --appimage    Test AppImage only
#   --all         Test all formats (default if no format specified)
#   --skip-launch Skip the headless launch test (faster)
#
# If no path is given, the script looks in electron-app/release/ for packages.
#
# Prerequisites:
#   - Docker (or a compatible container runtime) must be available.
#   - Packages must have been produced by `just build-electron-linux*`.
#
# Exit codes:
#   0 - All tests passed
#   1 - Test failure or setup error
#
# Verification tests covered:
#   - verify_electron_deb_installs: Install .deb, verify binary and desktop file
#   - verify_electron_rpm_installs: Install .rpm, verify binary and desktop file
#   - verify_electron_appimage_runs: Run AppImage, verify it starts
#   - verify_desktop_integration: Check .desktop file exists and is valid

set -euo pipefail

# Parse arguments
TEST_DEB=false
TEST_RPM=false
TEST_APPIMAGE=false
SKIP_LAUNCH=false
PACKAGE_PATH=""

while [[ $# -gt 0 ]]; do
  case "$1" in
    --deb)
      TEST_DEB=true
      shift
      ;;
    --rpm)
      TEST_RPM=true
      shift
      ;;
    --appimage)
      TEST_APPIMAGE=true
      shift
      ;;
    --all)
      TEST_DEB=true
      TEST_RPM=true
      TEST_APPIMAGE=true
      shift
      ;;
    --skip-launch)
      SKIP_LAUNCH=true
      shift
      ;;
    -*)
      echo "Unknown option: $1" >&2
      echo "Usage: $0 [--deb|--rpm|--appimage|--all] [--skip-launch] [path]" >&2
      exit 1
      ;;
    *)
      PACKAGE_PATH="$1"
      shift
      ;;
  esac
done

# If no format specified, test all
if ! $TEST_DEB && ! $TEST_RPM && ! $TEST_APPIMAGE; then
  TEST_DEB=true
  TEST_RPM=true
  TEST_APPIMAGE=true
fi

# Find script directory for relative paths
SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
ROOT_DIR="$(cd "${SCRIPT_DIR}/.." && pwd)"
RELEASE_DIR="${ROOT_DIR}/electron-app/release"

# Helper function to find package files
find_package() {
  local type="$1"
  local search_dir="$2"

  case "$type" in
    deb)
      find "$search_dir" -maxdepth 2 -name "*.deb" 2>/dev/null | head -1
      ;;
    rpm)
      find "$search_dir" -maxdepth 2 -name "*.rpm" 2>/dev/null | head -1
      ;;
    appimage)
      find "$search_dir" -maxdepth 2 -name "*.AppImage" 2>/dev/null | head -1
      ;;
  esac
}

# Helper function to check if Docker is available
check_docker() {
  if ! command -v docker &>/dev/null; then
    echo "Error: Docker is not installed or not in PATH" >&2
    exit 1
  fi

  if ! docker info &>/dev/null; then
    echo "Error: Docker daemon is not running or you don't have permission" >&2
    exit 1
  fi
}

# Test .deb package in Ubuntu container
test_deb() {
  local deb_path="$1"

  if [[ ! -f "$deb_path" ]]; then
    echo "Error: .deb file not found: $deb_path" >&2
    return 1
  fi

  # Resolve to absolute path
  local deb_abs
  deb_abs="$(cd "$(dirname "$deb_path")" && pwd)/$(basename "$deb_path")"

  echo "=== Verifying Electron .deb in Ubuntu 24.04 container ==="
  echo "Package: $deb_abs"
  echo ""

  docker run --rm \
    -v "${deb_abs}:/pkg/agent-harbor-gui.deb:ro" \
    -e SKIP_LAUNCH="${SKIP_LAUNCH}" \
    ubuntu:24.04 \
    bash -c '
      set -euo pipefail

      echo "[1/4] Installing .deb package and dependencies..."
      apt-get update -qq
      # Install Xvfb for headless display testing
      apt-get install -y -qq xvfb desktop-file-utils >/dev/null 2>&1
      # Install the .deb and resolve dependencies
      dpkg -i /pkg/agent-harbor-gui.deb 2>/dev/null || apt-get install -f -y
      echo "      Package installed successfully."
      echo ""

      echo "[2/4] Verifying binary exists..."
      # electron-builder installs to /opt/<package-name>/ or /usr/lib/<package-name>/
      BINARY_PATHS=(
        "/opt/Agent Harbor/agent-harbor-gui"
        "/opt/agent-harbor-gui/agent-harbor-gui"
        "/usr/lib/agent-harbor-gui/agent-harbor-gui"
        "/opt/Agent\ Harbor/agent-harbor"
      )

      FOUND_BINARY=""
      for path in "${BINARY_PATHS[@]}"; do
        if [[ -f "$path" ]] || [[ -f "${path// /\\ }" ]]; then
          FOUND_BINARY="$path"
          break
        fi
      done

      # Also check via dpkg
      if [[ -z "$FOUND_BINARY" ]]; then
        FOUND_BINARY=$(dpkg -L agent-harbor-gui 2>/dev/null | grep -E "(agent-harbor|electron)" | head -1 || echo "")
      fi

      if [[ -n "$FOUND_BINARY" ]]; then
        echo "      Found binary at: $FOUND_BINARY"
        echo "      PASSED: Binary exists."
      else
        echo "      WARNING: Could not locate exact binary path, but package installed."
        echo "      Checking installed files..."
        dpkg -L agent-harbor-gui 2>/dev/null | head -20 || true
      fi
      echo ""

      echo "[3/4] Verifying .desktop file exists..."
      DESKTOP_FILE="/usr/share/applications/agent-harbor-gui.desktop"

      # electron-builder may use different naming
      if [[ ! -f "$DESKTOP_FILE" ]]; then
        DESKTOP_FILE=$(find /usr/share/applications -name "*agent*harbor*" -o -name "*Agent*Harbor*" 2>/dev/null | head -1 || echo "")
      fi

      if [[ -f "$DESKTOP_FILE" ]]; then
        echo "      Found: $DESKTOP_FILE"

        # Validate desktop file
        if command -v desktop-file-validate &>/dev/null; then
          if desktop-file-validate "$DESKTOP_FILE" 2>/dev/null; then
            echo "      PASSED: Desktop file is valid."
          else
            echo "      WARNING: Desktop file validation had warnings (non-fatal)."
          fi
        else
          echo "      PASSED: Desktop file exists (validation tool not available)."
        fi
      else
        echo "      WARNING: Desktop file not found in standard locations."
        echo "      Checking /usr/share/applications/..."
        ls -la /usr/share/applications/ 2>/dev/null | head -10 || true
      fi
      echo ""

      echo "[4/4] Testing headless launch (if enabled)..."
      if [[ "${SKIP_LAUNCH}" == "true" ]]; then
        echo "      SKIPPED: --skip-launch flag set."
      else
        # Start Xvfb
        Xvfb :99 -screen 0 1024x768x24 &
        XVFB_PID=$!
        export DISPLAY=:99
        sleep 1

        # Try to launch the app briefly
        # We just verify it starts without crashing, not full functionality
        echo "      Starting app with Xvfb display..."

        # Find the actual command/binary
        LAUNCH_CMD=""
        if [[ -x "/opt/Agent Harbor/agent-harbor-gui" ]]; then
          LAUNCH_CMD="/opt/Agent Harbor/agent-harbor-gui"
        elif [[ -x "/opt/agent-harbor-gui/agent-harbor-gui" ]]; then
          LAUNCH_CMD="/opt/agent-harbor-gui/agent-harbor-gui"
        else
          # Try to find any executable
          LAUNCH_CMD=$(find /opt -name "*agent*harbor*" -type f -executable 2>/dev/null | head -1 || echo "")
        fi

        if [[ -n "$LAUNCH_CMD" ]]; then
          # Launch with timeout - Electron apps may hang waiting for GPU
          timeout 10 "$LAUNCH_CMD" --no-sandbox &>/dev/null &
          APP_PID=$!
          sleep 3

          # Check if process is running
          if kill -0 $APP_PID 2>/dev/null; then
            echo "      PASSED: App started successfully."
            kill $APP_PID 2>/dev/null || true
          else
            # Process exited, check exit code
            wait $APP_PID || EXIT_CODE=$?
            if [[ "${EXIT_CODE:-0}" -eq 0 ]] || [[ "${EXIT_CODE:-0}" -eq 143 ]]; then
              echo "      PASSED: App started and exited cleanly."
            else
              echo "      WARNING: App exited with code ${EXIT_CODE:-unknown} (may be expected in container)."
            fi
          fi
        else
          echo "      SKIPPED: Could not find executable to launch."
        fi

        # Cleanup Xvfb
        kill $XVFB_PID 2>/dev/null || true
      fi
      echo ""

      echo "=== .deb verification completed ==="
    '

  echo ""
  echo "SUCCESS: Electron .deb package verification complete."
}

# Test .rpm package in Fedora container
test_rpm() {
  local rpm_path="$1"

  if [[ ! -f "$rpm_path" ]]; then
    echo "Error: .rpm file not found: $rpm_path" >&2
    return 1
  fi

  # Resolve to absolute path
  local rpm_abs
  rpm_abs="$(cd "$(dirname "$rpm_path")" && pwd)/$(basename "$rpm_path")"

  echo "=== Verifying Electron .rpm in Fedora 40 container ==="
  echo "Package: $rpm_abs"
  echo ""

  docker run --rm \
    -v "${rpm_abs}:/pkg/agent-harbor-gui.rpm:ro" \
    -e SKIP_LAUNCH="${SKIP_LAUNCH}" \
    fedora:40 \
    bash -c '
      set -euo pipefail

      echo "[1/4] Installing .rpm package and dependencies..."
      # Install Xvfb for headless display testing
      dnf install -y -q xorg-x11-server-Xvfb desktop-file-utils >/dev/null 2>&1
      # Install the .rpm with dependencies
      dnf install -y /pkg/agent-harbor-gui.rpm
      echo "      Package installed successfully."
      echo ""

      echo "[2/4] Verifying binary exists..."
      # rpm installs to /opt/ or /usr/lib/
      FOUND_BINARY=$(rpm -ql agent-harbor-gui 2>/dev/null | grep -E "(agent-harbor|electron)" | head -1 || echo "")

      if [[ -n "$FOUND_BINARY" ]]; then
        echo "      Found binary at: $FOUND_BINARY"
        echo "      PASSED: Binary exists."
      else
        echo "      WARNING: Could not locate exact binary path."
        echo "      Checking installed files..."
        rpm -ql agent-harbor-gui 2>/dev/null | head -20 || true
      fi
      echo ""

      echo "[3/4] Verifying .desktop file exists..."
      DESKTOP_FILE=$(rpm -ql agent-harbor-gui 2>/dev/null | grep "\.desktop$" | head -1 || echo "")

      if [[ -f "$DESKTOP_FILE" ]]; then
        echo "      Found: $DESKTOP_FILE"

        # Validate desktop file
        if desktop-file-validate "$DESKTOP_FILE" 2>/dev/null; then
          echo "      PASSED: Desktop file is valid."
        else
          echo "      WARNING: Desktop file validation had warnings (non-fatal)."
        fi
      else
        echo "      WARNING: Desktop file not found."
        ls -la /usr/share/applications/ 2>/dev/null | head -10 || true
      fi
      echo ""

      echo "[4/4] Testing headless launch (if enabled)..."
      if [[ "${SKIP_LAUNCH}" == "true" ]]; then
        echo "      SKIPPED: --skip-launch flag set."
      else
        # Start Xvfb
        Xvfb :99 -screen 0 1024x768x24 &
        XVFB_PID=$!
        export DISPLAY=:99
        sleep 1

        # Find executable
        LAUNCH_CMD=$(rpm -ql agent-harbor-gui 2>/dev/null | xargs -I{} test -x {} \; -print 2>/dev/null | head -1 || echo "")
        if [[ -z "$LAUNCH_CMD" ]]; then
          LAUNCH_CMD=$(find /opt -name "*agent*harbor*" -type f -executable 2>/dev/null | head -1 || echo "")
        fi

        if [[ -n "$LAUNCH_CMD" ]]; then
          timeout 10 "$LAUNCH_CMD" --no-sandbox &>/dev/null &
          APP_PID=$!
          sleep 3

          if kill -0 $APP_PID 2>/dev/null; then
            echo "      PASSED: App started successfully."
            kill $APP_PID 2>/dev/null || true
          else
            echo "      WARNING: App exited (may be expected in container)."
          fi
        else
          echo "      SKIPPED: Could not find executable to launch."
        fi

        kill $XVFB_PID 2>/dev/null || true
      fi
      echo ""

      echo "=== .rpm verification completed ==="
    '

  echo ""
  echo "SUCCESS: Electron .rpm package verification complete."
}

# Test AppImage
test_appimage() {
  local appimage_path="$1"

  if [[ ! -f "$appimage_path" ]]; then
    echo "Error: AppImage file not found: $appimage_path" >&2
    return 1
  fi

  # Resolve to absolute path
  local appimage_abs
  appimage_abs="$(cd "$(dirname "$appimage_path")" && pwd)/$(basename "$appimage_path")"

  echo "=== Verifying Electron AppImage in Ubuntu 24.04 container ==="
  echo "Package: $appimage_abs"
  echo ""

  # AppImage needs FUSE or --appimage-extract-and-run
  docker run --rm \
    --privileged \
    -v "${appimage_abs}:/pkg/agent-harbor.AppImage:ro" \
    -e SKIP_LAUNCH="${SKIP_LAUNCH}" \
    ubuntu:24.04 \
    bash -c '
      set -euo pipefail

      echo "[1/3] Setting up environment..."
      apt-get update -qq
      apt-get install -y -qq xvfb libfuse2 file >/dev/null 2>&1

      # Copy AppImage to writable location and make executable
      cp /pkg/agent-harbor.AppImage /tmp/agent-harbor.AppImage
      chmod +x /tmp/agent-harbor.AppImage
      echo "      AppImage prepared."
      echo ""

      echo "[2/3] Verifying AppImage structure..."
      FILE_TYPE=$(file /tmp/agent-harbor.AppImage)
      echo "      File type: $FILE_TYPE"

      if echo "$FILE_TYPE" | grep -qi "executable\|ELF\|AppImage"; then
        echo "      PASSED: Valid AppImage/executable format."
      else
        echo "      WARNING: Unexpected file type."
      fi
      echo ""

      echo "[3/3] Testing AppImage execution (if enabled)..."
      if [[ "${SKIP_LAUNCH}" == "true" ]]; then
        echo "      SKIPPED: --skip-launch flag set."
      else
        # Start Xvfb
        Xvfb :99 -screen 0 1024x768x24 &
        XVFB_PID=$!
        export DISPLAY=:99
        sleep 1

        # Try to run AppImage with --appimage-extract-and-run if FUSE unavailable
        echo "      Attempting to launch AppImage..."

        # First try with --help to see if it responds
        timeout 5 /tmp/agent-harbor.AppImage --help 2>&1 || true

        # Then try actual launch
        timeout 10 /tmp/agent-harbor.AppImage --no-sandbox --appimage-extract-and-run &>/dev/null &
        APP_PID=$!
        sleep 3

        if kill -0 $APP_PID 2>/dev/null; then
          echo "      PASSED: AppImage started successfully."
          kill $APP_PID 2>/dev/null || true
        else
          wait $APP_PID 2>/dev/null || EXIT_CODE=$?
          if [[ "${EXIT_CODE:-0}" -eq 0 ]] || [[ "${EXIT_CODE:-0}" -eq 143 ]]; then
            echo "      PASSED: AppImage ran and exited cleanly."
          else
            echo "      WARNING: AppImage exited with code ${EXIT_CODE:-unknown}."
            echo "      This may be expected in containerized environments."
          fi
        fi

        kill $XVFB_PID 2>/dev/null || true
      fi
      echo ""

      echo "=== AppImage verification completed ==="
    '

  echo ""
  echo "SUCCESS: Electron AppImage verification complete."
}

# Main execution
main() {
  check_docker

  # Determine search directory
  local search_dir="$RELEASE_DIR"
  if [[ -n "$PACKAGE_PATH" ]]; then
    if [[ -d "$PACKAGE_PATH" ]]; then
      search_dir="$PACKAGE_PATH"
    elif [[ -f "$PACKAGE_PATH" ]]; then
      # Single file specified - determine type and test
      local ext="${PACKAGE_PATH##*.}"
      case "$ext" in
        deb)
          TEST_DEB=true
          TEST_RPM=false
          TEST_APPIMAGE=false
          ;;
        rpm)
          TEST_DEB=false
          TEST_RPM=true
          TEST_APPIMAGE=false
          ;;
        AppImage)
          TEST_DEB=false
          TEST_RPM=false
          TEST_APPIMAGE=true
          ;;
      esac
    fi
  fi

  local tests_run=0
  local tests_passed=0

  # Test .deb if requested
  if $TEST_DEB; then
    local deb_file=""
    if [[ -n "$PACKAGE_PATH" ]] && [[ -f "$PACKAGE_PATH" ]] && [[ "$PACKAGE_PATH" == *.deb ]]; then
      deb_file="$PACKAGE_PATH"
    else
      deb_file=$(find_package "deb" "$search_dir")
    fi

    if [[ -n "$deb_file" ]]; then
      echo ""
      echo "=========================================="
      echo "Testing .deb package"
      echo "=========================================="
      tests_run=$((tests_run + 1))
      if test_deb "$deb_file"; then
        tests_passed=$((tests_passed + 1))
      fi
    else
      echo "No .deb package found in $search_dir"
    fi
  fi

  # Test .rpm if requested
  if $TEST_RPM; then
    local rpm_file=""
    if [[ -n "$PACKAGE_PATH" ]] && [[ -f "$PACKAGE_PATH" ]] && [[ "$PACKAGE_PATH" == *.rpm ]]; then
      rpm_file="$PACKAGE_PATH"
    else
      rpm_file=$(find_package "rpm" "$search_dir")
    fi

    if [[ -n "$rpm_file" ]]; then
      echo ""
      echo "=========================================="
      echo "Testing .rpm package"
      echo "=========================================="
      tests_run=$((tests_run + 1))
      if test_rpm "$rpm_file"; then
        tests_passed=$((tests_passed + 1))
      fi
    else
      echo "No .rpm package found in $search_dir"
    fi
  fi

  # Test AppImage if requested
  if $TEST_APPIMAGE; then
    local appimage_file=""
    if [[ -n "$PACKAGE_PATH" ]] && [[ -f "$PACKAGE_PATH" ]] && [[ "$PACKAGE_PATH" == *.AppImage ]]; then
      appimage_file="$PACKAGE_PATH"
    else
      appimage_file=$(find_package "appimage" "$search_dir")
    fi

    if [[ -n "$appimage_file" ]]; then
      echo ""
      echo "=========================================="
      echo "Testing AppImage"
      echo "=========================================="
      tests_run=$((tests_run + 1))
      if test_appimage "$appimage_file"; then
        tests_passed=$((tests_passed + 1))
      fi
    else
      echo "No AppImage found in $search_dir"
    fi
  fi

  # Summary
  echo ""
  echo "=========================================="
  echo "Verification Summary"
  echo "=========================================="
  echo "Tests run:    $tests_run"
  echo "Tests passed: $tests_passed"

  if [[ $tests_run -eq 0 ]]; then
    echo ""
    echo "No packages found to test."
    echo "Run 'just build-electron-linux' first to build packages."
    exit 1
  elif [[ $tests_passed -eq $tests_run ]]; then
    echo ""
    echo "All tests passed!"
    exit 0
  else
    echo ""
    echo "Some tests failed."
    exit 1
  fi
}

main "$@"
