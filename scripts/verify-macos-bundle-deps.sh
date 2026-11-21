#!/usr/bin/env bash
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

# =============================================================================
# verify-macos-bundle-deps.sh - Verify macOS Bundle Has No Nix Store Dependencies
# =============================================================================
#
# This script scans all Mach-O binaries in a macOS .app bundle for /nix/store
# references in their dynamic library load commands. This catches cases where
# Nix-built binaries have been shipped with unrewritten dylib paths that won't
# exist on end-user machines.
#
# Usage:
#   ./scripts/verify-macos-bundle-deps.sh <path-to-AgentHarbor.app>
#
# Exit codes:
#   0 - All binaries are clean (no /nix/store references)
#   1 - One or more binaries reference /nix/store paths
#
# How it works:
#   1. Uses `find` to locate all files in the bundle
#   2. Uses `file` to identify Mach-O binaries (thin and universal/fat)
#   3. For universal binaries, extracts each architecture slice with `lipo -thin`
#      and checks each separately via `otool -L`
#   4. For thin binaries, checks `otool -L` output directly
#   5. Non-Mach-O files are silently skipped
#
# Key directories scanned (all files are scanned, but these are the most
# likely locations for Nix-leaked paths):
#   - Contents/MacOS/*                    (Electron main process)
#   - Contents/Resources/cli/*            (ah, codex, codex-code-mode-host, codex-acp, claude-code-acp)
#   - Contents/Extensions/AgentHarborFSKitExtension.appex/Contents/MacOS/*
#   - Contents/Resources/sandbox-tools/bin/* and .../lib/*
#   - Contents/Frameworks/**              (Electron framework binaries)
#
# Load commands are not the only way to depend on the store: a Nix wrapper
# names its exec target as a string. scripts/stage-macos-ai-agents.sh rejects
# those for the agents when the bundle is staged.
#
# References:
#   - Mach-O file format: https://developer.apple.com/documentation/kernel/mach-o
#   - otool(1): https://keith.github.io/xcode-man-pages/otool.1.html
#   - lipo(1): https://keith.github.io/xcode-man-pages/lipo.1.html
#
# =============================================================================

set -euo pipefail

# Color output (disabled if NO_COLOR is set or not a terminal)
if [[ -t 1 ]] && [[ -z "${NO_COLOR:-}" ]]; then
  RED='\033[0;31m'
  GREEN='\033[0;32m'
  YELLOW='\033[0;33m'
  BLUE='\033[0;34m'
  NC='\033[0m'
else
  RED='' GREEN='' YELLOW='' BLUE='' NC=''
fi

info() { echo -e "${BLUE}[INFO]${NC} $*"; }
success() { echo -e "${GREEN}[PASS]${NC} $*"; }
warn() { echo -e "${YELLOW}[WARN]${NC} $*"; }
error() { echo -e "${RED}[FAIL]${NC} $*" >&2; }

# -----------------------------------------------------------------------------
# Pre-flight Checks
# -----------------------------------------------------------------------------

check_platform() {
  if [[ "$(uname -s)" != "Darwin" ]]; then
    error "This script must be run on macOS (requires otool, lipo, file)."
    exit 1
  fi
}

usage() {
  echo "Usage: $0 <path-to-app-bundle>"
  echo ""
  echo "Scans all Mach-O binaries in a macOS .app bundle for /nix/store"
  echo "references in their dynamic library load commands."
  echo ""
  echo "Examples:"
  echo "  $0 'electron-app/release/0.2.0/mac-universal/Agent Harbor.app'"
  echo "  $0 apps/macos/AgentHarbor/.build/arm64-apple-macosx/release/AgentHarbor.app"
  echo ""
  echo "Exit codes:"
  echo "  0 - All binaries are clean"
  echo "  1 - One or more binaries have /nix/store references"
  exit 1
}

# -----------------------------------------------------------------------------
# Counters
# -----------------------------------------------------------------------------

TOTAL_CHECKED=0
TOTAL_PASSED=0
TOTAL_FAILED=0
FAILED_BINARIES=()

# -----------------------------------------------------------------------------
# Core Checking Function
# -----------------------------------------------------------------------------

# check_binary examines a single file for /nix/store references.
# Non-Mach-O files are silently skipped. For universal (fat) binaries, each
# architecture slice is extracted and checked independently.
check_binary() {
  local binary="$1"
  local rel_path="${binary#"$APP_BUNDLE"/}"

  # Identify the file type; skip non-Mach-O files silently
  local file_type
  file_type=$(file -b "$binary" 2>/dev/null) || return 0

  if ! echo "$file_type" | grep -q "Mach-O"; then
    return 0
  fi

  TOTAL_CHECKED=$((TOTAL_CHECKED + 1))

  # For fat/universal binaries, check each architecture slice separately.
  # A single `otool -L` on a fat binary reports the load commands for the
  # host architecture only; extracting each slice ensures we catch issues
  # in all architectures.
  if echo "$file_type" | grep -q "universal"; then
    local has_nix_deps=false
    for arch in arm64 x86_64; do
      local tmp
      tmp=$(mktemp)
      if lipo -thin "$arch" "$binary" -output "$tmp" 2>/dev/null; then
        if otool -L "$tmp" 2>/dev/null | tail -n +2 | grep -q "/nix/store"; then
          error "$rel_path [$arch] references /nix/store:"
          otool -L "$tmp" 2>/dev/null | tail -n +2 | grep "/nix/store" | sed 's/^/        /'
          has_nix_deps=true
        fi
      fi
      rm -f "$tmp"
    done
    if $has_nix_deps; then
      TOTAL_FAILED=$((TOTAL_FAILED + 1))
      FAILED_BINARIES+=("$rel_path")
    else
      TOTAL_PASSED=$((TOTAL_PASSED + 1))
      success "$rel_path (universal)"
    fi
  else
    # Thin (single-architecture) binary
    if otool -L "$binary" 2>/dev/null | tail -n +2 | grep -q "/nix/store"; then
      TOTAL_FAILED=$((TOTAL_FAILED + 1))
      FAILED_BINARIES+=("$rel_path")
      error "$rel_path references /nix/store:"
      otool -L "$binary" 2>/dev/null | tail -n +2 | grep "/nix/store" | sed 's/^/        /'
    else
      TOTAL_PASSED=$((TOTAL_PASSED + 1))
      success "$rel_path"
    fi
  fi
}

