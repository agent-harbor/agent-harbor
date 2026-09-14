#!/usr/bin/env bash
# Copyright 2025 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

# =============================================================================
# build-macos-bundle.sh - macOS App Bundle Orchestration Script
# =============================================================================
#
# This script orchestrates the complete build pipeline for the AgentHarbor macOS
# app bundle. It ties together multiple build systems (Cargo, yarn, SwiftPM/xcodebuild)
# into a single command suitable for CI and local development.
#
# The build process follows Apple's inside-out code signing requirements:
#   1. Build CLI binaries (ah, ah-fs-snapshots-daemon)
#   2. Build webui static files
#   3. Build AgentHarborFSKitExtension.appex
#   4. Build AgentHarbor.app host application
#   5. Assemble app bundle (copy CLI binaries to Resources/cli/)
#   6. Sign extension FIRST, then host app (inside-out signing)
#
# Usage:
#   ./scripts/build-macos-bundle.sh [OPTIONS]
#
# Options:
#   --arch ARCH         Target architecture: aarch64 (default), x86_64, or universal
#   --sign IDENTITY     Code signing identity (SHA-1 or name). Default: $CODESIGN_IDENTITY
#   --release           Build in release mode (default: debug)
#   --skip-webui        Skip webui build (use existing dist/)
#   --skip-cli          Skip CLI binary build (use existing binaries)
#   --output-dir DIR    Custom output directory (default: based on config)
#   --help              Show this help message
#
# Environment Variables:
#   CODESIGN_IDENTITY           Default code signing identity (SHA-1 or full name)
#                               For local dev: Apple Development certificate SHA-1
#                               For CI/prod: "Developer ID Application: Company (TEAMID)"
#   APPLE_DEVELOPMENT_TEAM      Apple Developer Team ID (default: 22N368X833)
#   (WebUI embedding is by compile-time rust-embed of webui/app/dist/client/,
#    not via an env var — see the [2/6] CLI build step below.)
#   PROVISION_PROFILE_APP       Path to host app provisioning profile (.provisionprofile)
#                               If set, embeds at Contents/embedded.provisionprofile
#   PROVISION_PROFILE_EXTENSION Path to FSKit extension provisioning profile (.provisionprofile)
#                               If set, embeds at Contents/Extensions/AgentHarborFSKitExtension.appex/Contents/embedded.provisionprofile
#
# Signing Modes:
#   - Apple Development: Used for local development (requires SIP disabled for FSKit)
#   - Developer ID Application: Used for production distribution (requires notarization)
#
# The script auto-detects the certificate type and adjusts behavior accordingly.
# Developer ID signing enables stricter verification in the verification script.
#
# See docs/macOS-Build-Pipeline.md for detailed documentation.
# See docs/contributors/how-to-set-up-production-code-signing.md for CI setup.
# =============================================================================

set -euo pipefail

# -----------------------------------------------------------------------------
# Configuration and Defaults
# -----------------------------------------------------------------------------

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
PROJECT_ROOT="$(cd "$SCRIPT_DIR/.." && pwd)"

# Default values
ARCH="aarch64"
SIGN_IDENTITY="${CODESIGN_IDENTITY:-}"
BUILD_CONFIG="debug"
SKIP_WEBUI=false
SKIP_CLI=false
OUTPUT_DIR=""

# Apple team configuration (from Justfile)
APPLE_DEVELOPMENT_TEAM="${APPLE_DEVELOPMENT_TEAM:-22N368X833}"

# Provisioning profile paths (optional - for production builds)
PROVISION_PROFILE_APP="${PROVISION_PROFILE_APP:-}"
PROVISION_PROFILE_EXTENSION="${PROVISION_PROFILE_EXTENSION:-}"

# Color output helpers
red() { printf "\033[0;31m%s\033[0m\n" "$*"; }
yellow() { printf "\033[1;33m%s\033[0m\n" "$*"; }
green() { printf "\033[0;32m%s\033[0m\n" "$*"; }
blue() { printf "\033[0;34m%s\033[0m\n" "$*"; }

# -----------------------------------------------------------------------------
# Usage and Argument Parsing
# -----------------------------------------------------------------------------

usage() {
  sed -n '3,42p' "$0" | sed 's/^# \?//'
  exit 0
}

