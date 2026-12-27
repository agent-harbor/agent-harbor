#!/usr/bin/env bash
# Copyright 2025 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

# =============================================================================
# verify-macos-signing.sh - Verify macOS Code Signing and Notarization
# =============================================================================
#
# This script verifies that a macOS app bundle or DMG is properly signed,
# notarized, and will pass Gatekeeper assessment. It checks:
#   - Code signature validity (codesign --verify)
#   - Notarization ticket stapling (stapler validate)
#   - Gatekeeper acceptance (spctl --assess)
#   - Entitlements correctness
#
# Usage:
#   ./scripts/verify-macos-signing.sh <path-to-app-or-dmg>
#
# Exit codes:
#   0 - All verifications passed
#   1 - One or more verifications failed
#
# Verification checks (from M8 spec):
#   - verify_code_signature_valid: codesign --verify returns success
#   - verify_notarization_success: spctl --assess returns accepted
#   - verify_gatekeeper_allows_launch: App passes Gatekeeper assessment
#   - verify_stapled_ticket: Notarization ticket is stapled
#
# References:
#   - Apple TN2206: macOS Code Signing In Depth
#     https://developer.apple.com/library/archive/technotes/tn2206/_index.html
#   - Notarizing macOS Software Before Distribution
#     https://developer.apple.com/documentation/security/notarizing-macos-software-before-distribution
#
# =============================================================================

set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
# Shared bundle inspection helpers keep wrapper scripts out of native-binary
# verification. Reference: https://developer.apple.com/documentation/kernel/mach-o
source "$SCRIPT_DIR/lib/macos-binary-utils.sh"

# Use system paths for macOS tools. The Nix dev shell may not include
# /usr/sbin on PATH (where spctl lives) and may set SDKROOT to an empty
# string which breaks xcrun's SDK lookup ("unable to find sdk: 'macosx'").
XCRUN=/usr/bin/xcrun
SPCTL=/usr/sbin/spctl

# Color output helpers
red() { printf "\033[0;31m%s\033[0m\n" "$*"; }
yellow() { printf "\033[1;33m%s\033[0m\n" "$*"; }
green() { printf "\033[0;32m%s\033[0m\n" "$*"; }
blue() { printf "\033[0;34m%s\033[0m\n" "$*"; }

# Track test results
TESTS_PASSED=0
TESTS_FAILED=0
FAILED_TESTS=()
WARNINGS=()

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

warn() {
  local message="$1"
  yellow "  WARN: $message"
  WARNINGS+=("$message")
}

info() {
  local message="$1"
  echo "        $message"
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

usage() {
  echo "Usage: $0 <path-to-app-or-dmg>"
  echo ""
  echo "Verifies macOS code signing and notarization for distribution."
  echo ""
  echo "Examples:"
  echo "  $0 AgentHarbor.app"
  echo "  $0 AgentHarbor-1.0.0.dmg"
  echo "  $0 /Volumes/AgentHarbor/AgentHarbor.app"
  echo ""
  echo "Options:"
  echo "  --skip-gatekeeper    Skip spctl assessment (for unsigned builds)"
  echo "  --skip-notarization  Skip notarization checks (for local signing)"
  echo "  --verbose            Show detailed output from verification commands"
  echo "  --help               Show this help message"
  exit 1
}

# Parse arguments
TARGET_PATH=""
SKIP_GATEKEEPER=false
SKIP_NOTARIZATION=false
VERBOSE=false
TEMP_MOUNT=""

while [[ $# -gt 0 ]]; do
  case $1 in
  --skip-gatekeeper)
    SKIP_GATEKEEPER=true
    shift
    ;;
  --skip-notarization)
    SKIP_NOTARIZATION=true
    shift
    ;;
  --verbose)
    VERBOSE=true
    shift
    ;;
  --help | -h)
    usage
    ;;
  -*)
    red "Error: Unknown option: $1"
    usage
    ;;
  *)
    if [[ -z "$TARGET_PATH" ]]; then
      TARGET_PATH="$1"
    else
      red "Error: Multiple paths specified"
      usage
    fi
    shift
    ;;
  esac
