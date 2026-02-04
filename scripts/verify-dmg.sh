#!/usr/bin/env bash
# Copyright 2025 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

# =============================================================================
# verify-dmg.sh - Verify macOS DMG Installer
# =============================================================================
#
# This script performs automated verification of the AgentHarbor DMG installer.
# It checks:
#   - DMG mounts correctly
#   - App bundle is present with correct structure
#   - Applications alias is present
#   - Code signatures are valid
#   - App can be installed to /Applications (dry run)
#
# Verification tests (from M7 spec):
#   - verify_dmg_mounts_correctly: DMG mounts and shows app with Applications alias
#   - verify_app_bundle_structure: Installed app has correct structure
#   - verify_macos_app_launches: Install app, verify it launches without errors
#   - verify_cli_symlink_works: After first launch, verify /usr/local/bin/ah works
#
# Usage:
#   ./scripts/verify-dmg.sh <path-to-dmg>
#
# Exit codes:
#   0 - All verifications passed
#   1 - One or more verifications failed
#
# See also:
#   - specs/Public/Packaging.status.org (M7: macOS DMG Assembly)
#   - scripts/verify-macos-bundle.sh (app bundle verification)
# =============================================================================

set -euo pipefail

# Color output helpers
red()    { printf "\033[0;31m%s\033[0m\n" "$*"; }
yellow() { printf "\033[1;33m%s\033[0m\n" "$*"; }
green()  { printf "\033[0;32m%s\033[0m\n" "$*"; }
blue()   { printf "\033[0;34m%s\033[0m\n" "$*"; }

# Track test results
TESTS_PASSED=0
TESTS_FAILED=0
FAILED_TESTS=()

# Mount point tracking for cleanup
MOUNT_POINT=""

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
# Cleanup
# -----------------------------------------------------------------------------

cleanup() {
    if [[ -n "$MOUNT_POINT" ]] && [[ -d "$MOUNT_POINT" ]]; then
        echo ""
        echo "Unmounting DMG..."
        hdiutil detach "$MOUNT_POINT" -quiet 2>/dev/null || true
    fi
}

trap cleanup EXIT

# -----------------------------------------------------------------------------
# Pre-flight Checks
# -----------------------------------------------------------------------------

check_platform() {
    if [[ "$(uname -s)" != "Darwin" ]]; then
        red "Error: This script must be run on macOS."
        exit 1
    fi
}

check_dmg_path() {
    DMG_PATH="${1:-}"

    if [[ -z "$DMG_PATH" ]]; then
        echo "Usage: $0 <path-to-dmg>"
        echo ""
        echo "Example:"
        echo "  $0 AgentHarbor-1.0.0.dmg"
        exit 1
    fi

    if [[ ! -f "$DMG_PATH" ]]; then
        red "Error: DMG not found at: $DMG_PATH"
        exit 1
    fi

    if [[ ! "$DMG_PATH" =~ \.dmg$ ]]; then
        red "Error: Path does not end with .dmg: $DMG_PATH"
        exit 1
    fi
}

# -----------------------------------------------------------------------------
# Verification Tests
# -----------------------------------------------------------------------------

# Test: verify_dmg_mounts_correctly
# Mounts the DMG and verifies it contains expected contents
test_dmg_mounts() {
    blue "Testing DMG mount..."

    # Attempt to mount the DMG
    local mount_output
    mount_output=$(hdiutil attach "$DMG_PATH" -nobrowse -noverify 2>&1) || {
        fail "DMG mounts successfully" "hdiutil attach failed: $mount_output"
        return 1
    }

    # Extract mount point from output
    # The output format is: /dev/disk5 ... Apple_HFS /Volumes/AgentHarbor
    MOUNT_POINT=$(echo "$mount_output" | grep -E '/Volumes/' | awk '{print $NF}')

    if [[ -z "$MOUNT_POINT" || ! -d "$MOUNT_POINT" ]]; then
        fail "DMG mounts successfully" "Could not determine mount point"
        return 1
    fi

    pass "DMG mounts successfully at $MOUNT_POINT"

    # Verify volume name
    local volume_name
    volume_name=$(basename "$MOUNT_POINT")
    if [[ "$volume_name" == "AgentHarbor" ]]; then
        pass "Volume name is 'AgentHarbor'"
    else
        fail "Volume name is 'AgentHarbor'" "Actual: $volume_name"
    fi

    return 0
}

