#!/usr/bin/env bash
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# Build a Nix flake output and push to Cachix, with smart caching
#
# This script checks if the package is already in Cachix before building,
# avoiding unnecessary builds when the output is already cached.
#
# Usage:
#   ./scripts/nix-build-cachix.sh [options] <flake-output>
#
# Options:
#   -c, --cache NAME       Cachix cache name (default: from CACHIX_CACHE env)
#   -s, --skip-check       Skip the cache check and always build
#   -n, --no-push          Build only, don't push to Cachix
#   -h, --help             Show this help message
#
# Examples:
#   ./scripts/nix-build-cachix.sh .#packages.x86_64-linux.default
#   CACHIX_CACHE=mycache ./scripts/nix-build-cachix.sh .#devShells.x86_64-linux.default
#   ./scripts/nix-build-cachix.sh --cache agent-harbor .#packages.x86_64-linux.ah

set -euo pipefail

# Default configuration
CACHIX_CACHE="${CACHIX_CACHE:-}"
SKIP_CHECK=false
NO_PUSH=false
FLAKE_OUTPUT=""

# Colors (disabled if NO_COLOR is set)
if [[ -z "${NO_COLOR:-}" ]]; then
  GREEN='\033[0;32m'
  YELLOW='\033[0;33m'
  BLUE='\033[0;34m'
  NC='\033[0m'
else
  GREEN=''
  YELLOW=''
  BLUE=''
  NC=''
fi

info() { printf "${BLUE}[INFO]${NC} %s\n" "$*"; }
warn() { printf "${YELLOW}[WARN]${NC} %s\n" "$*"; }
success() { printf "${GREEN}[OK]${NC} %s\n" "$*"; }

# Parse arguments
while [[ $# -gt 0 ]]; do
  case "$1" in
  -c | --cache)
    CACHIX_CACHE="$2"
    shift 2
    ;;
  -s | --skip-check)
    SKIP_CHECK=true
    shift
    ;;
  -n | --no-push)
    NO_PUSH=true
    shift
    ;;
  -h | --help)
    cat <<EOF
Build a Nix flake output and push to Cachix, with smart caching

Usage: $0 [options] <flake-output>

Options:
  -c, --cache NAME       Cachix cache name (default: from CACHIX_CACHE env)
  -s, --skip-check       Skip the cache check and always build
  -n, --no-push          Build only, don't push to Cachix
  -h, --help             Show this help message

Environment Variables:
  CACHIX_CACHE           Default Cachix cache name
  NO_COLOR               Disable colored output

Examples:
  $0 .#packages.x86_64-linux.default
  CACHIX_CACHE=mycache $0 .#devShells.x86_64-linux.default
  $0 --cache agent-harbor .#packages.x86_64-linux.ah
EOF
    exit 0
    ;;
  -*)
    echo "Unknown option: $1" >&2
    exit 1
    ;;
  *)
    if [[ -z "$FLAKE_OUTPUT" ]]; then
      FLAKE_OUTPUT="$1"
    else
      echo "Too many arguments" >&2
      exit 1
    fi
    shift
    ;;
  esac
done

if [[ -z "$FLAKE_OUTPUT" ]]; then
  echo "Error: flake-output is required" >&2
  echo "Usage: $0 [options] <flake-output>" >&2
  exit 1
fi

if [[ -z "$CACHIX_CACHE" && "$NO_PUSH" == "false" ]]; then
  echo "Error: CACHIX_CACHE environment variable or --cache option is required" >&2
  exit 1
fi

# Build and push logic
build_and_push() {
  info "Building $FLAKE_OUTPUT..."
  local out_paths
  out_paths=$(nix build -L "$FLAKE_OUTPUT" --no-link --print-out-paths)

  if [[ "$NO_PUSH" == "false" ]]; then
    info "Pushing to Cachix ($CACHIX_CACHE)..."
    echo "$out_paths" | cachix push "$CACHIX_CACHE"
    success "Built and pushed to Cachix"
  else
    success "Build complete (no push)"
  fi

  echo "$out_paths"
}

# Try to evaluate the output path without building
info "Evaluating output path for $FLAKE_OUTPUT..."
OUT_PATH=$(nix eval --raw "${FLAKE_OUTPUT}.outPath" 2>/dev/null) || {
  warn "Failed to evaluate output path, falling back to build..."
  build_and_push
  exit 0
}

info "Output path: $OUT_PATH"

# Skip cache check if requested or if not pushing
if [[ "$SKIP_CHECK" == "true" || "$NO_PUSH" == "true" ]]; then
  build_and_push
  exit 0
fi

# Check if path exists in Cachix without downloading
CACHIX_STORE="https://${CACHIX_CACHE}.cachix.org"
info "Checking if package exists in Cachix..."

if nix path-info --store "$CACHIX_STORE" "$OUT_PATH" >/dev/null 2>&1; then
  success "Package already in Cachix, skipping build and upload"
  echo "$OUT_PATH"
  exit 0
fi

info "Package not in Cachix, building and pushing..."
build_and_push