done

if [[ -z "$TARGET_PATH" ]]; then
  usage
fi

# -----------------------------------------------------------------------------
# Path Resolution (handles both .app and .dmg)
# -----------------------------------------------------------------------------

# Resolve to absolute path
TARGET_PATH="$(cd "$(dirname "$TARGET_PATH")" && pwd)/$(basename "$TARGET_PATH")"

resolve_app_path() {
  local path="$1"

  if [[ "$path" =~ \.dmg$ ]]; then
    # It's a DMG - mount it and find the app
    if [[ ! -f "$path" ]]; then
      red "Error: DMG not found: $path"
      exit 1
    fi

    # All informational output goes to stderr (&2) so that the only
    # stdout from this function is the resolved app path.  The caller
    # captures stdout via command substitution:
    #   app_path=$(resolve_app_path "$TARGET_PATH")
    blue "Mounting DMG: $path" >&2

    # Mount the DMG and capture the mount point
    local mount_output
    mount_output=$(hdiutil attach "$path" -nobrowse -plist 2>&1)

    # Extract mount point from plist output
    TEMP_MOUNT=$(echo "$mount_output" | grep -A1 'mount-point' | grep '<string>' | sed 's/.*<string>\(.*\)<\/string>.*/\1/' | head -1)

    if [[ -z "$TEMP_MOUNT" ]] || [[ ! -d "$TEMP_MOUNT" ]]; then
      red "Error: Failed to mount DMG"
      echo "$mount_output" >&2
      exit 1
    fi

    echo "  Mounted at: $TEMP_MOUNT" >&2

    # Find the .app inside the DMG
    local app_path
    app_path=$(find "$TEMP_MOUNT" -maxdepth 1 -name "*.app" -type d | head -1)

    if [[ -z "$app_path" ]]; then
      red "Error: No .app bundle found in DMG" >&2
      hdiutil detach "$TEMP_MOUNT" -quiet || true
      exit 1
    fi

    echo "$app_path"
  elif [[ "$path" =~ \.app$ ]] || [[ -d "$path" ]]; then
    # It's an app bundle
    if [[ ! -d "$path" ]]; then
      red "Error: App bundle not found: $path"
      exit 1
    fi
    echo "$path"
  else
    red "Error: Expected .app bundle or .dmg file: $path"
    exit 1
  fi
}

cleanup() {
  if [[ -n "$TEMP_MOUNT" ]] && [[ -d "$TEMP_MOUNT" ]]; then
    blue "Unmounting DMG..."
    hdiutil detach "$TEMP_MOUNT" -quiet || true
  fi
}

trap cleanup EXIT

# -----------------------------------------------------------------------------
# Verification Tests
# -----------------------------------------------------------------------------

# Test: verify_code_signature_valid
# Verifies that codesign --verify returns success for the app bundle
test_code_signature() {
  local app_path="$1"
  blue "Checking code signature validity..."

  # Deep verify the entire bundle
  local verify_output
  local verify_exit=0
  verify_output=$(codesign --verify --deep --strict --verbose=2 "$app_path" 2>&1) || verify_exit=$?

  if [[ $VERBOSE == true ]]; then
    echo "$verify_output" | sed 's/^/        /'
  fi

  if [[ $verify_exit -eq 0 ]]; then
    pass "Code signature valid (codesign --verify)"
  else
    fail "Code signature valid (codesign --verify)" "$verify_output"
    return 1
  fi

  # Check signature details
  local sig_details
  sig_details=$(codesign -dvv "$app_path" 2>&1)

  # Extract signing authority
  local authority
  authority=$(echo "$sig_details" | grep "^Authority=" | head -1 | cut -d= -f2-)

  if [[ -n "$authority" ]]; then
    info "Signed by: $authority"

    # Check if it's Developer ID (production) or Development (local)
    if [[ "$authority" =~ "Developer ID Application" ]]; then
      pass "Developer ID Application signature"
    elif [[ "$authority" =~ "Apple Development" ]]; then
      warn "Development signature (not for distribution)"
    elif [[ "$authority" == "-" ]]; then
      warn "Ad-hoc signature (no identity)"
    else
      info "Signature authority: $authority"
    fi
  fi

  # Extract Team ID
  local team_id
  team_id=$(echo "$sig_details" | grep "^TeamIdentifier=" | cut -d= -f2-)
  if [[ -n "$team_id" ]] && [[ "$team_id" != "not set" ]]; then
    pass "Team ID present: $team_id"
  else
    warn "No Team ID (ad-hoc or development signature)"
  fi
}

