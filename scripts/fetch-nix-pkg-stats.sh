#!/usr/bin/env bash
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# Fetch Nix package statistics from Cachix narinfo
#
# Queries narinfo metadata and closure information for a given store path.
# Outputs statistics in a format suitable for CI (GitHub Actions outputs).
#
# Usage:
#   ./scripts/fetch-nix-pkg-stats.sh [options] <store-path> [prefix]
#
# Options:
#   -c, --cachix-url URL   Cachix cache URL (default: https://agent-harbor.cachix.org)
#   -o, --output-format    Output format: 'github' (default), 'json', or 'human'
#   -h, --help             Show this help message
#
# Examples:
#   ./scripts/fetch-nix-pkg-stats.sh /nix/store/abc123-pkg x86_64_linux
#   ./scripts/fetch-nix-pkg-stats.sh --output-format json /nix/store/abc123-pkg
#   CACHIX_URL=https://mycache.cachix.org ./scripts/fetch-nix-pkg-stats.sh /nix/store/...

set -euo pipefail

# Default configuration
CACHIX_URL="${CACHIX_URL:-https://agent-harbor.cachix.org}"
OUTPUT_FORMAT="github"
STORE_PATH=""
OUTPUT_PREFIX=""

# Parse arguments
while [[ $# -gt 0 ]]; do
  case "$1" in
  -c | --cachix-url)
    CACHIX_URL="$2"
    shift 2
    ;;
  -o | --output-format)
    OUTPUT_FORMAT="$2"
    shift 2
    ;;
  -h | --help)
    echo "Fetch Nix package statistics from Cachix narinfo"
    echo ""
    echo "Usage: $0 [options] <store-path> [prefix]"
    echo ""
    echo "Options:"
    echo "  -c, --cachix-url URL   Cachix cache URL (default: https://agent-harbor.cachix.org)"
    echo "  -o, --output-format    Output format: 'github' (default), 'json', or 'human'"
    echo "  -h, --help             Show this help message"
    echo ""
    echo "Environment Variables:"
    echo "  CACHIX_URL             Override the Cachix cache URL"
    echo "  GITHUB_OUTPUT          GitHub Actions output file (for github format)"
    echo ""
    echo "Examples:"
    echo "  $0 /nix/store/abc123-pkg x86_64_linux"
    echo "  $0 --output-format json /nix/store/abc123-pkg"
    exit 0
    ;;
  -*)
    echo "Unknown option: $1" >&2
    exit 1
    ;;
  *)
    if [[ -z "$STORE_PATH" ]]; then
      STORE_PATH="$1"
    elif [[ -z "$OUTPUT_PREFIX" ]]; then
      OUTPUT_PREFIX="$1"
    else
      echo "Too many arguments" >&2
      exit 1
    fi
    shift
    ;;
  esac
done

if [[ -z "$STORE_PATH" ]]; then
  echo "Error: store-path is required" >&2
  echo "Usage: $0 [options] <store-path> [prefix]" >&2
  exit 1
fi

# Set default prefix if not provided
if [[ -z "$OUTPUT_PREFIX" ]]; then
  OUTPUT_PREFIX="pkg"
fi

# Output functions for different formats
output_stat() {
  local key="$1"
  local value="$2"

  case "$OUTPUT_FORMAT" in
  github)
    if [[ -n "${GITHUB_OUTPUT:-}" ]]; then
      echo "${OUTPUT_PREFIX}_${key}=${value}" >>"$GITHUB_OUTPUT"
    fi
    echo "${OUTPUT_PREFIX}_${key}=${value}"
    ;;
  json)
    # Accumulate for JSON output
    JSON_STATS+=("\"${key}\": \"${value}\"")
    ;;
  human)
    printf "%-20s %s\n" "${key}:" "$value"
    ;;
  esac
}

# Format bytes to human-readable MiB
format_mib() {
  local bytes="$1"
  if [[ -n "$bytes" && "$bytes" =~ ^[0-9]+$ ]]; then
    awk "BEGIN {printf \"%.1f MiB\", $bytes / 1048576}"
  else
    echo "N/A"
  fi
}

# Initialize JSON accumulator
declare -a JSON_STATS=()

# Extract hash from store path
HASH=$(basename "$STORE_PATH" | cut -d'-' -f1)

if [[ -z "$HASH" ]]; then
  output_stat "narinfo_url" "N/A"
  output_stat "nar_size" "N/A"
  output_stat "file_size" "N/A"
  output_stat "closure_size" "N/A"
  output_stat "closure_count" "N/A"
  exit 0
fi

# Output narinfo URL
output_stat "narinfo_url" "${CACHIX_URL}/${HASH}.narinfo"

# Fetch narinfo from Cachix
NARINFO=$(curl -sL "$CACHIX_URL/$HASH.narinfo" 2>/dev/null || echo "")

if [[ -n "$NARINFO" ]]; then
  # Parse narinfo fields
  NAR_SIZE=$(echo "$NARINFO" | grep "^NarSize:" | awk '{print $2}')
  FILE_SIZE=$(echo "$NARINFO" | grep "^FileSize:" | awk '{print $2}')

  # Output formatted sizes
  output_stat "nar_size" "$(format_mib "$NAR_SIZE")"
  output_stat "file_size" "$(format_mib "$FILE_SIZE")"
else
  output_stat "nar_size" "N/A"
  output_stat "file_size" "N/A"
fi

# Get closure size (only works if package is in local store)
CLOSURE_INFO=$(nix path-info -rSh "$STORE_PATH" 2>/dev/null | tail -1 || echo "")

if [[ -n "$CLOSURE_INFO" ]]; then
  # Extract closure size (last two fields: value + unit)
  CLOSURE_SIZE=$(echo "$CLOSURE_INFO" | awk '{print $(NF-1), $NF}')
  output_stat "closure_size" "$CLOSURE_SIZE"

  # Count packages in closure
  CLOSURE_COUNT=$(nix path-info -r "$STORE_PATH" 2>/dev/null | wc -l || echo "N/A")
  output_stat "closure_count" "$CLOSURE_COUNT"
else
  output_stat "closure_size" "N/A"
  output_stat "closure_count" "N/A"
fi

# Output JSON if that format was selected
if [[ "$OUTPUT_FORMAT" == "json" ]]; then
  # Build comma-separated stats
  stats_joined=$(
    IFS=', '
    echo "${JSON_STATS[*]}"
  )
  cat <<EOF
{
  "store_path": "$STORE_PATH",
  "cachix_url": "$CACHIX_URL",
  $stats_joined
}
EOF
fi
