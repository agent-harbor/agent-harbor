#!/usr/bin/env bash
# Copyright 2025 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

# =============================================================================
# verify-macos-bundle.sh - Verify macOS App Bundle Structure and Signing
# =============================================================================
#
# This script performs automated verification of the AgentHarbor macOS app bundle.
# It checks bundle structure, component presence, code signatures, and entitlements.
#
# Usage:
#   ./scripts/verify-macos-bundle.sh <path-to-app-bundle>
#
# Exit codes:
#   0 - All verifications passed
#   1 - One or more verifications failed
#
# Verification checks (from M6 spec):
#   - verify_ah_binary_runs: Built ah binary runs on target architecture
#   - verify_bundle_contains_all_components: App bundle contains all required components
#   - verify_fskit_extension_in_correct_location: Extension is in Contents/Extensions/
#   - verify_fskit_extension_entitlements: Extension has fskit.fsmodule entitlement
#   - verify_inside_out_signing: All components have valid signatures
#
# =============================================================================

set -euo pipefail

# Color output helpers
red() { printf "\033[0;31m%s\033[0m\n" "$*"; }
yellow() { printf "\033[1;33m%s\033[0m\n" "$*"; }
green() { printf "\033[0;32m%s\033[0m\n" "$*"; }
blue() { printf "\033[0;34m%s\033[0m\n" "$*"; }

# Track test results
TESTS_PASSED=0
TESTS_FAILED=0
FAILED_TESTS=()

# -----------------------------------------------------------------------------
# Test Result Tracking
# -----------------------------------------------------------------------------

pass() {
  local test_name="$1"
  green "  PASS: $test_name"
  TESTS_PASSED=$((TESTS_PASSED + 1))
}

fail() {
  local test_name="$1"
  local reason="${2:-}"
  red "  FAIL: $test_name"
  if [[ -n "$reason" ]]; then
    echo "        $reason"
  fi
  TESTS_FAILED=$((TESTS_FAILED + 1))
  FAILED_TESTS+=("$test_name")
}

# -----------------------------------------------------------------------------
# Pre-flight Checks
# -----------------------------------------------------------------------------

check_platform() {
  if [[ "$(uname -s)" != "Darwin" ]]; then
    red "Error: This script must be run on macOS."
    exit 1
  fi
}

check_bundle_path() {
  if [[ -z "${BUNDLE_PATH:-}" ]]; then
    echo "Usage: $0 <path-to-app-bundle>"
    echo ""
    echo "Example:"
    echo "  $0 apps/macos/AgentHarbor/.build/arm64-apple-macosx/debug/AgentHarbor.app"
    exit 1
  fi

  if [[ ! -d "$BUNDLE_PATH" ]]; then
    red "Error: App bundle not found at: $BUNDLE_PATH"
    exit 1
  fi

  if [[ ! "$BUNDLE_PATH" =~ \.app$ ]]; then
    red "Error: Path does not end with .app: $BUNDLE_PATH"
    exit 1
  fi
}

# -----------------------------------------------------------------------------
# Verification Tests
# -----------------------------------------------------------------------------

# Test: verify_bundle_contains_all_components
# Checks that the app bundle contains all required components
test_bundle_structure() {
  blue "Checking bundle structure..."

  # Required directories
  local required_dirs=(
    "Contents"
    "Contents/MacOS"
    "Contents/Resources"
    "Contents/Resources/cli"
    "Contents/Extensions"
  )

  for dir in "${required_dirs[@]}"; do
    if [[ -d "$BUNDLE_PATH/$dir" ]]; then
      pass "Directory exists: $dir"
    else
      fail "Directory exists: $dir" "Missing directory"
    fi
  done

  # Required files
  local required_files=(
    "Contents/Info.plist"
    "Contents/MacOS/AgentHarbor"
    "Contents/Resources/cli/ah"
    "Contents/Resources/cli/ah-fs-snapshots-daemon"
  )

  for file in "${required_files[@]}"; do
    if [[ -f "$BUNDLE_PATH/$file" ]]; then
      pass "File exists: $file"
    else
      fail "File exists: $file" "Missing file"
    fi
  done
}

# Test: verify_fskit_extension_in_correct_location
# Checks that the FSKit extension is in Contents/Extensions/ (not PlugIns/)
test_fskit_extension_location() {
  blue "Checking FSKit extension location..."

  local extension_path="$BUNDLE_PATH/Contents/Extensions/AgentHarborFSKitExtension.appex"

  if [[ -d "$extension_path" ]]; then
    pass "FSKit extension in Contents/Extensions/"
  else
    fail "FSKit extension in Contents/Extensions/" "Extension not found at $extension_path"
    return
  fi

  # Verify it's NOT in PlugIns (common mistake)
  if [[ -d "$BUNDLE_PATH/Contents/PlugIns/AgentHarborFSKitExtension.appex" ]]; then
    fail "No extension in PlugIns/" "FSKit extensions must be in Extensions/, not PlugIns/"
  else
    pass "No extension in PlugIns/"
  fi

  # Check extension has required structure
  local ext_required=(
    "Contents/MacOS/AgentHarborFSKitExtension"
    "Contents/Info.plist"
  )

  for file in "${ext_required[@]}"; do
    if [[ -f "$extension_path/$file" ]] || [[ -d "$extension_path/$file" ]]; then
      pass "Extension file: $file"
    else
      fail "Extension file: $file" "Missing in extension bundle"
    fi
  done
}