# Test: verify_extension_signature
# Verifies the FSKit extension is properly signed
test_extension_signature() {
  local app_path="$1"
  blue "Checking FSKit extension signature..."

  local extension_path="$app_path/Contents/Extensions/AgentHarborFSKitExtension.appex"

  if [[ ! -d "$extension_path" ]]; then
    warn "FSKit extension not found at $extension_path"
    return 0
  fi

  # Verify extension signature
  local verify_output
  local verify_exit=0
  verify_output=$(codesign --verify --deep --strict --verbose=2 "$extension_path" 2>&1) || verify_exit=$?

  if [[ $VERBOSE == true ]]; then
    echo "$verify_output" | sed 's/^/        /'
  fi

  if [[ $verify_exit -eq 0 ]]; then
    pass "Extension signature valid (AgentHarborFSKitExtension.appex)"
  else
    fail "Extension signature valid" "$verify_output"
    return 1
  fi
}

# Test: verify_cli_binary_signatures
# Verifies the native Mach-O CLI binaries are properly signed. Some bundled
# entries (for example claude-code-acp) are executable wrapper scripts rather
# than Mach-O code objects and should be skipped here.
test_cli_binary_signatures() {
  local app_path="$1"
  blue "Checking CLI binary signatures..."

  local cli_dir="$app_path/Contents/Resources/cli"

  if [[ ! -d "$cli_dir" ]]; then
    warn "CLI binary directory not found at $cli_dir"
    return 0
  fi

  local binary_count=0
  local signed_count=0
  local skipped_count=0

  # Check each executable in the cli directory.
  for binary in "$cli_dir"/*; do
    if [[ -f "$binary" && -x "$binary" ]]; then
      local binary_name
      binary_name=$(basename "$binary")

      if ! should_verify_cli_code_object "$binary"; then
        skipped_count=$((skipped_count + 1))
        info "Skipping non-Mach-O CLI entry: $binary_name"
        continue
      fi

      binary_count=$((binary_count + 1))

      local verify_output
      local verify_exit=0
      verify_output=$(codesign --verify --strict --verbose=2 "$binary" 2>&1) || verify_exit=$?

      if [[ $VERBOSE == true ]]; then
        echo "  $binary_name:"
        echo "$verify_output" | sed 's/^/        /'
      fi

      if [[ $verify_exit -eq 0 ]]; then
        signed_count=$((signed_count + 1))

        # Check for hardened runtime
        # Extract flags from CodeDirectory line (format: "flags=0x10000(runtime)")
        # Note: codesign -dvv outputs to stderr, so we redirect to stdout for parsing
        local sig_info
        sig_info=$(codesign -dvv "$binary" 2>&1)
        local flags
        flags=$(echo "$sig_info" | grep -o 'flags=[^[:space:]]*' | cut -d= -f2- || true)

        if [[ -n "$flags" ]] && echo "$flags" | grep -q "runtime"; then
          pass "CLI binary signed with hardened runtime: $binary_name"
        else
          warn "CLI binary signed but missing hardened runtime: $binary_name"
        fi
      else
        fail "CLI binary signature: $binary_name" "$verify_output"
      fi
    fi
  done

  if [[ $binary_count -eq 0 ]]; then
    if [[ $skipped_count -gt 0 ]]; then
      warn "No Mach-O CLI binaries found in $cli_dir ($skipped_count non-Mach-O entries skipped)"
    else
      warn "No CLI binaries found in $cli_dir"
    fi
  elif [[ $signed_count -eq $binary_count ]]; then
    info "All $binary_count Mach-O CLI binaries are properly signed"
    if [[ $skipped_count -gt 0 ]]; then
      info "Skipped $skipped_count non-Mach-O CLI entries"
    fi
  fi
}

# Test: verify_stapled_ticket
# Verifies that a notarization ticket is stapled to the app
test_stapled_ticket() {
  local target="$1"
  blue "Checking notarization ticket..."

  if [[ $SKIP_NOTARIZATION == true ]]; then
    yellow "  SKIP: Notarization check (--skip-notarization)"
    return 0
  fi

  # stapler validate works on both .app and .dmg
  local stapler_output
  local stapler_exit=0
  stapler_output=$($XCRUN stapler validate "$target" 2>&1) || stapler_exit=$?

  if [[ $VERBOSE == true ]]; then
    echo "$stapler_output" | sed 's/^/        /'
  fi

  if [[ $stapler_exit -eq 0 ]]; then
    pass "Notarization ticket stapled"
  else
    # Check if it's a "ticket not found" error (not notarized)
    if echo "$stapler_output" | grep -qi "ticket not found\|could not find the ticket"; then
      fail "Notarization ticket stapled" "No ticket found (app not notarized or ticket not stapled)"
    else
      fail "Notarization ticket stapled" "$stapler_output"
    fi
    return 1
  fi
}

# Test: verify_gatekeeper_allows_launch
# Verifies that spctl --assess accepts the app
test_gatekeeper_assessment() {
  local app_path="$1"
  blue "Checking Gatekeeper assessment..."

  if [[ $SKIP_GATEKEEPER == true ]]; then
    yellow "  SKIP: Gatekeeper assessment (--skip-gatekeeper)"
    return 0
  fi

  # spctl --assess for applications
  local spctl_output
  local spctl_exit=0
  spctl_output=$($SPCTL --assess --type execute --verbose "$app_path" 2>&1) || spctl_exit=$?

  if [[ $VERBOSE == true ]]; then
    echo "$spctl_output" | sed 's/^/        /'
  fi

  if [[ $spctl_exit -eq 0 ]]; then
    # Check the assessment result
    if echo "$spctl_output" | grep -qi "accepted"; then
      local source
      source=$(echo "$spctl_output" | grep -o 'source=.*' | cut -d= -f2- || echo "unknown")
      pass "Gatekeeper assessment: accepted (source=$source)"
    else
      pass "Gatekeeper assessment: passed"
    fi
  else
    # Extract rejection reason if available
    local reason
    reason=$(echo "$spctl_output" | grep -o 'a].*' || echo "$spctl_output")
    fail "Gatekeeper assessment" "$reason"
    return 1
  fi
}

# Test: verify_entitlements
# Verifies the app has correct entitlements
test_entitlements() {
  local app_path="$1"
  blue "Checking entitlements..."

  # Check host app entitlements
  local host_entitlements host_codesign_ok=true
  # --xml: without it codesign prints "[Key] ..." lines (macOS 12 and later).
  host_entitlements=$(codesign -d --entitlements - --xml "$app_path" 2>&1) || host_codesign_ok=false

  if [[ $VERBOSE == true ]]; then
    echo "  Host app entitlements:"
    echo "$host_entitlements" | sed 's/^/        /'
  fi

  # The host app claims no restricted entitlement (com.apple.developer.*,
  # keychain-access-groups, com.apple.application-identifier): it
  # needs none, and macOS refuses to launch a Developer ID program claiming one
  # that no embedded profile authorizes (tests/macos_release_entitlements_contract_test.py).
  if [[ $host_codesign_ok != true ]]; then
    fail "Host app entitlements readable" "codesign -d --entitlements failed: $host_entitlements"
  elif grep -q -E '<key>(com\.apple\.developer\.[^<]*|keychain-access-groups|com\.apple\.application-identifier)</key>' <<<"$host_entitlements"; then
    if [[ -f "$app_path/Contents/embedded.provisionprofile" ]]; then
      warn "Host app claims a restricted entitlement"
      info "(it launches only if Contents/embedded.provisionprofile authorizes it; not checked here)"
    else
      fail "Host app claims no restricted entitlement without a profile" \
        "it claims a restricted entitlement and has no Contents/embedded.provisionprofile: macOS refuses to launch it"
    fi
  else
    pass "Host app claims no restricted entitlement"
  fi

  # Check extension entitlements
  local extension_path="$app_path/Contents/Extensions/AgentHarborFSKitExtension.appex"
  if [[ -d "$extension_path" ]]; then
    local ext_entitlements
    ext_entitlements=$(codesign -d --entitlements - "$extension_path" 2>&1 || true)

    if [[ $VERBOSE == true ]]; then
      echo "  Extension entitlements:"
      echo "$ext_entitlements" | sed 's/^/        /'
    fi

    # Check for fskit.fsmodule entitlement
    if echo "$ext_entitlements" | grep -q "com.apple.developer.fskit.fsmodule"; then
      pass "Extension has fskit.fsmodule entitlement"
    else
      fail "Extension has fskit.fsmodule entitlement" "FSKit extensions require this entitlement"
    fi

    # Check for app-sandbox entitlement
    if echo "$ext_entitlements" | grep -q "com.apple.security.app-sandbox"; then
      pass "Extension has app-sandbox entitlement"
    else
      fail "Extension has app-sandbox entitlement" "FSKit extensions must be sandboxed"
    fi
  fi
}

# Test: verify_dmg_signature
# Verifies the DMG itself is signed (if testing a DMG)
test_dmg_signature() {
  local dmg_path="$1"
  blue "Checking DMG signature..."

  if [[ ! "$dmg_path" =~ \.dmg$ ]]; then
    echo "  (Not a DMG - skipping DMG-specific checks)"
    return 0
  fi

  # Verify DMG signature
  local verify_output
  local verify_exit=0
  verify_output=$(codesign --verify --verbose "$dmg_path" 2>&1) || verify_exit=$?

  if [[ $VERBOSE == true ]]; then
    echo "$verify_output" | sed 's/^/        /'
  fi

  if [[ $verify_exit -eq 0 ]]; then
    pass "DMG signature valid"
  else
    if echo "$verify_output" | grep -qi "not signed"; then
      warn "DMG is not signed"
      info "(DMG signing is optional but recommended for distribution)"
    else
      fail "DMG signature valid" "$verify_output"
    fi
  fi

  # Check DMG for Gatekeeper (uses different context)
  if [[ $SKIP_GATEKEEPER == false ]]; then
    local spctl_output
    local spctl_exit=0
    spctl_output=$($SPCTL --assess --type open --context context:primary-signature --verbose "$dmg_path" 2>&1) || spctl_exit=$?

    if [[ $spctl_exit -eq 0 ]]; then
      pass "DMG passes Gatekeeper assessment"
    else
      if echo "$spctl_output" | grep -qi "rejected\|not signed"; then
        warn "DMG may show Gatekeeper warning when opened"
      fi
    fi
  fi
}

# Test: verify_hardened_runtime
# Verifies the app uses hardened runtime (required for notarization)
test_hardened_runtime() {
  local app_path="$1"
  blue "Checking hardened runtime..."

  local binary_path="$app_path/Contents/MacOS/AgentHarbor"
  if [[ ! -f "$binary_path" ]]; then
    # Try to find any executable in the MacOS directory
    # Use -perm /111 (POSIX-compliant) instead of deprecated +111
    binary_path=$(find "$app_path/Contents/MacOS" -type f -perm /111 2>/dev/null | head -1)
  fi

  if [[ -z "$binary_path" ]] || [[ ! -f "$binary_path" ]]; then
    warn "Could not find main executable to check hardened runtime"
    return 0
  fi

  # Check for runtime flag in code signature
  # The flags field shows "0x10000(runtime)" for hardened runtime
  # It appears in the CodeDirectory line, not as a separate field
  # Note: codesign -dvv outputs to stderr, so we redirect to stdout for parsing
  local sig_info
  sig_info=$(codesign -dvv "$binary_path" 2>&1)

  # Extract the flags portion from CodeDirectory line (format: "flags=0x10000(runtime)")
  local flags
  flags=$(echo "$sig_info" | grep -o 'flags=[^[:space:]]*' | cut -d= -f2-)

  if [[ $VERBOSE == true ]]; then
    info "Flags: $flags"
  fi

  if [[ -n "$flags" ]] && echo "$flags" | grep -q "runtime"; then
    pass "Hardened runtime enabled"
  else
    warn "Hardened runtime not detected"
    info "(Required for notarization - use --options runtime when signing)"
  fi
}

# Test: verify_provisioning_profiles
# Verifies that provisioning profiles are embedded (for production builds)
# This check passes even without profiles (for development builds). It warns
# about a missing extension profile; the host app needs none (test_entitlements
# fails when the host claims a restricted entitlement without one).
test_provisioning_profiles() {
  local app_path="$1"
  blue "Checking provisioning profiles..."

  local has_app_profile=false
  local has_ext_profile=false

  # Check host app provisioning profile
  local app_profile="$app_path/Contents/embedded.provisionprofile"
  if [[ -f "$app_profile" ]]; then
    has_app_profile=true
    pass "Host app provisioning profile present"

    # Extract and display profile info (requires security command)
    if command -v security &>/dev/null; then
      local profile_name
      profile_name=$(security cms -D -i "$app_profile" 2>/dev/null |
        grep -A1 '<key>Name</key>' | grep '<string>' |
        sed 's/.*<string>\(.*\)<\/string>.*/\1/' | head -1)
      if [[ -n "$profile_name" ]]; then
        info "Profile name: $profile_name"
      fi
    fi
  else
    info "No host app provisioning profile (not needed while the host app claims no restricted entitlement)"
  fi

  # Check extension provisioning profile
  local ext_profile="$app_path/Contents/Extensions/AgentHarborFSKitExtension.appex/Contents/embedded.provisionprofile"
  if [[ -f "$ext_profile" ]]; then
    has_ext_profile=true
    pass "FSKit extension provisioning profile present"

    # Check for FSKit entitlement in profile
    if command -v security &>/dev/null; then
      local ext_profile_ents
      ext_profile_ents=$(security cms -D -i "$ext_profile" 2>/dev/null || true)
      if echo "$ext_profile_ents" | grep -q "com.apple.developer.fskit.fsmodule"; then
        pass "Profile includes fskit.fsmodule entitlement"
      else
        warn "Profile may be missing fskit.fsmodule entitlement"
      fi
    fi
  else
    if [[ -d "$app_path/Contents/Extensions/AgentHarborFSKitExtension.appex" ]]; then
      warn "No FSKit extension provisioning profile"
      info "(Required for production distribution with FSKit entitlements)"
    fi
  fi

  # Summary
  if [[ "$has_app_profile" == true ]] && [[ "$has_ext_profile" == true ]]; then
    info "Both provisioning profiles embedded (production-ready)"
  elif [[ "$has_app_profile" == false ]] && [[ "$has_ext_profile" == false ]]; then
    info "No provisioning profiles (development build)"
  fi
}