parse_args() {
  while [[ $# -gt 0 ]]; do
    case $1 in
    --arch)
      ARCH="$2"
      if [[ "$ARCH" != "aarch64" && "$ARCH" != "x86_64" && "$ARCH" != "universal" ]]; then
        red "Error: --arch must be 'aarch64', 'x86_64', or 'universal'"
        exit 1
      fi
      shift 2
      ;;
    --sign)
      SIGN_IDENTITY="$2"
      shift 2
      ;;
    --release)
      BUILD_CONFIG="release"
      shift
      ;;
    --skip-webui)
      SKIP_WEBUI=true
      shift
      ;;
    --skip-cli)
      SKIP_CLI=true
      shift
      ;;
    --output-dir)
      OUTPUT_DIR="$2"
      shift 2
      ;;
    --help | -h)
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
    echo "The macOS app bundle build requires:"
    echo "  - Xcode command-line tools"
    echo "  - Swift toolchain"
    echo "  - Code signing certificates"
    exit 1
  fi

  # Check for required tools
  local missing_tools=()

  if ! command -v swift &>/dev/null; then
    missing_tools+=("swift (install Xcode or Xcode Command Line Tools)")
  fi

  if ! command -v codesign &>/dev/null; then
    missing_tools+=("codesign (part of Xcode Command Line Tools)")
  fi

  if ! command -v cargo &>/dev/null; then
    missing_tools+=("cargo (install Rust toolchain)")
  fi

  if ! command -v yarn &>/dev/null; then
    missing_tools+=("yarn (install via npm or brew)")
  fi

  if [[ ${#missing_tools[@]} -gt 0 ]]; then
    red "Error: Missing required tools:"
    for tool in "${missing_tools[@]}"; do
      echo "  - $tool"
    done
    exit 1
  fi
}

check_signing_identity() {
  if [[ -z "$SIGN_IDENTITY" ]]; then
    red "Error: No code signing identity specified."
    echo ""
    echo "Set the identity via one of these methods:"
    echo "  1. Run 'just user-setup' to auto-detect your certificate"
    echo "  2. Set CODESIGN_IDENTITY environment variable"
    echo "  3. Pass --sign <identity> to this script"
    echo ""
    echo "See docs/contributors/how-to-set-up-code-signing-for-fskit-development.md"
    exit 1
  fi

  # Verify the identity exists in the keychain
  if ! security find-identity -v -p codesigning 2>/dev/null | grep -q "$SIGN_IDENTITY"; then
    yellow "Warning: Could not verify signing identity '$SIGN_IDENTITY' in keychain."
    yellow "Build will continue, but signing may fail."
  fi

  # Detect certificate type for informational purposes
  # This helps users understand which signing mode is being used
  detect_signing_mode
}

# Detect whether we're using Developer ID (production) or Apple Development (local) signing.
# This affects how the bundle should be verified and whether notarization is expected.
detect_signing_mode() {
  IS_DEVELOPER_ID=false

  # Check if the identity string contains "Developer ID"
  if [[ "$SIGN_IDENTITY" =~ "Developer ID" ]]; then
    IS_DEVELOPER_ID=true
    green "  Signing mode: Developer ID (production distribution)"
    return
  fi

  # If it's a SHA-1 fingerprint, look up the certificate name
  if [[ "$SIGN_IDENTITY" =~ ^[0-9A-Fa-f]{40}$ ]]; then
    local cert_info
    cert_info=$(security find-identity -v -p codesigning 2>/dev/null | grep "$SIGN_IDENTITY" || true)

    if echo "$cert_info" | grep -q "Developer ID Application"; then
      IS_DEVELOPER_ID=true
      green "  Signing mode: Developer ID (production distribution)"
    elif echo "$cert_info" | grep -q "Apple Development"; then
      yellow "  Signing mode: Apple Development (local development only)"
    else
      yellow "  Signing mode: Unknown certificate type"
    fi
  else
    # Assume it's a name string, check if it contains Developer ID
    if security find-identity -v -p codesigning 2>/dev/null | grep -q "Developer ID.*$SIGN_IDENTITY"; then
      IS_DEVELOPER_ID=true
      green "  Signing mode: Developer ID (production distribution)"
    else
      yellow "  Signing mode: Apple Development (local development only)"
    fi
  fi
}

# -----------------------------------------------------------------------------
# Path Configuration
# -----------------------------------------------------------------------------

configure_paths() {
  # Determine Rust target triple
  case "$ARCH" in
  aarch64)
    RUST_TARGET="aarch64-apple-darwin"
    SWIFT_ARCH="arm64"
    ;;
  x86_64)
    RUST_TARGET="x86_64-apple-darwin"
    SWIFT_ARCH="x86_64"
    ;;
  universal)
    # Universal builds require both architectures
    RUST_TARGET_ARM="aarch64-apple-darwin"
    RUST_TARGET_X86="x86_64-apple-darwin"
    SWIFT_ARCH="arm64 x86_64"
    ;;
  esac

  # Build output directories
  SWIFT_BUILD_DIR="$PROJECT_ROOT/apps/macos/AgentHarbor/.build"
  CARGO_TARGET_DIR="$PROJECT_ROOT/target"

  # Configure output path based on architecture and config
  if [[ -z "$OUTPUT_DIR" ]]; then
    if [[ "$ARCH" == "universal" ]]; then
      OUTPUT_DIR="$SWIFT_BUILD_DIR/apple-macosx/$BUILD_CONFIG"
    else
      OUTPUT_DIR="$SWIFT_BUILD_DIR/${SWIFT_ARCH}-apple-macosx/$BUILD_CONFIG"
    fi
  fi

  APP_BUNDLE="$OUTPUT_DIR/AgentHarbor.app"

  # Source paths
  FSKIT_EXTENSION_SRC="$PROJECT_ROOT/adapters/macos/xcode/AgentHarborFSKitExtension/AgentHarborFSKitExtension.appex"
  FSKIT_ENTITLEMENTS="$PROJECT_ROOT/adapters/macos/xcode/AgentHarborFSKitExtension/AgentHarborFSKitExtension/AgentHarborFSKitExtension.entitlements"
  HOST_ENTITLEMENTS="$PROJECT_ROOT/apps/macos/AgentHarbor/AgentHarbor/AgentHarbor.entitlements"
  INFO_PLIST_TEMPLATE="$PROJECT_ROOT/apps/macos/AgentHarbor/AgentHarbor/Info.plist"
  WEBUI_DIST="$PROJECT_ROOT/webui/app/dist/client"
}

