#!/usr/bin/env bash
# Copyright 2025 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

# =============================================================================
# notarize-local.sh - Local macOS Release Pipeline with Notarization
# =============================================================================
#
# Orchestrates the full local release pipeline:
#   build → sign → create DMG → notarize + staple → verify
#
# This script reuses existing build targets and scripts rather than
# reimplementing any step. It adds the notarization and stapling steps
# that are not covered by the existing `just build-macos-release` target.
#
# Uses `rcodesign` (the same Rust-based tool used in CI) for notarization
# and stapling, keeping local and CI tooling consistent.
#
# Notarization credentials are read from the same environment variables
# used by the GitHub Actions release workflow:
#
#   NOTARY_API_KEY         Base64-encoded App Store Connect API key (.p8 file)
#   NOTARY_API_KEY_ID      API key ID (from App Store Connect)
#   NOTARY_API_ISSUER_ID   Issuer ID (from App Store Connect)
#
# Set these in ~/.config/agent-harbor-dev/env or .env (project-local).
#
# Usage:
#   ./scripts/notarize-local.sh [OPTIONS]
#
# Options:
#   --skip-build           Skip building the app bundle (use existing)
#   --skip-dmg             Skip DMG creation (use existing DMG)
#   --dmg PATH             Use a specific DMG file (implies --skip-build --skip-dmg)
#   --max-wait SECONDS     Max seconds to wait for notarization (default: 1800)
#   --help                 Show this help message
#
# Prerequisites:
#   - macOS with rcodesign available (provided by nix dev shell)
#   - CODESIGN_IDENTITY set (via ~/.config/agent-harbor-dev/env or just user-setup)
#   - NOTARY_API_KEY, NOTARY_API_KEY_ID, NOTARY_API_ISSUER_ID set
#
# References:
#   - Notarizing macOS Software Before Distribution
#     https://developer.apple.com/documentation/security/notarizing-macos-software-before-distribution
#   - rcodesign notary-submit
#     https://gregoryszorc.com/docs/apple-codesign/main/apple_codesign_rcodesign.html#notary-submit
#   - App Store Connect API Keys
#     https://appstoreconnect.apple.com/access/integrations/api
#
# =============================================================================

set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
PROJECT_ROOT="$(cd "$SCRIPT_DIR/.." && pwd)"

# Default paths
DEFAULT_APP_PATH="apps/macos/AgentHarbor/.build/arm64-apple-macosx/release/AgentHarbor.app"

# Temporary directory for decoded credentials (cleaned up on exit)
CRED_TEMP_DIR=""

# Color output helpers
red()    { printf "\033[0;31m%s\033[0m\n" "$*" >&2; }
yellow() { printf "\033[1;33m%s\033[0m\n" "$*" >&2; }
green()  { printf "\033[0;32m%s\033[0m\n" "$*" >&2; }
blue()   { printf "\033[0;34m%s\033[0m\n" "$*" >&2; }

# -----------------------------------------------------------------------------
# Usage
# -----------------------------------------------------------------------------

usage() {
  cat <<'EOF'
Usage: notarize-local.sh [OPTIONS]

Full local release pipeline: build → sign → DMG → notarize + staple → verify

Options:
  --skip-build           Skip building the app bundle (use existing release build)
  --skip-dmg             Skip DMG creation (use existing DMG)
  --dmg PATH             Use a specific DMG file (implies --skip-build --skip-dmg)
  --max-wait SECONDS     Max seconds to wait for notarization (default: 1800)
  --help                 Show this help message

Environment variables (same as CI):
  NOTARY_API_KEY         Base64-encoded App Store Connect API key (.p8 file)
  NOTARY_API_KEY_ID      API key ID (from App Store Connect)
  NOTARY_API_ISSUER_ID   Issuer ID (from App Store Connect)

Set these in ~/.config/agent-harbor-dev/env or .env (project-local).

Examples:
  # Full pipeline
  ./scripts/notarize-local.sh

  # Skip build, create DMG and notarize
  ./scripts/notarize-local.sh --skip-build

  # Notarize an existing DMG
  ./scripts/notarize-local.sh --dmg AgentHarbor-0.1.0.dmg
EOF
  exit 0
}

# -----------------------------------------------------------------------------
# Argument Parsing
# -----------------------------------------------------------------------------

SKIP_BUILD=false
SKIP_DMG=false
DMG_PATH=""
MAX_WAIT=1800

while [[ $# -gt 0 ]]; do
  case $1 in
    --skip-build)
      SKIP_BUILD=true
      shift
      ;;
    --skip-dmg)
      SKIP_DMG=true
      shift
      ;;
    --dmg)
      DMG_PATH="$2"
      SKIP_BUILD=true
      SKIP_DMG=true
      shift 2
      ;;
    --max-wait)
      MAX_WAIT="$2"
      shift 2
      ;;
    --help|-h)
      usage
      ;;
    *)
      red "Error: Unknown option: $1"
      echo "Run with --help for usage information." >&2
      exit 1
      ;;
  esac