# Test: verify_consistent_signing
# Verifies all components are signed with the same identity (required for notarization)
test_consistent_signing() {
  local app_path="$1"
  blue "Checking signing identity consistency..."

  # Get the signing identity of the main app
  local app_team
  app_team=$(codesign -dvv "$app_path" 2>&1 | grep "^TeamIdentifier=" | cut -d= -f2-)

  if [[ -z "$app_team" ]] || [[ "$app_team" == "not set" ]]; then
    warn "App has no Team ID (ad-hoc or development signature)"
    return 0
  fi

  local all_consistent=true

  # Check extension Team ID
  local extension_path="$app_path/Contents/Extensions/AgentHarborFSKitExtension.appex"
  if [[ -d "$extension_path" ]]; then
    local ext_team
    ext_team=$(codesign -dvv "$extension_path" 2>&1 | grep "^TeamIdentifier=" | cut -d= -f2-)
    if [[ "$ext_team" != "$app_team" ]]; then
      fail "Extension Team ID mismatch" "App: $app_team, Extension: $ext_team"
      all_consistent=false
    fi
  fi

  # Check CLI binaries Team ID
  local cli_dir="$app_path/Contents/Resources/cli"
  if [[ -d "$cli_dir" ]]; then
    for binary in "$cli_dir"/*; do
      if [[ -f "$binary" && -x "$binary" ]]; then
        if ! should_verify_cli_code_object "$binary"; then
          info "Skipping non-Mach-O Team ID check: $(basename "$binary")"
          continue
        fi

        local binary_team
        binary_team=$(codesign -dvv "$binary" 2>&1 | grep "^TeamIdentifier=" | cut -d= -f2-)
        if [[ "$binary_team" != "$app_team" ]]; then
          fail "CLI binary Team ID mismatch" "$(basename "$binary"): $binary_team (expected $app_team)"
          all_consistent=false
        fi
      fi
    done
  fi

  if [[ "$all_consistent" == true ]]; then
    pass "All components signed with same Team ID: $app_team"
  fi
}

# -----------------------------------------------------------------------------
# Summary
# -----------------------------------------------------------------------------

print_summary() {
  echo ""
  blue "=========================================="
  blue " Signing Verification Summary"
  blue "=========================================="
  echo ""
  echo "Target: $TARGET_PATH"
  echo ""
  green "Passed: $TESTS_PASSED"

  if [[ $TESTS_FAILED -gt 0 ]]; then
    red "Failed: $TESTS_FAILED"
  else
    echo "Failed: 0"
  fi

  if [[ ${#WARNINGS[@]} -gt 0 ]]; then
    yellow "Warnings: ${#WARNINGS[@]}"
  fi

  if [[ $TESTS_FAILED -gt 0 ]]; then
    echo ""
    red "Failed tests:"
    for test in "${FAILED_TESTS[@]}"; do
      echo "  - $test"
    done
  fi

  if [[ ${#WARNINGS[@]} -gt 0 ]]; then
    echo ""
    yellow "Warnings:"
    for warning in "${WARNINGS[@]}"; do
      echo "  - $warning"
    done
  fi

  echo ""

  if [[ $TESTS_FAILED -eq 0 ]]; then
    green "All verifications passed!"
    if [[ ${#WARNINGS[@]} -gt 0 ]]; then
      yellow "(Review warnings above for potential distribution issues)"
    fi
    return 0
  else
    red "Some verifications failed. See details above."
    echo ""
    echo "Troubleshooting:"
    echo "  - For signature issues: re-sign with correct identity and --timestamp"
    echo "  - For notarization: submit via xcrun notarytool, then xcrun stapler staple"
    echo "  - For Gatekeeper: ensure app is notarized and stapled"
    echo ""
    echo "See: docs/contributors/how-to-set-up-production-code-signing.md"
    return 1
  fi
}

# -----------------------------------------------------------------------------
# Main Entry Point
# -----------------------------------------------------------------------------

main() {
  echo ""
  blue "macOS Code Signing and Notarization Verification"
  blue "================================================="
  echo ""

  check_platform

  # Resolve the app path (handles DMG mounting)
  local app_path
  app_path=$(resolve_app_path "$TARGET_PATH")

  echo "Verifying: $app_path"
  echo ""

  # If input was a DMG, also verify DMG-specific items
  if [[ "$TARGET_PATH" =~ \.dmg$ ]]; then
    test_dmg_signature "$TARGET_PATH"
    echo ""
    test_stapled_ticket "$TARGET_PATH"
    echo ""
  fi

  # Run all verification tests on the app bundle
  test_code_signature "$app_path"
  echo ""
  test_extension_signature "$app_path"
  echo ""
  test_cli_binary_signatures "$app_path"
  echo ""
  test_hardened_runtime "$app_path"
  echo ""
  test_consistent_signing "$app_path"
  echo ""
  test_entitlements "$app_path"
  echo ""
  test_provisioning_profiles "$app_path"
  echo ""

  # If not already checked via DMG, check app directly
  if [[ ! "$TARGET_PATH" =~ \.dmg$ ]]; then
    test_stapled_ticket "$app_path"
    echo ""
  fi

  test_gatekeeper_assessment "$app_path"

  # Print summary and exit with appropriate code
  print_summary
}

main "$@"
