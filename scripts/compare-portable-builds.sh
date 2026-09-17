#!/usr/bin/env bash
# Copyright 2025 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# Compare portable binary build approaches: patchelf vs musl static linking.
#
# This script builds and analyzes portable binaries to compare:
#   1. Current approach: patchelf to use system glibc
#   2. Alternative: musl-based static linking (TODO)
#
# Metrics collected:
#   - Binary size
#   - Required glibc version (for patchelf approach)
#   - Library dependencies
#   - Compatibility across distributions
#
# Usage:
#   ./scripts/compare-portable-builds.sh [--build] [--analyze-only]
#
# Options:
#   --build         Build all portable binaries before analysis
#   --analyze-only  Only analyze existing binaries (skip build)
#   --musl          Also build musl variants (requires musl support in flake)

set -euo pipefail

# Color output
if [[ -t 1 ]] && [[ -z "${NO_COLOR:-}" ]]; then
  RED='\033[0;31m'
  GREEN='\033[0;32m'
  YELLOW='\033[0;33m'
  BLUE='\033[0;34m'
  BOLD='\033[1m'
  NC='\033[0m'
else
  RED=''
  GREEN=''
  YELLOW=''
  BLUE=''
  BOLD=''
  NC=''
fi

info() { echo -e "${BLUE}[INFO]${NC} $*"; }
warn() { echo -e "${YELLOW}[WARN]${NC} $*"; }
header() { echo -e "\n${BOLD}=== $* ===${NC}"; }

# Parse arguments
DO_BUILD=false
ANALYZE_ONLY=false
BUILD_MUSL=false

while [[ $# -gt 0 ]]; do
  case "$1" in
  --build)
    DO_BUILD=true
    shift
    ;;
  --analyze-only)
    ANALYZE_ONLY=true
    shift
    ;;
  --musl)
    BUILD_MUSL=true
    shift
    ;;
  --help | -h)
    echo "Usage: $0 [--build] [--analyze-only] [--musl]"
    exit 0
    ;;
  *)
    echo "Unknown option: $1" >&2
    exit 1
    ;;
  esac
done

# Binaries to analyze
CORE_BINARIES=(
  "result-agentharborfs-fuse-portable/bin/agentharborfs-fuse"
  "result-ah-portable/bin/ah"
  "result-ah-fs-snapshots-daemon-portable/bin/ah-fs-snapshots-daemon"
)

AI_BINARIES=(
  "result-ai-coding-agents-portable/bin/codex"
  "result-ai-coding-agents-portable/bin/codex-acp"
  "result-ai-coding-agents-portable/bin/claude-code-acp"
)

# Build if requested
if [[ "${DO_BUILD}" == "true" ]] && [[ "${ANALYZE_ONLY}" != "true" ]]; then
  header "Building Portable Binaries (patchelf approach)"

  info "Building core binaries..."
  nix build .#agentharborfs-fuse-portable -o result-agentharborfs-fuse-portable
  nix build .#ah-portable -o result-ah-portable
  nix build .#ah-fs-snapshots-daemon-portable -o result-ah-fs-snapshots-daemon-portable

  info "Building AI tool binaries..."
  nix build .#ai-coding-agents-portable -o result-ai-coding-agents-portable

  if [[ "${BUILD_MUSL}" == "true" ]]; then
    header "Building Musl Static Binaries"
    info "Building musl-static ah CLI..."
    nix build .#ah-musl -o result-ah-musl

    info "Building musl-static agentharborfs-fuse..."
    nix build .#agentharborfs-fuse-musl -o result-agentharborfs-fuse-musl || warn "agentharborfs-fuse-musl build failed (fuse3 may not support static linking)"
  fi
fi

# Musl binaries to analyze
MUSL_BINARIES=(
  "result-ah-musl/bin/ah"
  "result-agentharborfs-fuse-musl/bin/agentharborfs-fuse"
)

# Analysis functions
get_file_size() {
  local file="$1"
  if [[ -f "${file}" ]]; then
    stat --format=%s "${file}" 2>/dev/null || stat -f%z "${file}" 2>/dev/null || echo "0"
  else
    echo "0"
  fi
}

format_size() {
  local bytes="$1"
  if [[ ${bytes} -ge 1048576 ]]; then
    awk "BEGIN {printf \"%.2f MB\", ${bytes} / 1048576}"
  elif [[ ${bytes} -ge 1024 ]]; then
    awk "BEGIN {printf \"%.2f KB\", ${bytes} / 1024}"
  else
    echo "${bytes} B"
  fi
}

get_glibc_requirement() {
  local binary="$1"
  if [[ -f "${binary}" ]]; then
    strings "${binary}" 2>/dev/null | grep -oE 'GLIBC_[0-9]+\.[0-9]+' | sort -V | tail -1 || echo "unknown"
  else
    echo "N/A"
  fi
}

get_interpreter() {
  local binary="$1"
  if [[ -f "${binary}" ]]; then
    readelf -l "${binary}" 2>/dev/null | grep "interpreter:" | sed 's/.*: //' | tr -d '[]' || echo "unknown"
  else
    echo "N/A"
  fi
}

count_dependencies() {
  local binary="$1"
  if [[ -f "${binary}" ]]; then
    ldd "${binary}" 2>/dev/null | grep -c "=>" || echo "0"
  else
    echo "N/A"
  fi
}