# Test: verify_ah_binary_runs
# Checks that CLI binaries are executable and functional
test_cli_binaries() {
  blue "Checking CLI binaries..."

  local ah_binary="$BUNDLE_PATH/Contents/Resources/cli/ah"
  local daemon_binary="$BUNDLE_PATH/Contents/Resources/cli/ah-fs-snapshots-daemon"

  # Check ah binary
  if [[ -x "$ah_binary" ]]; then
    pass "ah binary is executable"
  else
    fail "ah binary is executable" "File is not executable"
  fi

  # Try to run ah --version
  if "$ah_binary" --version &>/dev/null; then
    local version
    version=$("$ah_binary" --version 2>&1 | head -1)
    pass "ah --version runs successfully: $version"
  else
    fail "ah --version runs successfully" "Binary failed to execute"
  fi

  # Check ah-fs-snapshots-daemon binary
  if [[ -x "$daemon_binary" ]]; then
    pass "ah-fs-snapshots-daemon is executable"
  else
    fail "ah-fs-snapshots-daemon is executable" "File is not executable"
  fi

  # Try to run daemon --help (should exit cleanly)
  if "$daemon_binary" --help &>/dev/null; then
    pass "ah-fs-snapshots-daemon --help runs successfully"
  else
    fail "ah-fs-snapshots-daemon --help runs successfully" "Binary failed to execute"
  fi

  # Check architecture
  local arch
  arch=$(file "$ah_binary" | grep -o 'arm64\|x86_64' | tr '\n' '+' | sed 's/+$//')

  if [[ -n "$arch" ]]; then
    pass "ah binary architecture: $arch"
  else
    fail "ah binary architecture detection" "Could not determine architecture"
  fi
}

# Test: verify_inside_out_signing
# Checks that all components have valid code signatures
test_code_signatures() {
  blue "Checking code signatures..."

  # Check extension signature first (must be signed before host)
  local extension_path="$BUNDLE_PATH/Contents/Extensions/AgentHarborFSKitExtension.appex"

  if [[ -d "$extension_path" ]]; then
    if codesign -vvv "$extension_path" 2>&1 | grep -q "valid on disk"; then
      pass "Extension signature valid"
    elif codesign -vvv "$extension_path" 2>&1 | grep -q "satisfies"; then
      pass "Extension signature valid"
    else
      local err
      err=$(codesign -vvv "$extension_path" 2>&1 | head -5)
      fail "Extension signature valid" "$err"
    fi
  fi

  # Check CLI binary signatures
  local ah_binary="$BUNDLE_PATH/Contents/Resources/cli/ah"
  if codesign -vvv "$ah_binary" 2>&1 | grep -q "valid on disk\|satisfies"; then
    pass "ah binary signature valid"
  else
    # CLI binaries may be ad-hoc signed in debug builds
    if codesign -dvv "$ah_binary" 2>&1 | grep -q "Signature"; then
      pass "ah binary has signature (may be ad-hoc)"
    else
      fail "ah binary signature valid" "No valid signature"
    fi
  fi

  # Check main app bundle signature
  if codesign -vvv "$BUNDLE_PATH" 2>&1 | grep -q "valid on disk"; then
    pass "App bundle signature valid"
  elif codesign -vvv "$BUNDLE_PATH" 2>&1 | grep -q "satisfies"; then
    pass "App bundle signature valid"
  else
    local err
    err=$(codesign -vvv "$BUNDLE_PATH" 2>&1 | head -5)
    fail "App bundle signature valid" "$err"
  fi

  # Display signature details
  echo ""
  echo "Signature details:"
  codesign -dvv "$BUNDLE_PATH" 2>&1 | grep -E "Authority|TeamIdentifier|Identifier" | sed 's/^/  /'
}