done

# -----------------------------------------------------------------------------
# Cleanup
# -----------------------------------------------------------------------------

cleanup() {
  if [[ -n "$CRED_TEMP_DIR" && -d "$CRED_TEMP_DIR" ]]; then
    rm -rf "$CRED_TEMP_DIR"
  fi
}

trap cleanup EXIT

# -----------------------------------------------------------------------------
# Pre-flight Checks
# -----------------------------------------------------------------------------

preflight() {
  blue "Running pre-flight checks..."

  if [[ "$(uname -s)" != "Darwin" ]]; then
    red "Error: This script must be run on macOS."
    exit 1
  fi

  # Verify rcodesign is available (provided by the nix dev shell)
  if ! command -v rcodesign &>/dev/null; then
    red "Error: rcodesign not found."
    red "  Make sure you are running inside the nix dev shell (direnv or nix develop)."
    exit 1
  fi

  # Validate notarization credentials from environment
  if [[ -z "${NOTARY_API_KEY:-}" ]]; then
    red "Error: NOTARY_API_KEY is not set."
    red "  Set it to the base64-encoded App Store Connect API key (.p8 file)."
    red "  Add to ~/.config/agent-harbor-dev/env or .env"
    red ""
    red "  Generate with: base64 < ~/path/to/AuthKey_XXXX.p8"
    exit 1
  fi
  if [[ -z "${NOTARY_API_KEY_ID:-}" ]]; then
    red "Error: NOTARY_API_KEY_ID is not set."
    red "  Set it to the API key ID from App Store Connect."
    red "  Add to ~/.config/agent-harbor-dev/env or .env"
    exit 1
  fi
  if [[ -z "${NOTARY_API_ISSUER_ID:-}" ]]; then
    red "Error: NOTARY_API_ISSUER_ID is not set."
    red "  Set it to the Issuer ID from App Store Connect."
    red "  Add to ~/.config/agent-harbor-dev/env or .env"
    exit 1
  fi
  echo "  Credentials: API key $NOTARY_API_KEY_ID (issuer $NOTARY_API_ISSUER_ID)" >&2

  # If we're going to build or sign, verify CODESIGN_IDENTITY
  if [[ "$SKIP_BUILD" == false ]] || [[ "$SKIP_DMG" == false ]]; then
    if [[ -z "${CODESIGN_IDENTITY:-}" ]]; then
      red "Error: CODESIGN_IDENTITY is not set."
      red "  Run 'just user-setup' to auto-detect your signing certificate,"
      red "  or set CODESIGN_IDENTITY in ~/.config/agent-harbor-dev/env"
      exit 1
    fi
    echo "  Signing identity: ${CODESIGN_IDENTITY}" >&2
  fi

  green "  Pre-flight checks passed"
  echo "" >&2
}

# -----------------------------------------------------------------------------
# Prepare rcodesign API key file
# -----------------------------------------------------------------------------

# Decodes the base64-encoded API key from the environment and creates a
# JSON key file that rcodesign expects via --api-key-file. This mirrors
# what the CI workflow does in the "Prepare Notarization Key" step, but
# uses rcodesign's JSON format instead of a raw .p8 file.
prepare_api_key_file() {
  CRED_TEMP_DIR=$(mktemp -d)

  # Decode the base64-encoded .p8 key to a temporary file
  local p8_path="$CRED_TEMP_DIR/AuthKey.p8"
  echo "$NOTARY_API_KEY" | base64 --decode > "$p8_path"

  # Use rcodesign to bundle the key components into a single JSON file.
  # This is the format expected by --api-key-file.
  API_KEY_JSON="$CRED_TEMP_DIR/api-key.json"
  rcodesign encode-app-store-connect-api-key \
    --output-path "$API_KEY_JSON" \
    "$NOTARY_API_ISSUER_ID" "$NOTARY_API_KEY_ID" "$p8_path"

  # Remove the raw .p8 now that it's embedded in the JSON
  rm -f "$p8_path"
}

# -----------------------------------------------------------------------------
# Step 1: Build
# -----------------------------------------------------------------------------

step_build() {
  if [[ "$SKIP_BUILD" == true ]]; then
    yellow "Skipping build (--skip-build)"
    echo "" >&2
    return 0
  fi

  blue "Step 1/4: Building release app bundle..."

  # Use 'just' which handles the nix dev shell and signing
  cd "$PROJECT_ROOT"
  just build-agent-harbor-release

  green "  Build complete"
  echo "" >&2
}

# -----------------------------------------------------------------------------
# Step 2: Create DMG
# -----------------------------------------------------------------------------

