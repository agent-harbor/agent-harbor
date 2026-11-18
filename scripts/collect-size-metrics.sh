#!/usr/bin/env bash
# Copyright 2025 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# Collect binary/package size metrics for github-action-benchmark.
#
# Outputs JSON array in `customSmallerIsBetter` format:
# [
#   {
#     "name": "ah CLI (x86_64-linux)",
#     "unit": "bytes",
#     "value": 12345678,
#     "extra": "12.3 MB"
#   }
# ]
#
# Usage:
#   ./scripts/collect-size-metrics.sh --binaries     # Measure release binaries
#   ./scripts/collect-size-metrics.sh --packages     # Measure distribution packages
#
# Environment variables:
#   BINARY_DIR    - Directory containing release binaries (default: target/release)
#   PACKAGE_DIR   - Directory containing packages (default: dist)

set -euo pipefail

TARGET_ROOT="${CARGO_TARGET_DIR:-target}"

# Print usage and exit
usage() {
  cat <<EOF
Usage: $0 [--binaries|--packages]

Options:
  --binaries    Measure release binaries (ah, agentharborfs-fuse, etc.)
  --packages    Measure distribution packages (deb, rpm, tarball)
  --help        Show this help message

Environment variables:
  BINARY_DIR    Directory containing release binaries (default: target/release)
  PACKAGE_DIR   Directory containing packages (default: dist)
EOF
  exit 1
}

# Format bytes to human-readable string without depending on awk.
format_bytes() {
  local bytes=$1
  local unit_divisor=1
  local unit_suffix="B"
  local tenths=0

  if ((bytes >= 1073741824)); then
    unit_divisor=1073741824
    unit_suffix="GB"
  elif ((bytes >= 1048576)); then
    unit_divisor=1048576
    unit_suffix="MB"
  elif ((bytes >= 1024)); then
    unit_divisor=1024
    unit_suffix="KB"
  else
    printf "%d B" "$bytes"
    return
  fi

  tenths=$(((bytes * 10 + (unit_divisor / 2)) / unit_divisor))
  printf "%d.%d %s" "$((tenths / 10))" "$((tenths % 10))" "$unit_suffix"
}

# Output a single metric in JSON format
# Args: name, bytes, is_first
output_metric() {
  local name=$1
  local bytes=$2
  local is_first=$3
  local human_readable
  human_readable=$(format_bytes "$bytes")

  if [[ "$is_first" != "true" ]]; then
    printf ",\n"
  fi

  # Output JSON object on multiple lines (commas handled above)
  printf '  {\n'
  printf '    "name": "%s",\n' "$name"
  printf '    "unit": "bytes",\n'
  printf '    "value": %d,\n' "$bytes"
  printf '    "extra": "%s"\n' "$human_readable"
  printf '  }'
}

# Get file size in bytes (cross-platform)
get_file_size() {
  local file=$1
  if [[ ! -f "$file" ]]; then
    echo "0"
    return
  fi
  stat -c %s "$file" 2>/dev/null || stat -f %z "$file" 2>/dev/null || echo "0"
}