# -----------------------------------------------------------------------------
# Notable Directory Check
# -----------------------------------------------------------------------------

# Report which well-known bundle directories exist and which are absent.
# This gives operators visibility into whether expected components are present,
# without failing on directories that may not yet be bundled.
report_expected_directories() {
  local app="$1"

  info "Checking expected bundle directories..."

  local expected_dirs=(
    "Contents/MacOS"
    "Contents/Resources/cli"
    "Contents/Extensions/AgentHarborFSKitExtension.appex/Contents/MacOS"
    "Contents/Resources/sandbox-tools/bin"
    "Contents/Resources/sandbox-tools/lib"
    "Contents/Frameworks"
  )

  for dir in "${expected_dirs[@]}"; do
    if [[ -d "$app/$dir" ]]; then
      info "  Present: $dir"
    else
      warn "  Absent:  $dir (not yet bundled or not applicable)"
    fi
  done
  echo ""
}

# -----------------------------------------------------------------------------
# Summary
# -----------------------------------------------------------------------------

print_summary() {
  echo ""
  echo -e "${BLUE}==========================================${NC}"
  echo -e "${BLUE} Nix Store Dependency Check Summary${NC}"
  echo -e "${BLUE}==========================================${NC}"
  echo ""
  echo "Bundle: $APP_BUNDLE"
  echo ""
  echo "Mach-O binaries checked: $TOTAL_CHECKED"
  echo -e "${GREEN}Passed: $TOTAL_PASSED${NC}"

  if [[ $TOTAL_FAILED -gt 0 ]]; then
    echo -e "${RED}Failed: $TOTAL_FAILED${NC}"
    echo ""
    echo -e "${RED}Binaries with /nix/store references:${NC}"
    for binary in "${FAILED_BINARIES[@]}"; do
      echo "  - $binary"
    done
    echo ""
    echo "These binaries have dynamic library paths pointing into the Nix store."
    echo "End users will not have /nix/store on their systems, so these binaries"
    echo "will fail to load at runtime."
    echo ""
    echo "Remediation:"
    echo "  - For Rust binaries: ensure they are built with static linking or"
    echo "    use install_name_tool / patchelf to rewrite paths after building."
    echo "  - For Electron binaries: ensure the Electron builder does not"
    echo "    inadvertently link against Nix-provided libraries."
    echo "  - For bundled shared libraries: use @rpath or @loader_path references"
    echo "    instead of absolute /nix/store paths."
  else
    echo "Failed: 0"
  fi

  echo ""

  if [[ $TOTAL_CHECKED -eq 0 ]]; then
    warn "No Mach-O binaries found in the bundle!"
    warn "This likely indicates a problem with the build or an incorrect bundle path."
    return 1
  fi

  if [[ $TOTAL_FAILED -eq 0 ]]; then
    echo -e "${GREEN}All $TOTAL_CHECKED Mach-O binaries are clean -- no /nix/store references found.${NC}"
    return 0
  else
    echo -e "${RED}$TOTAL_FAILED of $TOTAL_CHECKED binaries have /nix/store references.${NC}"
    return 1
  fi
}

# -----------------------------------------------------------------------------
# Main Entry Point
# -----------------------------------------------------------------------------

main() {
  APP_BUNDLE="${1:-}"

  echo ""
  info "macOS Bundle Nix Store Dependency Verification"
  info "==============================================="
  echo ""

  check_platform

  if [[ -z "$APP_BUNDLE" ]]; then
    usage
  fi

  if [[ ! -d "$APP_BUNDLE" ]]; then
    error "App bundle not found at: $APP_BUNDLE"
    exit 1
  fi

  if [[ ! "$APP_BUNDLE" =~ \.app$ ]]; then
    error "Path does not end with .app: $APP_BUNDLE"
    exit 1
  fi

  info "Scanning: $APP_BUNDLE"
  echo ""

  # Report on which well-known directories are present in the bundle
  report_expected_directories "$APP_BUNDLE"

  info "Checking all files for Mach-O binaries with /nix/store references..."
  echo ""

  # Scan every file in the bundle. The check_binary function silently skips
  # non-Mach-O files, so this is safe and thorough (defense in depth).
  while IFS= read -r -d '' file; do
    check_binary "$file"
  done < <(find "$APP_BUNDLE" -type f -print0)

  # Print summary and exit with appropriate code
  print_summary
}

main "$@"