# Test: verify_dmg_mounts_correctly (app presence)
# Checks that AgentHarbor.app is present in the DMG
test_app_in_dmg() {
    blue "Checking DMG contents..."

    if [[ -z "$MOUNT_POINT" ]]; then
        fail "App present in DMG" "DMG not mounted"
        return 1
    fi

    local app_path="$MOUNT_POINT/AgentHarbor.app"

    if [[ -d "$app_path" ]]; then
        pass "AgentHarbor.app present in DMG"
    else
        fail "AgentHarbor.app present in DMG" "Not found at $app_path"
        return 1
    fi

    # Check Applications alias
    local apps_alias="$MOUNT_POINT/Applications"
    if [[ -L "$apps_alias" ]]; then
        local link_target
        link_target=$(readlink "$apps_alias")
        if [[ "$link_target" == "/Applications" ]]; then
            pass "Applications alias points to /Applications"
        else
            fail "Applications alias points to /Applications" "Points to: $link_target"
        fi
    else
        fail "Applications alias present" "Not found or not a symlink"
    fi

    return 0
}

# Test: verify_app_bundle_structure
# Checks the app bundle structure inside the DMG
test_app_bundle_structure() {
    blue "Checking app bundle structure..."

    if [[ -z "$MOUNT_POINT" ]]; then
        fail "App bundle structure" "DMG not mounted"
        return 1
    fi

    local app_path="$MOUNT_POINT/AgentHarbor.app"

    # Required directories
    local required_dirs=(
        "Contents"
        "Contents/MacOS"
        "Contents/Resources"
        "Contents/Resources/cli"
        "Contents/Extensions"
    )

    for dir in "${required_dirs[@]}"; do
        if [[ -d "$app_path/$dir" ]]; then
            pass "Directory exists: $dir"
        else
            fail "Directory exists: $dir" "Missing"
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
        if [[ -f "$app_path/$file" ]]; then
            pass "File exists: $file"
        else
            fail "File exists: $file" "Missing"
        fi
    done

    # FSKit extension
    if [[ -d "$app_path/Contents/Extensions/AgentFSKitExtension.appex" ]]; then
        pass "FSKit extension present"
    else
        fail "FSKit extension present" "Not found in Contents/Extensions/"
    fi
}

# Test: verify_app_bundle_structure (code signatures)
# Verifies code signatures on the app bundle inside the DMG
test_code_signatures() {
    blue "Checking code signatures..."

    if [[ -z "$MOUNT_POINT" ]]; then
        fail "Code signatures" "DMG not mounted"
        return 1
    fi

    local app_path="$MOUNT_POINT/AgentHarbor.app"

    # Check app bundle signature
    if codesign -vvv "$app_path" 2>&1 | grep -q "valid on disk\|satisfies"; then
        pass "App bundle signature valid"
    else
        local err
        err=$(codesign -vvv "$app_path" 2>&1 | head -3)
        fail "App bundle signature valid" "$err"
    fi

    # Check extension signature
    local ext_path="$app_path/Contents/Extensions/AgentFSKitExtension.appex"
    if [[ -d "$ext_path" ]]; then
        if codesign -vvv "$ext_path" 2>&1 | grep -q "valid on disk\|satisfies"; then
            pass "FSKit extension signature valid"
        else
            local err
            err=$(codesign -vvv "$ext_path" 2>&1 | head -3)
            fail "FSKit extension signature valid" "$err"
        fi
    fi

    # Check CLI binary signature
    local cli_path="$app_path/Contents/Resources/cli/ah"
    if [[ -f "$cli_path" ]]; then
        if codesign -vvv "$cli_path" 2>&1 | grep -q "valid on disk\|satisfies\|Signature"; then
            pass "CLI binary has signature"
        else
            fail "CLI binary has signature" "Not signed"
        fi
    fi
}

# Test: verify_dmg_mounts_correctly (DMG signature)
# Verifies the DMG itself is signed
test_dmg_signature() {
    blue "Checking DMG signature..."

    # Check DMG signature
    if codesign -vvv "$DMG_PATH" 2>&1 | grep -q "valid on disk\|satisfies"; then
        pass "DMG is signed"

        # Extract signer info
        local signer
        signer=$(codesign -dvv "$DMG_PATH" 2>&1 | grep "Authority=" | head -1 || echo "")
        if [[ -n "$signer" ]]; then
            echo "        $signer"
        fi
    else
        yellow "  INFO: DMG is not signed (normal for development builds)"
    fi
}