# Collect binary size metrics
collect_binaries() {
  local binary_dir="${BINARY_DIR:-$TARGET_ROOT/release}"
  local is_first="true"

  echo "["

  # Define binaries to measure: (display_name binary_name)
  # Format: "Display Name (platform)" "binary_name"
  local -a binaries=(
    "ah CLI (x86_64-linux)" "ah"
    "agentharborfs-fuse (x86_64-linux)" "agentharborfs-fuse"
    "ah-fs-snapshots-daemon (x86_64-linux)" "ah-fs-snapshots-daemon"
    "sbx-helper (x86_64-linux)" "sbx-helper"
  )

  local i=0
  while ((i < ${#binaries[@]})); do
    local name="${binaries[i]}"
    local binary="${binaries[i + 1]}"
    local path="$binary_dir/$binary"
    i=$((i + 2))

    if [[ -f "$path" ]]; then
      local size
      size=$(get_file_size "$path")
      output_metric "$name" "$size" "$is_first"
      is_first="false"
    else
      # Log warning to stderr, don't include missing binaries in output
      echo "Warning: Binary not found: $path" >&2
    fi
  done

  echo ""
  echo "]"
}

# Collect package size metrics
collect_packages() {
  local package_dir="${PACKAGE_DIR:-dist}"
  local is_first="true"

  echo "["

  # Find and measure .deb packages
  while IFS= read -r -d '' file; do
    local basename
    basename=$(basename "$file")
    local size
    size=$(get_file_size "$file")

    # Determine friendly name based on package name pattern
    local name
    case "$basename" in
    agent-harbor-fs_*) name="agent-harbor-fs.deb (amd64)" ;;
    agent-harbor-cli_*) name="agent-harbor-cli.deb (amd64)" ;;
    agent-harbor_*) name="agent-harbor.deb (amd64)" ;;
    agent-harbor-gui_*amd64*) name="agent-harbor-gui.deb (amd64)" ;;
    agent-harbor-gui_*arm64*) name="agent-harbor-gui.deb (arm64)" ;;
    *) name="$basename" ;;
    esac

    output_metric "$name" "$size" "$is_first"
    is_first="false"
  done < <(find "$package_dir" -maxdepth 1 -name "*.deb" -print0 2>/dev/null | sort -z)

  # Find and measure .rpm packages
  while IFS= read -r -d '' file; do
    local basename
    basename=$(basename "$file")
    local size
    size=$(get_file_size "$file")

    # Determine friendly name based on package name pattern
    local name
    case "$basename" in
    agent-harbor-fs-*) name="agent-harbor-fs.rpm (x86_64)" ;;
    agent-harbor-cli-*) name="agent-harbor-cli.rpm (x86_64)" ;;
    agent-harbor-[0-9]*) name="agent-harbor.rpm (x86_64)" ;;
    agent-harbor-gui-*x86_64*) name="agent-harbor-gui.rpm (x86_64)" ;;
    agent-harbor-gui-*aarch64*) name="agent-harbor-gui.rpm (aarch64)" ;;
    *) name="$basename" ;;
    esac

    output_metric "$name" "$size" "$is_first"
    is_first="false"
  done < <(find "$package_dir" -maxdepth 1 -name "*.rpm" -print0 2>/dev/null | sort -z)

  # Find and measure .AppImage packages
  while IFS= read -r -d '' file; do
    local basename
    basename=$(basename "$file")
    local size
    size=$(get_file_size "$file")

    local name
    case "$basename" in
    agent-harbor-*x86_64*) name="agent-harbor.AppImage (x86_64)" ;;
    agent-harbor-gui-*x64*) name="agent-harbor-gui.AppImage (x64)" ;;
    agent-harbor-gui-*arm64*) name="agent-harbor-gui.AppImage (arm64)" ;;
    # electron-builder's own names: only the arm64 image carries its arch.
    "Agent Harbor-"*-arm64.AppImage) name="agent-harbor-gui.AppImage (arm64)" ;;
    "Agent Harbor-"*) name="agent-harbor-gui.AppImage (x64)" ;;
    *) name="$basename" ;;
    esac

    output_metric "$name" "$size" "$is_first"
    is_first="false"
  done < <(find "$package_dir" -maxdepth 1 -name "*.AppImage" -print0 2>/dev/null | sort -z)

  # Find and measure portable tarballs
  while IFS= read -r -d '' file; do
    local basename
    basename=$(basename "$file")
    local size
    size=$(get_file_size "$file")

    local name
    case "$basename" in
    agent-harbor-portable-*x86_64*) name="Portable Tarball (x86_64-linux)" ;;
    *) name="$basename" ;;
    esac

    output_metric "$name" "$size" "$is_first"
    is_first="false"
  done < <(find "$package_dir" -maxdepth 1 -name "agent-harbor-portable-*.tar.gz" -print0 2>/dev/null | sort -z)

  # Find and measure macOS DMG
  while IFS= read -r -d '' file; do
    local basename
    basename=$(basename "$file")
    local size
    size=$(get_file_size "$file")
    output_metric "AgentHarbor.dmg (arm64)" "$size" "$is_first"
    is_first="false"
  done < <(find "$package_dir" -maxdepth 1 -name "AgentHarbor-*.dmg" -print0 2>/dev/null | sort -z)

  # Find and measure macOS CLI tarball
  while IFS= read -r -d '' file; do
    local basename
    basename=$(basename "$file")
    local size
    size=$(get_file_size "$file")

    local name
    case "$basename" in
    ah-macos-arm64*) name="ah CLI tarball (arm64-darwin)" ;;
    ah-macos-x86_64*) name="ah CLI tarball (x86_64-darwin)" ;;
    *) name="$basename" ;;
    esac

    output_metric "$name" "$size" "$is_first"
    is_first="false"
  done < <(find "$package_dir" -maxdepth 1 -name "ah-macos-*.tar.gz" -print0 2>/dev/null | sort -z)

  echo ""
  echo "]"
}

# Main entry point
main() {
  if [[ $# -eq 0 ]]; then
    usage
  fi

  case "$1" in
  --binaries)
    collect_binaries
    ;;
  --packages)
    collect_packages
    ;;
  --help | -h)
    usage
    ;;
  *)
    echo "Error: Unknown option: $1" >&2
    usage
    ;;
  esac
}

main "$@"