# Test: verify_fskit_extension_entitlements
# Checks that the extension has the required fskit.fsmodule entitlement
test_entitlements() {
  blue "Checking entitlements..."

  local extension_path="$BUNDLE_PATH/Contents/Extensions/AgentHarborFSKitExtension.appex"

  if [[ ! -d "$extension_path" ]]; then
    fail "Extension entitlements check" "Extension not found"
    return
  fi

  # Extract and check extension entitlements
  local ext_entitlements
  ext_entitlements=$(codesign -d --entitlements - "$extension_path" 2>&1 || true)

  if echo "$ext_entitlements" | grep -q "com.apple.developer.fskit.fsmodule"; then
    pass "Extension has fskit.fsmodule entitlement"
  else
    fail "Extension has fskit.fsmodule entitlement" "Entitlement not found in signed extension"
  fi

  if echo "$ext_entitlements" | grep -q "com.apple.security.app-sandbox"; then
    pass "Extension has app-sandbox entitlement"
  else
    fail "Extension has app-sandbox entitlement" "FSKit extensions must be sandboxed"
  fi

  # Check host app entitlements
  local host_entitlements
  host_entitlements=$(codesign -d --entitlements - "$BUNDLE_PATH" 2>&1 || true)

  if echo "$host_entitlements" | grep -q "com.apple.developer.system-extension.install"; then
    pass "Host app has system-extension.install entitlement"
  else
    # This is expected to fail without approved provisioning profile
    yellow "  INFO: Host app missing system-extension.install entitlement"
    yellow "        (Normal for development builds without Apple-approved profile)"
  fi

  if echo "$host_entitlements" | grep -q "com.apple.developer.fskit.fsmodule"; then
    pass "Host app has fskit.fsmodule entitlement"
  else
    yellow "  INFO: Host app missing fskit.fsmodule entitlement"
    yellow "        (May be required for production distribution)"
  fi
}

# Additional check: Info.plist validity
test_info_plist() {
  blue "Checking Info.plist..."

  local plist="$BUNDLE_PATH/Contents/Info.plist"

  if ! plutil -lint "$plist" &>/dev/null; then
    fail "Info.plist is valid" "plutil lint failed"
    return
  fi
  pass "Info.plist is valid XML"

  # Check for required keys
  local bundle_id
  bundle_id=$(defaults read "$plist" CFBundleIdentifier 2>/dev/null || echo "")
  if [[ -n "$bundle_id" ]]; then
    pass "CFBundleIdentifier: $bundle_id"
  else
    fail "CFBundleIdentifier present" "Missing bundle identifier"
  fi

  local bundle_name
  bundle_name=$(defaults read "$plist" CFBundleName 2>/dev/null || echo "")
  if [[ -n "$bundle_name" ]]; then
    pass "CFBundleName: $bundle_name"
  else
    fail "CFBundleName present" "Missing bundle name"
  fi

  local min_os
  min_os=$(defaults read "$plist" LSMinimumSystemVersion 2>/dev/null || echo "")
  if [[ -n "$min_os" ]]; then
    pass "LSMinimumSystemVersion: $min_os"
  else
    yellow "  INFO: LSMinimumSystemVersion not set"
  fi
}

# Test: verify_no_nix_store_deps
# Runs the Nix store dependency check script to scan all Mach-O binaries
# for /nix/store references that would break on end-user machines.
test_nix_store_deps() {
  blue "Checking for /nix/store dependencies..."

  local deps_script
  deps_script="$(cd "$(dirname "$0")" && pwd)/verify-macos-bundle-deps.sh"

  if [[ ! -x "$deps_script" ]]; then
    fail "Nix store dependency check" "Script not found: $deps_script"
    return
  fi

  # Run the deps check script and capture its exit code.
  # The script's detailed output (individual PASS/FAIL lines and its own
  # summary) is shown inline; we only integrate the final result here.
  if "$deps_script" "$BUNDLE_PATH"; then
    pass "No /nix/store dependencies found"
  else
    fail "Nix store dependency check" "One or more binaries reference /nix/store paths (see output above)"
  fi
}

# -----------------------------------------------------------------------------
# Summary
# -----------------------------------------------------------------------------

print_summary() {
  echo ""
  blue "=========================================="
  blue " Verification Summary"
  blue "=========================================="
  echo ""
  echo "Bundle: $BUNDLE_PATH"
  echo ""
  green "Passed: $TESTS_PASSED"

  if [[ $TESTS_FAILED -gt 0 ]]; then
    red "Failed: $TESTS_FAILED"
    echo ""
    red "Failed tests:"
    for test in "${FAILED_TESTS[@]}"; do
      echo "  - $test"
    done
  else
    echo "Failed: 0"
  fi

  echo ""

  if [[ $TESTS_FAILED -eq 0 ]]; then
    green "All verifications passed!"
    return 0
  else
    red "Some verifications failed. See details above."
    return 1
  fi
}

# -----------------------------------------------------------------------------
# Main Entry Point
# -----------------------------------------------------------------------------

main() {
  BUNDLE_PATH="${1:-}"

  echo ""
  blue "macOS App Bundle Verification"
  blue "=============================="
  echo ""

  check_platform
  check_bundle_path

  echo "Verifying: $BUNDLE_PATH"
  echo ""

  # Run all verification tests
  test_bundle_structure
  echo ""
  test_fskit_extension_location
  echo ""
  test_cli_binaries
  echo ""
  test_code_signatures
  echo ""
  test_entitlements
  echo ""
  test_info_plist
  echo ""

  # Run the Nix store dependency check as an additional verification pass.
  # This is kept in a separate script (verify-macos-bundle-deps.sh) because it
  # has its own scanning logic and summary, but we integrate the result here.
  test_nix_store_deps

  # Print summary and exit with appropriate code
  print_summary
}

main "$@"