# -----------------------------------------------------------------------------
# Build Steps
# -----------------------------------------------------------------------------

step_build_webui() {
  if $SKIP_WEBUI; then
    yellow "Skipping webui build (--skip-webui)"
    return 0
  fi

  blue "[1/6] Building webui static files..."

  cd "$PROJECT_ROOT/webui/app"

  # Install dependencies if needed
  if [[ ! -d "node_modules" ]]; then
    echo "Installing yarn dependencies..."
    yarn install
  fi

  # Build the webui in CSR (Client-Side Rendering) mode.
  # The CSR build is required for embedding into the Electron app and CLI.
  # This creates static HTML/JS/CSS that can be served without a Node.js backend.
  # The output goes to dist/client/ which is embedded into the ah binary.
  echo "Building CSR bundle..."
  ./scripts/build-csr.sh

  if [[ ! -d "$WEBUI_DIST" ]]; then
    red "Error: webui build did not produce expected output at $WEBUI_DIST"
    red "Expected: $WEBUI_DIST"
    red "Hint: The CSR build script should create this directory."
    exit 1
  fi

  green "  Webui (CSR) built successfully"
}

step_build_cli_binaries() {
  if $SKIP_CLI; then
    yellow "Skipping CLI binary build (--skip-cli)"
    return 0
  fi

  blue "[2/6] Building CLI binaries (ah, ah-fs-snapshots-daemon)..."

  cd "$PROJECT_ROOT"

  # NOTE: the WebUI embed is NOT controlled by an env var. rust-embed
  # (crates/ah-rest-server/src/webui_assets.rs) embeds the hardcoded path
  # webui/app/dist/client/ at compile time; the CSR build (run earlier in this
  # script / via `just electron-build-webui`) populates that path. The former
  # `export WEBUI_EMBED_DIR=...` here was a no-op (read nowhere in the Rust
  # sources) and has been removed to avoid implying it controls embedding.

  local cargo_profile
  if [[ "$BUILD_CONFIG" == "release" ]]; then
    cargo_profile="--release"
  else
    cargo_profile=""
  fi

  local profile_dir
  if [[ "$BUILD_CONFIG" == "release" ]]; then
    profile_dir="release"
  else
    profile_dir="debug"
  fi

  if [[ "$ARCH" == "universal" ]]; then
    # Build for both architectures
    echo "Building for aarch64-apple-darwin..."
    cargo build $cargo_profile --target "$RUST_TARGET_ARM" --package ah-cli --package ah-fs-snapshots-daemon

    echo "Building for x86_64-apple-darwin..."
    cargo build $cargo_profile --target "$RUST_TARGET_X86" --package ah-cli --package ah-fs-snapshots-daemon

    echo "Fixing /nix/store dylib references..."
    "$SCRIPT_DIR/fix-macos-nix-refs.sh" \
      "$CARGO_TARGET_DIR/$RUST_TARGET_ARM/$profile_dir/ah" \
      "$CARGO_TARGET_DIR/$RUST_TARGET_ARM/$profile_dir/ah-fs-snapshots-daemon" \
      "$CARGO_TARGET_DIR/$RUST_TARGET_X86/$profile_dir/ah" \
      "$CARGO_TARGET_DIR/$RUST_TARGET_X86/$profile_dir/ah-fs-snapshots-daemon"

    green "  CLI binaries built for both architectures"
  else
    echo "Building for $RUST_TARGET..."
    cargo build $cargo_profile --target "$RUST_TARGET" --package ah-cli --package ah-fs-snapshots-daemon

    echo "Fixing /nix/store dylib references..."
    "$SCRIPT_DIR/fix-macos-nix-refs.sh" \
      "$CARGO_TARGET_DIR/$RUST_TARGET/$profile_dir/ah" \
      "$CARGO_TARGET_DIR/$RUST_TARGET/$profile_dir/ah-fs-snapshots-daemon"

    green "  CLI binaries built successfully"
  fi
}

