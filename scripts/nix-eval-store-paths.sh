#!/usr/bin/env bash
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# Evaluate Nix store paths for multiple platforms
#
# Evaluates flake outputs for specified platforms and outputs store paths
# in a format suitable for CI (GitHub Actions outputs) or human consumption.
#
# Usage:
#   ./scripts/nix-eval-store-paths.sh [options] <flake-output-pattern>
#
# Options:
#   -p, --platforms LIST   Comma-separated list of platforms (default: x86_64-linux,aarch64-darwin)
#   -o, --output-format    Output format: 'github' (default), 'json', 'env', or 'human'
#   -h, --help             Show this help message
#
# The flake-output-pattern should contain {system} as a placeholder for the platform.
#
# Examples:
#   ./scripts/nix-eval-store-paths.sh '.#packages.{system}.ah'
#   ./scripts/nix-eval-store-paths.sh -p x86_64-linux '.#packages.{system}.default'
#   ./scripts/nix-eval-store-paths.sh --output-format json '.#packages.{system}.ah'

set -euo pipefail

# Default configuration
PLATFORMS="x86_64-linux,aarch64-darwin"
OUTPUT_FORMAT="github"
FLAKE_PATTERN=""

# Colors (disabled if NO_COLOR is set)
if [[ -z "${NO_COLOR:-}" ]]; then
  BLUE='\033[0;34m'
  NC='\033[0m'
else
  BLUE=''
  NC=''
fi

info() { printf "${BLUE}[INFO]${NC} %s\n" "$*" >&2; }

# Parse arguments
while [[ $# -gt 0 ]]; do
  case "$1" in
  -p | --platforms)
    PLATFORMS="$2"
    shift 2
    ;;
  -o | --output-format)
    OUTPUT_FORMAT="$2"
    shift 2
    ;;
  -h | --help)
    cat <<EOF
Evaluate Nix store paths for multiple platforms

Usage: $0 [options] <flake-output-pattern>

Options:
  -p, --platforms LIST   Comma-separated list of platforms (default: x86_64-linux,aarch64-darwin)
  -o, --output-format    Output format: 'github' (default), 'json', 'env', or 'human'
  -h, --help             Show this help message

The flake-output-pattern should contain {system} as a placeholder for the platform.

Environment Variables:
  GITHUB_OUTPUT          GitHub Actions output file (for github format)
  NO_COLOR               Disable colored output

Examples:
  $0 '.#packages.{system}.ah'
  $0 -p x86_64-linux '.#packages.{system}.default'
  $0 --output-format json '.#packages.{system}.ah'
EOF
    exit 0
    ;;
  -*)
    echo "Unknown option: $1" >&2
    exit 1
    ;;
  *)
    if [[ -z "$FLAKE_PATTERN" ]]; then
      FLAKE_PATTERN="$1"
    else
      echo "Too many arguments" >&2
      exit 1
    fi
    shift
    ;;
  esac
done

if [[ -z "$FLAKE_PATTERN" ]]; then
  echo "Error: flake-output-pattern is required" >&2
  echo "Usage: $0 [options] <flake-output-pattern>" >&2
  exit 1
fi

# Convert platform name to output key (replace - with _)
platform_to_key() {
  echo "$1" | tr '-' '_'
}

# Output a key-value pair in the appropriate format
output_path() {
  local platform="$1"
  local path="$2"
  local key
  key=$(platform_to_key "$platform")

  case "$OUTPUT_FORMAT" in
  github)
    if [[ -n "${GITHUB_OUTPUT:-}" ]]; then
      echo "${key}=${path}" >>"$GITHUB_OUTPUT"
    fi
    echo "${key}=${path}"
    ;;
  json)
    # Accumulated in JSON_PATHS array
    JSON_PATHS+=("\"${platform}\": \"${path}\"")
    ;;
  env)
    echo "STORE_PATH_${key}=\"${path}\""
    ;;
  human)
    printf "%-20s %s\n" "${platform}:" "$path"
    ;;
  esac
}

# Initialize JSON accumulator
declare -a JSON_PATHS=()

# Convert comma-separated platforms to array
IFS=',' read -ra PLATFORM_ARRAY <<<"$PLATFORMS"

# Evaluate each platform
for platform in "${PLATFORM_ARRAY[@]}"; do
  # Substitute {system} in the pattern
  flake_output="${FLAKE_PATTERN//\{system\}/$platform}"

  info "Evaluating $flake_output..."

  # Try to evaluate the output path
  store_path=$(nix eval --raw "${flake_output}.outPath" 2>/dev/null || echo "")

  if [[ -n "$store_path" ]]; then
    output_path "$platform" "$store_path"
    info "$platform: $store_path"
  else
    output_path "$platform" ""
    info "$platform: (failed to evaluate)"
  fi
done

# Output JSON if that format was selected
if [[ "$OUTPUT_FORMAT" == "json" ]]; then
  paths_joined=$(
    IFS=', '
    echo "${JSON_PATHS[*]}"
  )
  cat <<EOF
{
  "pattern": "$FLAKE_PATTERN",
  "platforms": [$(
    IFS=','
    printf '"%s"' "${PLATFORM_ARRAY[0]}"
    for p in "${PLATFORM_ARRAY[@]:1}"; do printf ', "%s"' "$p"; done
  )],
  $paths_joined
}
EOF
fi