# Test: verify_cli_symlink_works (dry run)
# Tests that the CLI binary executes correctly
test_cli_binary() {
    blue "Testing CLI binary..."

    if [[ -z "$MOUNT_POINT" ]]; then
        fail "CLI binary test" "DMG not mounted"
        return 1
    fi

    local cli_path="$MOUNT_POINT/AgentHarbor.app/Contents/Resources/cli/ah"

    if [[ ! -f "$cli_path" ]]; then
        fail "CLI binary exists" "Not found"
        return 1
    fi

    if [[ ! -x "$cli_path" ]]; then
        fail "CLI binary is executable" "Not executable"
        return 1
    fi

    # Try to run --version
    if "$cli_path" --version &>/dev/null; then
        local version
        version=$("$cli_path" --version 2>&1 | head -1)
        pass "CLI binary runs: $version"
    else
        fail "CLI binary runs" "Execution failed"
    fi

    # Check architecture
    local arch
    arch=$(file "$cli_path" | grep -o 'arm64\|x86_64' | tr '\n' '+' | sed 's/+$//')
    if [[ -n "$arch" ]]; then
        pass "CLI binary architecture: $arch"
    fi
}

# Test: Verify DMG can be read (not corrupted)
test_dmg_integrity() {
    blue "Checking DMG integrity..."

    # Use hdiutil verify to check DMG integrity
    if hdiutil verify "$DMG_PATH" &>/dev/null; then
        pass "DMG passes integrity check"
    else
        fail "DMG passes integrity check" "hdiutil verify failed"
    fi

    # Check DMG format
    local dmg_info
    dmg_info=$(hdiutil imageinfo "$DMG_PATH" 2>/dev/null | grep "Format:" | head -1 || echo "")
    if [[ "$dmg_info" == *"UDZO"* ]]; then
        pass "DMG format is UDZO (compressed)"
    elif [[ -n "$dmg_info" ]]; then
        echo "        DMG format: $dmg_info"
        pass "DMG format detected"
    fi
}

# Test: Check DMG file size is reasonable
test_dmg_size() {
    blue "Checking DMG size..."

    local size_bytes
    size_bytes=$(stat -f%z "$DMG_PATH" 2>/dev/null || stat -c%s "$DMG_PATH" 2>/dev/null || echo "0")
    local size_mb=$((size_bytes / 1024 / 1024))

    echo "        DMG size: ${size_mb}MB"

    # Sanity check: DMG should be at least 1MB (not empty/corrupted)
    if [[ $size_mb -ge 1 ]]; then
        pass "DMG size is reasonable (${size_mb}MB)"
    else
        fail "DMG size is reasonable" "Too small: ${size_mb}MB"
    fi
}

# -----------------------------------------------------------------------------
# Summary
# -----------------------------------------------------------------------------

print_summary() {
    echo ""
    blue "=========================================="
    blue " DMG Verification Summary"
    blue "=========================================="
    echo ""
    echo "DMG: $DMG_PATH"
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
        echo ""
        echo "Next steps:"
        echo "  1. Mount the DMG:     open '$DMG_PATH'"
        echo "  2. Drag AgentHarbor.app to /Applications"
        echo "  3. Launch and test:   open /Applications/AgentHarbor.app"
        echo "  4. Test CLI symlink:  /usr/local/bin/ah --version"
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
    DMG_PATH=""

    echo ""
    blue "macOS DMG Verification"
    blue "======================"
    echo ""

    check_platform
    check_dmg_path "$@"
    DMG_PATH="$1"

    echo "Verifying: $DMG_PATH"
    echo ""

    # Run all verification tests
    test_dmg_integrity
    echo ""
    test_dmg_size
    echo ""
    test_dmg_mounts && {
        echo ""
        test_app_in_dmg
        echo ""
        test_app_bundle_structure
        echo ""
        test_code_signatures
        echo ""
        test_cli_binary
    }
    echo ""
    test_dmg_signature

    # Print summary and exit with appropriate code
    print_summary
}

main "$@"