step_build_fskit_extension() {
  blue "[3/6] Building AgentHarborFSKitExtension..."

  cd "$PROJECT_ROOT"

  # The extension is built as part of the adapters/macos build
  # Use the existing just target which handles the Rust FFI library build
  if [[ "$BUILD_CONFIG" == "release" ]]; then
    just build-agentharborfs-extension-release
  else
    just build-agentharborfs-extension-debug
  fi

  if [[ ! -d "$FSKIT_EXTENSION_SRC" ]]; then
    red "Error: FSKit extension not found at $FSKIT_EXTENSION_SRC"
    red "Expected AgentHarborFSKitExtension.appex to be built by 'just build-agentharborfs-extension-*'"
    exit 1
  fi

  green "  FSKit extension built successfully"
}

step_build_host_app() {
  blue "[4/6] Building AgentHarbor host application..."

  cd "$PROJECT_ROOT/apps/macos/AgentHarbor"

  local swift_config
  if [[ "$BUILD_CONFIG" == "release" ]]; then
    swift_config="release"
  else
    swift_config="debug"
  fi

  # Build with Swift Package Manager
  swift build --configuration "$swift_config"

  green "  Host application built successfully"
}

step_assemble_bundle() {
  blue "[5/6] Assembling app bundle..."

  # Create bundle directory structure
  mkdir -p "$APP_BUNDLE/Contents/MacOS"
  mkdir -p "$APP_BUNDLE/Contents/Resources/cli"
  mkdir -p "$APP_BUNDLE/Contents/Extensions"

  # Copy the main executable
  local swift_build_config
  if [[ "$BUILD_CONFIG" == "release" ]]; then
    swift_build_config="release"
  else
    swift_build_config="debug"
  fi

  # Determine the Swift build output path
  local swift_products_dir
  if [[ "$ARCH" == "universal" ]]; then
    swift_products_dir="$SWIFT_BUILD_DIR/apple-macosx/$swift_build_config"
  else
    swift_products_dir="$SWIFT_BUILD_DIR/${SWIFT_ARCH}-apple-macosx/$swift_build_config"
  fi

  echo "Copying AgentHarbor executable..."
  cp "$swift_products_dir/AgentHarbor" "$APP_BUNDLE/Contents/MacOS/"

  # Copy CLI binaries
  echo "Copying CLI binaries to Resources/cli/..."
  local cargo_config_dir
  if [[ "$BUILD_CONFIG" == "release" ]]; then
    cargo_config_dir="release"
  else
    cargo_config_dir="debug"
  fi

  if [[ "$ARCH" == "universal" ]]; then
    # Create universal binaries using lipo
    echo "Creating universal CLI binaries..."

    lipo -create \
      "$CARGO_TARGET_DIR/$RUST_TARGET_ARM/$cargo_config_dir/ah" \
      "$CARGO_TARGET_DIR/$RUST_TARGET_X86/$cargo_config_dir/ah" \
      -output "$APP_BUNDLE/Contents/Resources/cli/ah"

    lipo -create \
      "$CARGO_TARGET_DIR/$RUST_TARGET_ARM/$cargo_config_dir/ah-fs-snapshots-daemon" \
      "$CARGO_TARGET_DIR/$RUST_TARGET_X86/$cargo_config_dir/ah-fs-snapshots-daemon" \
      -output "$APP_BUNDLE/Contents/Resources/cli/ah-fs-snapshots-daemon"
  else
    cp "$CARGO_TARGET_DIR/$RUST_TARGET/$cargo_config_dir/ah" "$APP_BUNDLE/Contents/Resources/cli/"
    cp "$CARGO_TARGET_DIR/$RUST_TARGET/$cargo_config_dir/ah-fs-snapshots-daemon" "$APP_BUNDLE/Contents/Resources/cli/"
  fi

  # Make CLI binaries executable
  chmod +x "$APP_BUNDLE/Contents/Resources/cli/ah"
  chmod +x "$APP_BUNDLE/Contents/Resources/cli/ah-fs-snapshots-daemon"

  # Copy FSKit extension
  echo "Copying FSKit extension to Extensions/..."
  cp -R "$FSKIT_EXTENSION_SRC" "$APP_BUNDLE/Contents/Extensions/"

  # Process and copy Info.plist
  echo "Processing Info.plist..."
  sed -e 's/\$(EXECUTABLE_NAME)/AgentHarbor/g' \
    -e 's/\$(PRODUCT_NAME)/AgentHarbor/g' \
    -e 's/\$(MACOSX_DEPLOYMENT_TARGET)/15.4/g' \
    "$INFO_PLIST_TEMPLATE" >"$APP_BUNDLE/Contents/Info.plist"

  # Embed provisioning profiles if provided
  # For production distribution, provisioning profiles must be embedded at specific
  # locations within the bundle. These profiles link the code signing identity to
  # the entitlements approved by Apple.
  # Reference: https://developer.apple.com/documentation/technotes/tn3125-inside-code-signing-provisioning-profiles
  embed_provisioning_profiles

  green "  App bundle assembled successfully"
}