step_create_dmg() {
  if [[ "$SKIP_DMG" == true ]]; then
    if [[ -n "$DMG_PATH" ]]; then
      yellow "Using provided DMG: $DMG_PATH"
    else
      yellow "Skipping DMG creation (--skip-dmg)"
      # Find the most recently created DMG in the project root
      DMG_PATH=$(find "$PROJECT_ROOT" -maxdepth 1 -name "AgentHarbor-*.dmg" -type f -print0 2>/dev/null \
        | xargs -0 ls -t 2>/dev/null | head -1 || true)
      if [[ -z "$DMG_PATH" ]]; then
        red "Error: No existing DMG found. Run without --skip-dmg or specify --dmg PATH."
        exit 1
      fi
      yellow "  Found existing DMG: $DMG_PATH"
    fi

    # Verify the DMG exists
    if [[ ! -f "$DMG_PATH" ]]; then
      red "Error: DMG file not found: $DMG_PATH"
      exit 1
    fi

    echo "" >&2
    return 0
  fi

  blue "Step 2/4: Creating signed DMG..."

  local app_path="$PROJECT_ROOT/$DEFAULT_APP_PATH"

  if [[ ! -d "$app_path" ]]; then
    red "Error: App bundle not found at: $app_path"
    red "  Run without --skip-build to build first."
    exit 1
  fi

  cd "$PROJECT_ROOT"
  just build-dmg "$app_path"

  # Find the DMG that was just created (build-dmg.sh names it AgentHarbor-<version>.dmg)
  DMG_PATH=$(find "$PROJECT_ROOT" -maxdepth 1 -name "AgentHarbor-*.dmg" -type f -print0 2>/dev/null \
    | xargs -0 ls -t 2>/dev/null | head -1 || true)

  if [[ -z "$DMG_PATH" || ! -f "$DMG_PATH" ]]; then
    red "Error: DMG was not created. Check build-dmg output above."
    exit 1
  fi

  green "  DMG created: $DMG_PATH"
  echo "" >&2
}

# -----------------------------------------------------------------------------
# Step 3: Notarize + Staple
# -----------------------------------------------------------------------------

step_notarize_and_staple() {
  blue "Step 3/4: Submitting DMG to Apple for notarization (with auto-staple)..."
  echo "  DMG: $DMG_PATH" >&2
  echo "  Max wait: ${MAX_WAIT}s" >&2
  echo "" >&2

  # Prepare the API key file from environment variables
  prepare_api_key_file

  # rcodesign notary-submit --staple --wait does submit + wait + staple
  # in a single command.
  local submit_exit=0
  rcodesign notary-submit \
    --api-key-file "$API_KEY_JSON" \
    --staple \
    --max-wait-seconds "$MAX_WAIT" \
    "$DMG_PATH" \
    || submit_exit=$?

  if [[ $submit_exit -ne 0 ]]; then
    red ""
    red "Notarization failed (exit code: $submit_exit)"
    yellow ""
    yellow "Possible causes:"
    yellow "  - Apple's notarization service may be experiencing an outage"
    yellow "    Check: https://developer.apple.com/system-status/"
    yellow "  - The app may not meet notarization requirements"
    yellow "    (hardened runtime, no unsigned binaries, etc.)"
    yellow ""
    yellow "You can retry with a longer timeout:"
    yellow "  $0 --dmg \"$DMG_PATH\" --max-wait 3600"
    exit 1
  fi

  green "  Notarization accepted and ticket stapled to DMG"
  echo "" >&2
}

# -----------------------------------------------------------------------------
# Step 4: Verify
# -----------------------------------------------------------------------------

step_verify() {
  blue "Step 4/4: Verifying signed and notarized DMG..."
  echo "" >&2

  # Run the full verification (including notarization checks) on the DMG
  "$SCRIPT_DIR/verify-macos-signing.sh" "$DMG_PATH"
}

# -----------------------------------------------------------------------------
# Summary
# -----------------------------------------------------------------------------

print_summary() {
  echo "" >&2
  green "=========================================="
  green " Local Notarization Complete"
  green "=========================================="
  echo "" >&2
  echo "DMG: $DMG_PATH" >&2
  echo "Size: $(du -h "$DMG_PATH" | cut -f1)" >&2
  echo "" >&2
  echo "The DMG is signed, notarized, and stapled." >&2
  echo "It is ready for distribution to users." >&2
  echo "" >&2
  echo "To test installation:" >&2
  echo "  open \"$DMG_PATH\"" >&2
  echo "" >&2
}

# -----------------------------------------------------------------------------
# Main
# -----------------------------------------------------------------------------

main() {
  echo "" >&2
  blue "macOS Local Notarization Pipeline"
  blue "=================================="
  echo "" >&2

  preflight

  step_build
  step_create_dmg
  step_notarize_and_staple
  step_verify

  print_summary
}

main "$@"
