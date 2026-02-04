#!/usr/bin/env bash
# Copyright 2025 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

# =============================================================================
# build-dmg.sh - Create macOS DMG Installer
# =============================================================================
#
# This script creates a DMG installer from a signed AgentHarbor.app bundle.
# The DMG includes drag-to-Applications instructions with a custom background
# and proper icon positioning.
#
# Based on Tailscale's standalone macOS distribution approach:
# - User drags AgentHarbor.app to /Applications
# - FSKit extension activates automatically when the app registers it
# - No .pkg installer required (app manages extension lifecycle at runtime)
#
# Usage:
#   ./scripts/build-dmg.sh [OPTIONS]
#
# Options:
#   --app PATH          Path to AgentHarbor.app bundle (required)
#   --output PATH       Output DMG file path (default: AgentHarbor-<version>.dmg)
#   --sign IDENTITY     Code signing identity for the DMG (optional)
#   --skip-background   Skip applying custom background image
#   --help              Show this help message
#
# Environment Variables:
#   CODESIGN_IDENTITY   Default code signing identity for signing the DMG
#
# Prerequisites:
#   - macOS with hdiutil
#   - Signed AgentHarbor.app bundle (from build-macos-bundle.sh)
#   - Code signing identity (optional, for signing the DMG itself)
#
# See also:
#   - specs/Public/Packaging.status.org (M7: macOS DMG Assembly)
#   - docs/macOS-Build-Pipeline.md
# =============================================================================

set -euo pipefail

# -----------------------------------------------------------------------------
# Configuration and Defaults
# -----------------------------------------------------------------------------

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
PROJECT_ROOT="$(cd "$SCRIPT_DIR/.." && pwd)"

# Default values
APP_PATH=""
OUTPUT_PATH=""
SIGN_IDENTITY="${CODESIGN_IDENTITY:-}"
SKIP_BACKGROUND=false
VOLUME_NAME="AgentHarbor"
TEMP_DIR=""

# DMG appearance configuration
# The background image instructs users to drag the app to Applications
BACKGROUND_IMAGE="$PROJECT_ROOT/packaging/dmg/background.png"
DMG_WINDOW_WIDTH=600
DMG_WINDOW_HEIGHT=400
ICON_SIZE=128
APP_ICON_X=150
APP_ICON_Y=200
APPS_ICON_X=450
APPS_ICON_Y=200

# Color output helpers
red()    { printf "\033[0;31m%s\033[0m\n" "$*"; }
yellow() { printf "\033[1;33m%s\033[0m\n" "$*"; }
green()  { printf "\033[0;32m%s\033[0m\n" "$*"; }
blue()   { printf "\033[0;34m%s\033[0m\n" "$*"; }

# -----------------------------------------------------------------------------
# Usage and Argument Parsing
# -----------------------------------------------------------------------------

usage() {
    cat <<EOF
Usage: $(basename "$0") [OPTIONS]

Create a DMG installer from a signed AgentHarbor.app bundle.

Options:
  --app PATH          Path to AgentHarbor.app bundle (required)
  --output PATH       Output DMG file path (default: AgentHarbor-<version>.dmg)
  --sign IDENTITY     Code signing identity for the DMG
  --skip-background   Skip applying custom background image
  --help              Show this help message

Examples:
  # Create DMG from app bundle
  $(basename "$0") --app AgentHarbor.app

  # Create DMG with custom output path and signing
  $(basename "$0") --app AgentHarbor.app --output dist/AgentHarbor.dmg --sign "\$CODESIGN_IDENTITY"
EOF
    exit 0
}

parse_args() {
    while [[ $# -gt 0 ]]; do
        case $1 in
            --app)
                APP_PATH="$2"
                shift 2
                ;;
            --output)
                OUTPUT_PATH="$2"
                shift 2
                ;;
            --sign)
                SIGN_IDENTITY="$2"
                shift 2
                ;;
            --skip-background)
                SKIP_BACKGROUND=true
                shift
                ;;
            --help|-h)
                usage
                ;;
            *)
                red "Error: Unknown option $1"
                usage
                ;;
        esac
    done
}

# -----------------------------------------------------------------------------
# Platform Checks
# -----------------------------------------------------------------------------

check_platform() {
    if [[ "$(uname -s)" != "Darwin" ]]; then
        red "Error: This script must be run on macOS."
        exit 1
    fi

    # Verify hdiutil is available
    if ! command -v hdiutil &>/dev/null; then
        red "Error: hdiutil not found. This script requires macOS."
        exit 1
    fi
}