# -----------------------------------------------------------------------------
# Provisioning Profile Embedding
# -----------------------------------------------------------------------------

# Embed provisioning profiles into the app bundle if provided via environment variables.
# This is required for production distribution with Developer ID when using restricted
# entitlements like system-extension.install or fskit.fsmodule.
#
# The profiles must be placed at:
#   - Host app: Contents/embedded.provisionprofile
#   - Extension: Contents/Extensions/<name>.appex/Contents/embedded.provisionprofile
#
# If profiles are not provided, this function does nothing (for development builds).
embed_provisioning_profiles() {
  local embedded_any=false

  # Embed host app provisioning profile
  if [[ -n "$PROVISION_PROFILE_APP" ]]; then
    if [[ -f "$PROVISION_PROFILE_APP" ]]; then
      echo "Embedding host app provisioning profile..."
      cp "$PROVISION_PROFILE_APP" "$APP_BUNDLE/Contents/embedded.provisionprofile"
      embedded_any=true
      green "  Embedded: Contents/embedded.provisionprofile"
    else
      yellow "Warning: PROVISION_PROFILE_APP set but file not found: $PROVISION_PROFILE_APP"
    fi
  fi

  # Embed extension provisioning profile
  if [[ -n "$PROVISION_PROFILE_EXTENSION" ]]; then
    if [[ -f "$PROVISION_PROFILE_EXTENSION" ]]; then
      echo "Embedding FSKit extension provisioning profile..."
      local ext_contents="$APP_BUNDLE/Contents/Extensions/AgentHarborFSKitExtension.appex/Contents"
      if [[ -d "$ext_contents" ]]; then
        cp "$PROVISION_PROFILE_EXTENSION" "$ext_contents/embedded.provisionprofile"
        embedded_any=true
        green "  Embedded: Contents/Extensions/AgentHarborFSKitExtension.appex/Contents/embedded.provisionprofile"
      else
        yellow "Warning: Extension Contents directory not found: $ext_contents"
      fi
    else
      yellow "Warning: PROVISION_PROFILE_EXTENSION set but file not found: $PROVISION_PROFILE_EXTENSION"
    fi
  fi

  # Informational message for development builds
  if [[ "$embedded_any" == false ]]; then
    if [[ "$IS_DEVELOPER_ID" == true ]]; then
      yellow "  Note: No provisioning profiles embedded."
      yellow "        For production distribution, set PROVISION_PROFILE_APP and PROVISION_PROFILE_EXTENSION."
    else
      echo "  Skipping provisioning profiles (development build)"
    fi
  fi
}