has_nix_deps() {
  local binary="$1"
  if [[ -f "${binary}" ]]; then
    if ldd "${binary}" 2>/dev/null | grep -q "/nix/store"; then
      echo "YES (PROBLEM!)"
    else
      echo "no"
    fi
  else
    echo "N/A"
  fi
}

# Analyze binaries
header "Portable Binary Analysis"

echo ""
printf "%-45s %12s %15s %8s %15s\n" "Binary" "Size" "GLIBC Required" "Deps" "Nix Store Deps"
printf "%s\n" "$(printf '=%.0s' {1..100})"

TOTAL_SIZE=0

for binary in "${CORE_BINARIES[@]}" "${AI_BINARIES[@]}"; do
  if [[ -f "${binary}" ]]; then
    size=$(get_file_size "${binary}")
    size_fmt=$(format_size "${size}")
    glibc=$(get_glibc_requirement "${binary}")
    deps=$(count_dependencies "${binary}")
    nix_deps=$(has_nix_deps "${binary}")
    name=$(basename "${binary}")

    printf "%-45s %12s %15s %8s %15s\n" "${name}" "${size_fmt}" "${glibc}" "${deps}" "${nix_deps}"
    TOTAL_SIZE=$((TOTAL_SIZE + size))
  else
    name=$(basename "${binary}")
    printf "%-45s %12s %15s %8s %15s\n" "${name}" "(not built)" "-" "-" "-"
  fi
done

echo ""
echo "Total portable binaries size: $(format_size ${TOTAL_SIZE})"

# Check bundled libraries
header "Bundled Libraries"

BUNDLED_LIBS=(
  "result-ah-portable/lib/libseccomp.so.2"
  "result-ah-fs-snapshots-daemon-portable/lib/libseccomp.so.2"
)

BUNDLED_TOTAL=0
for lib in "${BUNDLED_LIBS[@]}"; do
  if [[ -f "${lib}" ]]; then
    size=$(get_file_size "${lib}")
    size_fmt=$(format_size "${size}")
    echo "  $(basename $(dirname $(dirname "${lib}")))/lib/$(basename "${lib}"): ${size_fmt}"
    BUNDLED_TOTAL=$((BUNDLED_TOTAL + size))
  fi
done
echo ""
echo "Total bundled libraries: $(format_size ${BUNDLED_TOTAL})"

# Interpreter check
header "Interpreter Configuration"

for binary in "${CORE_BINARIES[@]}" "${AI_BINARIES[@]}"; do
  if [[ -f "${binary}" ]]; then
    interp=$(get_interpreter "${binary}")
    name=$(basename "${binary}")
    if [[ "${interp}" == "/lib64/ld-linux-x86-64.so.2" ]]; then
      echo -e "  ${name}: ${GREEN}${interp}${NC} (correct)"
    elif [[ "${interp}" == *"/nix/store/"* ]]; then
      echo -e "  ${name}: ${RED}${interp}${NC} (PROBLEM: Nix store path)"
    else
      echo -e "  ${name}: ${YELLOW}${interp}${NC}"
    fi
  fi
done

# Distribution compatibility
header "Distribution Compatibility Analysis"

echo "Required GLIBC versions found in binaries:"
for binary in "${CORE_BINARIES[@]}" "${AI_BINARIES[@]}"; do
  if [[ -f "${binary}" ]]; then
    glibc=$(get_glibc_requirement "${binary}")
    echo "  $(basename "${binary}"): ${glibc}"
  fi
done

echo ""
echo "Distribution GLIBC versions (approximate):"
echo "  Ubuntu 24.04 (Noble):    GLIBC 2.39"
echo "  Ubuntu 22.04 (Jammy):    GLIBC 2.35"
echo "  Ubuntu 20.04 (Focal):    GLIBC 2.31"
echo "  Debian 12 (Bookworm):    GLIBC 2.36"
echo "  Debian 11 (Bullseye):    GLIBC 2.31"
echo "  Fedora 40:               GLIBC 2.39"
echo "  Fedora 39:               GLIBC 2.38"
echo "  RHEL 9 / Rocky 9:        GLIBC 2.34"
echo "  RHEL 8 / Rocky 8:        GLIBC 2.28"

# Summary
header "Summary"

echo "Current approach: patchelf (modify interpreter to use system glibc)"
echo ""
echo "Pros:"
echo "  + Smaller binaries than static linking"
echo "  + Uses battle-tested system glibc"
echo "  + Works well on recent distributions"
echo ""
echo "Cons:"
echo "  - Requires compatible glibc version on target system"
echo "  - May fail on older distributions (RHEL 8, Ubuntu 18.04)"
echo ""
echo "Alternative: musl static linking"
echo "  - Would produce fully static binaries"
echo "  - Compatible with any Linux distribution"
echo "  - Larger binary sizes expected"
echo "  - Requires adding pkgsCross.musl64 support to flake"
echo ""

header "Recommendations"

echo "1. For maximum compatibility: Add musl static builds as alternative"
echo "2. For glibc builds: Build on oldest supported distro (e.g., Ubuntu 20.04)"
echo "3. Test on target distributions before release"
echo "4. Document minimum glibc requirements in release notes"