check_app_bundle() {
    if [[ -z "$APP_PATH" ]]; then
        red "Error: --app is required. Specify the path to AgentHarbor.app"
        usage
    fi

    if [[ ! -d "$APP_PATH" ]]; then
        red "Error: App bundle not found at: $APP_PATH"
        exit 1
    fi

    if [[ ! "$APP_PATH" =~ \.app$ ]]; then
        red "Error: Path does not end with .app: $APP_PATH"
        exit 1
    fi

    # Verify the bundle has the minimum required structure
    if [[ ! -f "$APP_PATH/Contents/Info.plist" ]]; then
        red "Error: Invalid app bundle - missing Contents/Info.plist"
        exit 1
    fi

    if [[ ! -f "$APP_PATH/Contents/MacOS/AgentHarbor" ]]; then
        red "Error: Invalid app bundle - missing Contents/MacOS/AgentHarbor"
        exit 1
    fi
}

# -----------------------------------------------------------------------------
# Extract App Version
# -----------------------------------------------------------------------------

get_app_version() {
    local info_plist="$APP_PATH/Contents/Info.plist"
    local version

    # Try to extract CFBundleShortVersionString
    version=$(/usr/libexec/PlistBuddy -c "Print :CFBundleShortVersionString" "$info_plist" 2>/dev/null || echo "")

    if [[ -z "$version" ]]; then
        # Fall back to CFBundleVersion
        version=$(/usr/libexec/PlistBuddy -c "Print :CFBundleVersion" "$info_plist" 2>/dev/null || echo "")
    fi

    if [[ -z "$version" ]]; then
        # Default if no version found
        version="0.0.0"
        yellow "Warning: Could not extract version from Info.plist, using $version"
    fi

    echo "$version"
}

# -----------------------------------------------------------------------------
# Cleanup
# -----------------------------------------------------------------------------

cleanup() {
    if [[ -n "$TEMP_DIR" && -d "$TEMP_DIR" ]]; then
        echo "Cleaning up temporary directory..."
        rm -rf "$TEMP_DIR"
    fi

    # Ensure any mounted volumes are detached
    if hdiutil info 2>/dev/null | grep -q "/Volumes/$VOLUME_NAME"; then
        hdiutil detach "/Volumes/$VOLUME_NAME" -quiet 2>/dev/null || true
    fi
}

trap cleanup EXIT

# -----------------------------------------------------------------------------
# DMG Creation
# -----------------------------------------------------------------------------

create_dmg_staging() {
    blue "Creating DMG staging area..."

    TEMP_DIR=$(mktemp -d)
    STAGING_DIR="$TEMP_DIR/staging"
    mkdir -p "$STAGING_DIR"

    # Copy the app bundle to staging
    echo "Copying AgentHarbor.app to staging..."
    cp -R "$APP_PATH" "$STAGING_DIR/"

    # Create Applications symlink for drag-and-drop installation
    echo "Creating Applications symlink..."
    ln -s /Applications "$STAGING_DIR/Applications"

    # Copy background image if it exists and not skipped
    if ! $SKIP_BACKGROUND && [[ -f "$BACKGROUND_IMAGE" ]]; then
        echo "Copying background image..."
        mkdir -p "$STAGING_DIR/.background"
        cp "$BACKGROUND_IMAGE" "$STAGING_DIR/.background/background.png"
    fi

    green "  Staging area ready"
}

create_raw_dmg() {
    blue "Creating raw DMG..."

    RAW_DMG="$TEMP_DIR/AgentHarbor-raw.dmg"

    # Create a read-write DMG from the staging folder
    # We use UDRW (read-write) initially so we can customize it,
    # then convert to UDZO (compressed, read-only) at the end
    hdiutil create \
        -volname "$VOLUME_NAME" \
        -srcfolder "$STAGING_DIR" \
        -ov \
        -format UDRW \
        "$RAW_DMG"

    green "  Raw DMG created"
}