step_code_sign() {
  blue "[6/6] Code signing (inside-out order)..."

  # Apple's inside-out signing requirement (TN2206):
  # Sign nested bundles and executables first, then the containing bundle.
  # Reference: https://developer.apple.com/library/archive/technotes/tn2206/_index.html

  # Determine timestamp flag based on signing mode.
  # Timestamps are required for notarization (Developer ID) but optional for development.
  # Skipping timestamps for dev builds avoids intermittent failures when Apple's
  # timestamp server is slow or unreachable.
  local timestamp_flag=""
  if [[ "$IS_DEVELOPER_ID" == true ]]; then
    timestamp_flag="--timestamp"
  else
    echo "  (Skipping timestamps for development build)"
  fi

  # Helper function to sign with retry for timestamp server failures.
  # Apple's timestamp server can be intermittently slow or unreachable.
  # Retries up to 3 times with 2-second delays between attempts.
  sign_with_retry() {
    local target="$1"
    local entitlements="${2:-}"
    local max_retries=3
    local retry_delay=2

    local entitlements_flag=""
    if [[ -n "$entitlements" ]]; then
      entitlements_flag="--entitlements $entitlements"
    fi

    for ((attempt = 1; attempt <= max_retries; attempt++)); do
      if codesign --force --sign "$SIGN_IDENTITY" \
        $entitlements_flag \
        $timestamp_flag \
        --options runtime \
        "$target" 2>&1; then
        return 0
      fi

      if [[ $attempt -lt $max_retries ]]; then
        yellow "    Signing failed (attempt $attempt/$max_retries), retrying in ${retry_delay}s..."
        sleep $retry_delay
      fi
    done

    red "Error: Failed to sign after $max_retries attempts: $target"
    return 1
  }

  # Step 1: Sign CLI binaries in Resources/cli/
  # These are standalone executables that need hardened runtime for notarization.
  echo "Signing CLI binaries..."
  for binary in "$APP_BUNDLE/Contents/Resources/cli/"*; do
    if [[ -f "$binary" && -x "$binary" ]]; then
      echo "  Signing: $(basename "$binary")"
      if ! sign_with_retry "$binary"; then
        exit 1
      fi

      # Verify immediately after signing
      if ! codesign --verify --strict "$binary" 2>&1; then
        red "Error: Failed to verify $(basename "$binary")"
        exit 1
      fi
    fi
  done

  # Step 2: Sign any frameworks or dylibs if present
  # (Currently not used, but included for future extensibility)
  if [[ -d "$APP_BUNDLE/Contents/Frameworks" ]]; then
    echo "Signing frameworks..."
    find "$APP_BUNDLE/Contents/Frameworks" -type f \( -name "*.dylib" -o -name "*.framework" \) | while read -r framework; do
      echo "  Signing: $(basename "$framework")"
      if ! sign_with_retry "$framework"; then
        exit 1
      fi
    done
  fi

  # Step 3: Sign the FSKit extension (MUST be signed before host app)
  # The extension has its own entitlements file that includes FSKit capabilities.
  echo "Signing FSKit extension..."
  if ! sign_with_retry "$APP_BUNDLE/Contents/Extensions/AgentHarborFSKitExtension.appex" "$FSKIT_ENTITLEMENTS"; then
    exit 1
  fi

  # Verify extension signature with strict validation
  echo "  Verifying extension signature..."
  if ! codesign --verify --deep --strict "$APP_BUNDLE/Contents/Extensions/AgentHarborFSKitExtension.appex" 2>&1; then
    red "Error: FSKit extension signature verification failed"
    exit 1
  fi

  # Step 4: Sign the host app bundle (last, contains everything else)
  # The host app entitlements include system-extension.install capability.
  echo "Signing host application..."
  if ! sign_with_retry "$APP_BUNDLE" "$HOST_ENTITLEMENTS"; then
    exit 1
  fi

  # Verify final bundle signature with deep validation
  echo "  Verifying app bundle signature..."
  if ! codesign --verify --deep --strict "$APP_BUNDLE" 2>&1; then
    red "Error: App bundle signature verification failed"
    exit 1
  fi

  green "  Code signing completed successfully"

  # Print signing summary
  echo ""
  echo "Signed components:"
  echo "  - CLI binaries (ah, ah-fs-snapshots-daemon)"
  echo "  - FSKit extension (AgentHarborFSKitExtension.appex)"
  echo "  - Host application (AgentHarbor.app)"

  if [[ "$IS_DEVELOPER_ID" == true ]]; then
    echo ""
    yellow "Note: This is a Developer ID build. Remember to:"
    echo "  1. Create DMG: just build-dmg '$APP_BUNDLE'"
    echo "  2. Notarize: xcrun notarytool submit <dmg> --wait ..."
    echo "  3. Staple: xcrun stapler staple <dmg>"
    echo "  4. Verify: just verify-macos-signing <dmg>"
  fi
}