apply_dmg_styling() {
    if $SKIP_BACKGROUND; then
        yellow "Skipping DMG styling (--skip-background)"
        return 0
    fi

    blue "Applying DMG window styling..."

    # Mount the DMG
    MOUNT_POINT="/Volumes/$VOLUME_NAME"

    # Detach any existing mount with the same name
    if [[ -d "$MOUNT_POINT" ]]; then
        hdiutil detach "$MOUNT_POINT" -quiet 2>/dev/null || true
        sleep 1
    fi

    # Mount the raw DMG as read-write
    hdiutil attach "$RAW_DMG" -readwrite -noverify -noautoopen -mountpoint "$MOUNT_POINT"

    # Allow time for the mount to stabilize
    sleep 2

    # Apply custom window settings using AppleScript
    # This sets the window size, icon positions, and background
    # Note: This requires GUI access and may not work in headless CI
    if [[ -f "$MOUNT_POINT/.background/background.png" ]]; then
        echo "Configuring Finder window appearance..."

        osascript <<EOF || yellow "Warning: AppleScript styling failed (may require GUI access)"
tell application "Finder"
    tell disk "$VOLUME_NAME"
        open
        set current view of container window to icon view
        set toolbar visible of container window to false
        set statusbar visible of container window to false
        set the bounds of container window to {100, 100, $((100 + DMG_WINDOW_WIDTH)), $((100 + DMG_WINDOW_HEIGHT))}
        set theViewOptions to the icon view options of container window
        set arrangement of theViewOptions to not arranged
        set icon size of theViewOptions to $ICON_SIZE
        set background picture of theViewOptions to file ".background:background.png"
        set position of item "AgentHarbor.app" of container window to {$APP_ICON_X, $APP_ICON_Y}
        set position of item "Applications" of container window to {$APPS_ICON_X, $APPS_ICON_Y}
        update without registering applications
        close
    end tell
end tell
EOF
    else
        echo "No background image found, using default styling..."

        osascript <<EOF || yellow "Warning: AppleScript styling failed (may require GUI access)"
tell application "Finder"
    tell disk "$VOLUME_NAME"
        open
        set current view of container window to icon view
        set toolbar visible of container window to false
        set statusbar visible of container window to false
        set the bounds of container window to {100, 100, $((100 + DMG_WINDOW_WIDTH)), $((100 + DMG_WINDOW_HEIGHT))}
        set theViewOptions to the icon view options of container window
        set arrangement of theViewOptions to not arranged
        set icon size of theViewOptions to $ICON_SIZE
        set position of item "AgentHarbor.app" of container window to {$APP_ICON_X, $APP_ICON_Y}
        set position of item "Applications" of container window to {$APPS_ICON_X, $APPS_ICON_Y}
        update without registering applications
        close
    end tell
end tell
EOF
    fi

    # Ensure Finder updates are flushed
    sync
    sleep 2

    # Detach the DMG
    hdiutil detach "$MOUNT_POINT" -quiet

    green "  DMG styling applied"
}

create_final_dmg() {
    blue "Creating final compressed DMG..."

    # Convert to compressed read-only format
    # UDZO = UDIF zlib-compressed image (good balance of compression and compatibility)
    hdiutil convert "$RAW_DMG" \
        -format UDZO \
        -imagekey zlib-level=9 \
        -o "$OUTPUT_PATH"

    # Remove the .dmg extension that hdiutil adds if OUTPUT_PATH already has it
    if [[ "$OUTPUT_PATH" != *.dmg ]] && [[ -f "${OUTPUT_PATH}.dmg" ]]; then
        mv "${OUTPUT_PATH}.dmg" "$OUTPUT_PATH"
    fi

    green "  Final DMG created: $OUTPUT_PATH"
}

sign_dmg() {
    if [[ -z "$SIGN_IDENTITY" ]]; then
        yellow "Skipping DMG signing (no identity specified)"
        return 0
    fi

    blue "Signing DMG..."

    codesign --sign "$SIGN_IDENTITY" \
        --timestamp \
        "$OUTPUT_PATH"

    # Verify signature
    if codesign -vvv "$OUTPUT_PATH" 2>&1 | grep -q "valid on disk\|satisfies"; then
        green "  DMG signed and verified"
    else
        yellow "Warning: DMG signature verification returned unexpected output"
        codesign -vvv "$OUTPUT_PATH" 2>&1 | head -5
    fi
}

# -----------------------------------------------------------------------------
# Summary Output
# -----------------------------------------------------------------------------

print_summary() {
    echo ""
    green "=========================================="
    green " DMG Creation Complete"
    green "=========================================="
    echo ""
    echo "Output: $OUTPUT_PATH"
    echo "Size:   $(du -h "$OUTPUT_PATH" | cut -f1)"
    echo ""

    if [[ -n "$SIGN_IDENTITY" ]]; then
        echo "Signed: Yes"
    else
        echo "Signed: No (use --sign to sign the DMG)"
    fi

    echo ""
    echo "To test:"
    echo "  1. Open the DMG: open '$OUTPUT_PATH'"
    echo "  2. Drag AgentHarbor.app to Applications"
    echo "  3. Launch from Applications"
    echo ""
    echo "To verify:"
    echo "  ./scripts/verify-dmg.sh '$OUTPUT_PATH'"
    echo ""
}

# -----------------------------------------------------------------------------
# Main Entry Point
# -----------------------------------------------------------------------------

main() {
    echo ""
    blue "macOS DMG Creation Script"
    blue "========================="
    echo ""

    # Parse command-line arguments
    parse_args "$@"

    # Perform pre-flight checks
    check_platform
    check_app_bundle

    # Extract version and set default output path
    APP_VERSION=$(get_app_version)
    if [[ -z "$OUTPUT_PATH" ]]; then
        OUTPUT_PATH="AgentHarbor-${APP_VERSION}.dmg"
    fi

    echo "Configuration:"
    echo "  App bundle:    $APP_PATH"
    echo "  Version:       $APP_VERSION"
    echo "  Output:        $OUTPUT_PATH"
    echo "  Sign identity: ${SIGN_IDENTITY:-(none)}"
    echo ""

    # Execute DMG creation steps
    create_dmg_staging
    create_raw_dmg
    apply_dmg_styling
    create_final_dmg
    sign_dmg

    # Print summary
    print_summary
}

# Run main with all arguments
main "$@"