# -----------------------------------------------------------------------------
# Summary Output
# -----------------------------------------------------------------------------

print_summary() {
  echo ""
  green "=========================================="
  green " macOS App Bundle Build Complete"
  green "=========================================="
  echo ""
  echo "Configuration:"
  echo "  Architecture:  $ARCH"
  echo "  Build config:  $BUILD_CONFIG"
  echo "  Sign identity: ${SIGN_IDENTITY:0:20}..."
  echo ""
  echo "Output:"
  echo "  App bundle:    $APP_BUNDLE"
  echo ""
  echo "Bundle contents:"
  echo "  Contents/MacOS/AgentHarbor"
  echo "  Contents/Extensions/AgentHarborFSKitExtension.appex"
  echo "  Contents/Resources/cli/ah"
  echo "  Contents/Resources/cli/ah-fs-snapshots-daemon"

  # Show provisioning profile status
  if [[ -f "$APP_BUNDLE/Contents/embedded.provisionprofile" ]]; then
    echo "  Contents/embedded.provisionprofile"
  fi
  if [[ -f "$APP_BUNDLE/Contents/Extensions/AgentHarborFSKitExtension.appex/Contents/embedded.provisionprofile" ]]; then
    echo "  Contents/Extensions/AgentHarborFSKitExtension.appex/Contents/embedded.provisionprofile"
  fi

  echo ""
  echo "Next steps:"
  echo "  - Test locally:  open '$APP_BUNDLE'"
  echo "  - Install:       cp -R '$APP_BUNDLE' /Applications/"
  echo "  - Verify:        ./scripts/verify-macos-signing.sh '$APP_BUNDLE'"
  echo ""
}

# -----------------------------------------------------------------------------
# Main Entry Point
# -----------------------------------------------------------------------------

main() {
  echo ""
  blue "macOS App Bundle Build Script"
  blue "=============================="
  echo ""

  # Parse command-line arguments
  parse_args "$@"

  # Perform pre-flight checks
  check_platform
  configure_paths
  check_signing_identity

  echo "Build configuration:"
  echo "  Architecture:  $ARCH"
  echo "  Build config:  $BUILD_CONFIG"
  echo "  Output:        $OUTPUT_DIR"
  echo ""

  # Execute build steps
  step_build_webui
  step_build_cli_binaries
  step_build_fskit_extension
  step_build_host_app
  step_assemble_bundle
  step_code_sign

  # Print summary
  print_summary
}

# Run main with all arguments
main "$@"
