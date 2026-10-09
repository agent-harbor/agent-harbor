#!/usr/bin/env bash
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

# =============================================================================
# verify-package-deps.sh - Verify Linux Packages Have No Nix Store Dependencies
# =============================================================================
#
# This script scans all ELF binaries in Linux packages (.deb, .rpm, .pkg.tar.zst,
# .apk, .tar.gz) for /nix/store references in their dynamic library dependencies.
# This catches cases where Nix-built binaries have been shipped with unrewritten
# library paths that won't exist on end-user machines.
#
# Usage:
#   ./scripts/verify-package-deps.sh <package-file>
#   ./scripts/verify-package-deps.sh --check-static <package-file>
#   ./scripts/verify-package-deps.sh --verbose <package-file>
#   ./scripts/verify-package-deps.sh --all <directory>
#
# Options:
#   --check-static    Also verify musl binaries are statically linked
#   --verbose         Show detailed output for each binary
#   --all             Check all packages in a directory
#
# Supported package formats:
#   - .deb           (Debian/Ubuntu packages)
#   - .rpm           (Fedora/RHEL/openSUSE packages)
#   - .pkg.tar.zst   (Arch Linux packages)
#   - .apk           (Alpine Linux packages)
#   - .tar.gz        (Portable binary tarballs)
#
# Exit codes:
#   0 - All binaries are clean (no /nix/store references)
#   1 - One or more binaries reference /nix/store paths
#   2 - Invalid arguments or package format
#
# How it works:
#   1. Auto-detects package format from file extension
#   2. Extracts package to a temporary directory
#   3. Uses `file` to identify all ELF binaries
#   4. Runs `ldd` on each binary and checks for /nix/store references
#   5. For musl binaries (with --check-static), verifies "statically linked"
#   6. Reports pass/fail for each binary and overall result
#
# Package extraction methods:
#   - .deb:          dpkg-deb -x (or ar + tar fallback)
#   - .rpm:          rpm2cpio | cpio -idmv (or bsdtar fallback)
#   - .pkg.tar.zst:  tar -xf (with zstd)
#   - .apk:          tar -xf (gzip compressed)
#   - .tar.gz:       tar -xzf
#
# References:
#   - ELF format: https://en.wikipedia.org/wiki/Executable_and_Linkable_Format
#   - ldd(1): https://man7.org/linux/man-pages/man1/ldd.1.html
#   - dpkg-deb(1): https://man7.org/linux/man-pages/man1/dpkg-deb.1.html
#   - rpm2cpio(8): https://man7.org/linux/man-pages/man8/rpm2cpio.8.html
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
# Global Options
# -----------------------------------------------------------------------------

CHECK_STATIC=false
VERBOSE=false
CHECK_ALL=false

# -----------------------------------------------------------------------------
# Usage
# -----------------------------------------------------------------------------

usage() {
  cat <<EOF
Usage: $0 [OPTIONS] <package-file-or-directory>

Scans all ELF binaries in a Linux package for /nix/store references
in their dynamic library dependencies.

Options:
  --check-static    Also verify musl binaries are statically linked
  --verbose         Show detailed output for each binary
  --all             Check all packages in a directory
  --help            Show this help message

Supported package formats:
  .deb, .rpm, .pkg.tar.zst, .apk, .tar.gz

Examples:
  $0 dist/agent-harbor_1.0.0_amd64.deb
  $0 --check-static dist/agent-harbor-static-1.0.0-x86_64-linux.tar.gz
  $0 --all dist/

Exit codes:
  0 - All binaries are clean
  1 - One or more binaries have /nix/store references
  2 - Invalid arguments or unsupported package format
EOF
  exit 2
}

# -----------------------------------------------------------------------------
# Counters
# -----------------------------------------------------------------------------

TOTAL_CHECKED=0
TOTAL_PASSED=0
TOTAL_FAILED=0
TOTAL_STATIC=0
TOTAL_DYNAMIC=0
FAILED_BINARIES=()

# -----------------------------------------------------------------------------
# Package Format Detection
# -----------------------------------------------------------------------------

# Detect package format from filename extension
detect_format() {
  local file="$1"
  local basename
  basename=$(basename "$file")

  case "$basename" in
  *.deb)
    echo "deb"
    ;;
  *.rpm)
    echo "rpm"
    ;;
  *.pkg.tar.zst)
    echo "archlinux"
    ;;
  *.apk)
    echo "apk"
    ;;
  *.tar.gz | *.tgz)
    echo "tarball"
    ;;
  *.tar.xz)
    echo "tarball-xz"
    ;;
  *.tar.zst)
    # Could be Arch or generic tarball; check for .pkg prefix
    if [[ "$basename" == *.pkg.tar.zst ]]; then
      echo "archlinux"
    else
      echo "tarball-zst"
    fi
    ;;
  *)
    echo "unknown"
    ;;
  esac
}

# -----------------------------------------------------------------------------
# Package Extraction Functions
# -----------------------------------------------------------------------------

# Extract a .deb package to the specified directory
extract_deb() {
  local pkg="$1"
  local dest="$2"

  if command -v dpkg-deb >/dev/null 2>&1; then
    dpkg-deb -x "$pkg" "$dest"
  elif command -v ar >/dev/null 2>&1; then
    # Fallback: ar + tar extraction
    # .deb files are ar archives containing control.tar.* and data.tar.*
    local tmp_ar
    tmp_ar=$(mktemp -d)
    (cd "$tmp_ar" && ar x "$pkg")

    # Find and extract data.tar.* (could be .gz, .xz, .zst)
    local data_tar
    data_tar=$(find "$tmp_ar" -name 'data.tar.*' | head -1)
    if [[ -n "$data_tar" ]]; then
      tar -xf "$data_tar" -C "$dest"
    else
      error "Could not find data.tar.* in .deb package"
      rm -rf "$tmp_ar"
      return 1
    fi
    rm -rf "$tmp_ar"
  else
    error "Neither dpkg-deb nor ar is available for .deb extraction"
    return 1
  fi
}

# Extract an .rpm package to the specified directory
extract_rpm() {
  local pkg="$1"
  local dest="$2"

  # Make package path absolute before cd'ing to dest
  local abs_pkg
  abs_pkg="$(cd "$(dirname "$pkg")" && pwd)/$(basename "$pkg")"

  # Prefer bsdtar as it handles RPMs more reliably
  if command -v bsdtar >/dev/null 2>&1; then
    bsdtar -xf "$abs_pkg" -C "$dest" 2>/dev/null
  elif command -v rpm2cpio >/dev/null 2>&1 && command -v cpio >/dev/null 2>&1; then
    # Fallback to rpm2cpio + cpio. Keep cpio's diagnostics: discarding them
    # made the 0.6.4 release failure report only "exit code 2", with the
    # cause (a payload of /nix/store symlinks) invisible in the CI log.
    local cpio_log
    cpio_log=$(mktemp)
    local result=0
    (
      set -o pipefail
      cd "$dest" && rpm2cpio "$abs_pkg" | cpio -idm
    ) 2>"$cpio_log" || result=$?
    if [[ $result -ne 0 ]]; then
      error "rpm2cpio/cpio failed with exit code $result for: $abs_pkg"
      tail -n 10 "$cpio_log" | while IFS= read -r line; do
        echo "      ${line}" >&2
      done
      rm -f "$cpio_log"
      return 1
    fi
    rm -f "$cpio_log"
  else
    error "Neither bsdtar nor rpm2cpio+cpio is available for .rpm extraction"
    return 1
  fi
}

# Extract an Arch Linux .pkg.tar.zst package to the specified directory
extract_archlinux() {
  local pkg="$1"
  local dest="$2"

  if command -v zstd >/dev/null 2>&1; then
    tar -I zstd -xf "$pkg" -C "$dest"
  elif command -v bsdtar >/dev/null 2>&1; then
    # bsdtar has built-in zstd support
    bsdtar -xf "$pkg" -C "$dest"
  else
    error "Neither zstd nor bsdtar is available for .pkg.tar.zst extraction"
    return 1
  fi
}

# Extract an Alpine .apk package to the specified directory
extract_apk() {
  local pkg="$1"
  local dest="$2"

  # Alpine .apk files are gzip-compressed tarballs
  tar -xzf "$pkg" -C "$dest"
}

# Extract a tarball (.tar.gz) to the specified directory
extract_tarball() {
  local pkg="$1"
  local dest="$2"

  tar -xzf "$pkg" -C "$dest"
}

# Extract a tarball (.tar.xz) to the specified directory
extract_tarball_xz() {
  local pkg="$1"
  local dest="$2"

  tar -xJf "$pkg" -C "$dest"
}

# Extract a tarball (.tar.zst) to the specified directory
extract_tarball_zst() {
  local pkg="$1"
  local dest="$2"

  if command -v zstd >/dev/null 2>&1; then
    tar -I zstd -xf "$pkg" -C "$dest"
  elif command -v bsdtar >/dev/null 2>&1; then
    bsdtar -xf "$pkg" -C "$dest"
  else
    error "Neither zstd nor bsdtar is available for .tar.zst extraction"
    return 1
  fi
}

# Extract package based on detected format
extract_package() {
  local pkg="$1"
  local dest="$2"
  local format="$3"

  case "$format" in
  deb)
    extract_deb "$pkg" "$dest"
    ;;
  rpm)
    extract_rpm "$pkg" "$dest"
    ;;
  archlinux)
    extract_archlinux "$pkg" "$dest"
    ;;
  apk)
    extract_apk "$pkg" "$dest"
    ;;
  tarball)
    extract_tarball "$pkg" "$dest"
    ;;
  tarball-xz)
    extract_tarball_xz "$pkg" "$dest"
    ;;
  tarball-zst)
    extract_tarball_zst "$pkg" "$dest"
    ;;
  *)
    error "Unknown package format: $format"
    return 1
    ;;
  esac
}

# -----------------------------------------------------------------------------
# Binary Checking Functions
# -----------------------------------------------------------------------------

# Check if a file is an ELF binary
is_elf_binary() {
  local file="$1"

  # Use file command to identify ELF binaries
  # Matches: ELF 64-bit LSB executable, ELF 64-bit LSB shared object, etc.
  local file_type
  file_type=$(file -b "$file" 2>/dev/null) || return 1

  if echo "$file_type" | grep -q "^ELF"; then
    return 0
  fi
  return 1
}

# Check a single binary for /nix/store dependencies
check_binary() {
  local binary="$1"
  local extract_dir="$2"
  local rel_path="${binary#"$extract_dir"/}"

  TOTAL_CHECKED=$((TOTAL_CHECKED + 1))

  # Portability is determined by what is BAKED INTO the ELF, not by `ldd`.
  #
  # `ldd` resolves a binary's NEEDED libraries against the *current* environment
  # (LD_LIBRARY_PATH + the host's ld.so cache). When this check runs inside the
  # Nix build shell — or on any NixOS host — the system libraries themselves live
  # under /nix/store, so `ldd` reports /nix/store for *every* dynamically-linked
  # binary, even ones that are perfectly portable (system ELF interpreter, no Nix
  # RPATH). That produced false positives for the Electron runtime (which is the
  # upstream prebuilt: interpreter /lib64/ld-linux-x86-64.so.2, no Nix RPATH).
  #
  # The env-independent test for "will this run on a stock Debian/RPM box" is:
  #   1. the ELF interpreter is NOT under /nix/store (must be /lib64/ld-linux… or
  #      a musl loader), and
  #   2. DT_RPATH / DT_RUNPATH contains no /nix/store entry.
  # NEEDED libs themselves are satisfied at runtime by the package's declared
  # Depends on the target system, so we do not (cannot reliably) judge them here.
  local nix_refs=""

  # 1. ELF interpreter (executables only; .so files and scripts have none).
  local interp
  interp=$(patchelf --print-interpreter "$binary" 2>/dev/null || true)
  if [[ "$interp" == /nix/store/* ]]; then
    nix_refs+="        interpreter: ${interp}"$'\n'
  fi
  # No ELF interpreter ⇒ statically linked, a shared object, or a script.
  local is_static=false
  if [[ -n "$interp" ]]; then
    TOTAL_DYNAMIC=$((TOTAL_DYNAMIC + 1))
  else
    is_static=true
    TOTAL_STATIC=$((TOTAL_STATIC + 1))
  fi

  # 2. DT_RPATH / DT_RUNPATH must not reference /nix/store (applies to exe + .so).
  local rpath
  rpath=$(patchelf --print-rpath "$binary" 2>/dev/null || true)
  if echo "$rpath" | grep -q "/nix/store"; then
    while IFS= read -r entry; do
      [[ "$entry" == *"/nix/store"* ]] && nix_refs+="        rpath: ${entry}"$'\n'
    done < <(echo "$rpath" | tr ':' '\n')
  fi

  if [[ -n "$nix_refs" ]]; then
    TOTAL_FAILED=$((TOTAL_FAILED + 1))
    FAILED_BINARIES+=("$rel_path")
    error "$rel_path has baked-in /nix/store references:"
    printf '%s' "$nix_refs" >&2
    return 1
  fi

  # If --check-static is set and binary name suggests musl, verify it's static
  if $CHECK_STATIC; then
    local basename
    basename=$(basename "$binary")
    # Check for musl-related names or static binaries
    if [[ "$binary" == *"musl"* ]] || [[ "$binary" == *"static"* ]]; then
      if ! $is_static; then
        TOTAL_FAILED=$((TOTAL_FAILED + 1))
        FAILED_BINARIES+=("$rel_path (should be static)")
        error "$rel_path should be statically linked but appears dynamic"
        return 1
      fi
    fi
  fi

  TOTAL_PASSED=$((TOTAL_PASSED + 1))

  if $is_static; then
    $VERBOSE && success "$rel_path (statically linked / no ELF interpreter)" || success "$rel_path (static)"
  else
    if $VERBOSE; then
      success "$rel_path"
      echo "        interpreter: ${interp}"
      [[ -n "$rpath" ]] && echo "        rpath: ${rpath}"
    else
      success "$rel_path"
    fi
  fi

  return 0
}

# -----------------------------------------------------------------------------
# Package Verification
# -----------------------------------------------------------------------------

# Fail when any symlink in an extracted package targets /nix/store.
# Arguments: extracted package root, package name (for messages).
# Uses GNU find's -lname, which matches the link's target text without
# following it, so dangling links are caught as well:
# https://www.gnu.org/software/findutils/manual/html_node/find_html/Symbolic-Links.html
check_store_symlinks() {
  local extract_dir="$1"
  local pkg_basename="$2"

  local store_links
  store_links=$(find "$extract_dir" -type l -lname '/nix/store/*' -printf '%P -> %l\n')
  if [[ -z "$store_links" ]]; then
    return 0
  fi

  local count
  count=$(printf '%s\n' "$store_links" | wc -l)
  error "$count symlink(s) point into /nix/store in: $pkg_basename"
  printf '%s\n' "$store_links" | head -n 5 | while IFS= read -r link; do
    echo "      ${link}" >&2
  done
  if [[ $count -gt 5 ]]; then
    echo "      ... and $((count - 5)) more" >&2
  fi
  error "Stage the files themselves (cp -L / --dereference), not links to them"
  return 1
}

# Fail when an extracted package contains a directory without the execute
# (search) bit for user, group and other. Arguments: extracted package root,
# package name (for messages). The extraction root itself (a mktemp dir) is
# excluded. Relies on the extractors keeping the archived modes, which tar,
# bsdtar and dpkg-deb do.
check_directory_modes() {
  local extract_dir="$1"
  local pkg_basename="$2"

  local bad_dirs
  bad_dirs=$(find "$extract_dir" -mindepth 1 -type d ! -perm -0111 -printf '%m %P\n')
  if [[ -z "$bad_dirs" ]]; then
    return 0
  fi

  local count
  count=$(printf '%s\n' "$bad_dirs" | wc -l)
  error "$count director(y/ies) not traversable by all users in: $pkg_basename"
  printf '%s\n' "$bad_dirs" | head -n 5 | while IFS= read -r entry; do
    echo "      ${entry}" >&2
  done
  if [[ $count -gt 5 ]]; then
    echo "      ... and $((count - 5)) more" >&2
  fi
  return 1
}

# Verify a single package file
verify_package() {
  local pkg_path="$1"
  local pkg_basename
  pkg_basename=$(basename "$pkg_path")

  # Detect package format
  local format
  format=$(detect_format "$pkg_path")

  if [[ "$format" == "unknown" ]]; then
    error "Unsupported package format: $pkg_basename"
    return 2
  fi

  info "Verifying: $pkg_basename (format: $format)"

  # Create temporary extraction directory
  local extract_dir
  extract_dir=$(mktemp -d)
  trap "rm -rf '$extract_dir'" EXIT

  # Extract package
  info "Extracting package..."
  if ! extract_package "$pkg_path" "$extract_dir" "$format"; then
    error "Failed to extract package: $pkg_basename"
    rm -rf "$extract_dir"
    return 1
  fi

  # Before normalising permissions below, reject directories that are not
  # traversable by everyone: packaged software must be usable by non-root
  # users. A tree entry with `file_info: mode: 0644` packaged every
  # claude-code-acp directory as drw-r--r-- (nfpm applies a tree's mode to its
  # directories too), which broke the tree for non-root users and the cpio
  # extraction of the .rpm alike.
  if ! check_directory_modes "$extract_dir" "$pkg_basename"; then
    rm -rf "$extract_dir"
    trap - EXIT
    return 1
  fi

  # Ensure we have read/traverse access to all extracted files.
  # Nix store files often have restrictive permissions that prevent find from
  # traversing directories (e.g., mode 444 files, mode 555 directories).
  chmod -R u+rwX "$extract_dir" 2>/dev/null || true

  # A symlink into /nix/store is as unportable as a binary linked against the
  # store: on a non-Nix host it dangles. The ELF scan below only visits regular
  # files, so it cannot see one. The 0.6.0 ai-tools packages shipped ~5,650 of
  # them (the claude-code-acp tree was staged with a `cp -r` that preserved the
  # store symlinks), and only the .rpm leg ever failed, by accident, when cpio
  # could not create files beneath a symlinked directory.
  if ! check_store_symlinks "$extract_dir" "$pkg_basename"; then
    rm -rf "$extract_dir"
    trap - EXIT
    return 1
  fi

  # Find all files and check for ELF binaries
  info "Scanning for ELF binaries..."
  local found_binaries=0
  local failed_binaries=0

  while IFS= read -r -d '' file; do
    if is_elf_binary "$file"; then
      found_binaries=$((found_binaries + 1))
      if ! check_binary "$file" "$extract_dir"; then
        failed_binaries=$((failed_binaries + 1))
      fi
    fi
  done < <(find "$extract_dir" -type f -print0)

  # Clean up (trap handles this, but be explicit)
  rm -rf "$extract_dir"
  trap - EXIT

  # Report results
  echo ""
  if [[ $found_binaries -eq 0 ]]; then
    warn "No ELF binaries found in package: $pkg_basename"
    return 0
  fi

  if [[ $failed_binaries -gt 0 ]]; then
    error "$failed_binaries of $found_binaries binaries have /nix/store references in: $pkg_basename"
    return 1
  fi

  success "All $found_binaries binaries are clean in: $pkg_basename"
  return 0
}

# Verify all packages in a directory
verify_all_packages() {
  local dir="$1"
  local overall_result=0
  local packages_checked=0
  local packages_failed=0

  info "Scanning directory for packages: $dir"
  echo ""

  # Find all supported package files
  while IFS= read -r -d '' pkg_file; do
    local format
    format=$(detect_format "$pkg_file")

    if [[ "$format" != "unknown" ]]; then
      packages_checked=$((packages_checked + 1))
      echo ""
      echo "=========================================="
      if ! verify_package "$pkg_file"; then
        packages_failed=$((packages_failed + 1))
        overall_result=1
      fi
    fi
  done < <(find "$dir" -maxdepth 1 -type f \( \
    -name "*.deb" -o \
    -name "*.rpm" -o \
    -name "*.pkg.tar.zst" -o \
    -name "*.apk" -o \
    -name "*.tar.gz" \
    \) -print0)

  echo ""
  echo "=========================================="
  echo "Summary"
  echo "=========================================="
  echo "Packages checked: $packages_checked"
  echo "Packages passed: $((packages_checked - packages_failed))"
  echo "Packages failed: $packages_failed"

  if [[ $packages_checked -eq 0 ]]; then
    warn "No packages found in directory: $dir"
  fi

  return $overall_result
}

# -----------------------------------------------------------------------------
# Print Summary
# -----------------------------------------------------------------------------

print_summary() {
  echo ""
  echo -e "${BLUE}==========================================${NC}"
  echo -e "${BLUE} Nix Store Dependency Check Summary${NC}"
  echo -e "${BLUE}==========================================${NC}"
  echo ""
  echo "ELF binaries checked: $TOTAL_CHECKED"
  echo "  Static binaries: $TOTAL_STATIC"
  echo "  Dynamic binaries: $TOTAL_DYNAMIC"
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
    echo "  - For portable builds: ensure patchelf has rewritten all paths"
    echo "  - For static builds: ensure full static linking (musl target)"
    echo "  - For Nix bundler packages: these are expected to have /nix/store refs"
    echo "    (they include the full Nix closure and are self-contained)"
  else
    echo "Failed: 0"
  fi

  echo ""

  if [[ $TOTAL_CHECKED -eq 0 ]]; then
    warn "No ELF binaries found!"
    return 1
  fi

  if [[ $TOTAL_FAILED -eq 0 ]]; then
    echo -e "${GREEN}All $TOTAL_CHECKED ELF binaries are clean -- no /nix/store references found.${NC}"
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
  local target_path=""

  # Parse arguments
  while [[ $# -gt 0 ]]; do
    case "$1" in
    --check-static)
      CHECK_STATIC=true
      shift
      ;;
    --verbose)
      VERBOSE=true
      shift
      ;;
    --all)
      CHECK_ALL=true
      shift
      ;;
    --help | -h)
      usage
      ;;
    -*)
      error "Unknown option: $1"
      usage
      ;;
    *)
      target_path="$1"
      shift
      ;;
    esac
  done

  echo ""
  info "Linux Package Nix Store Dependency Verification"
  info "================================================"
  echo ""

  # Validate target
  if [[ -z "$target_path" ]]; then
    error "Missing required argument: package file or directory"
    usage
  fi

  if [[ ! -e "$target_path" ]]; then
    error "Path not found: $target_path"
    exit 2
  fi

  # Get absolute path
  local target_abs
  target_abs=$(cd "$(dirname "$target_path")" && pwd)/$(basename "$target_path")

  # Execute based on mode
  if $CHECK_ALL || [[ -d "$target_abs" ]]; then
    if [[ ! -d "$target_abs" ]]; then
      error "With --all flag, target must be a directory: $target_abs"
      exit 2
    fi
    verify_all_packages "$target_abs"
  else
    if [[ ! -f "$target_abs" ]]; then
      error "Target must be a file: $target_abs"
      exit 2
    fi
    verify_package "$target_abs"
  fi

  local result=$?

  # Print summary for single package verification
  if ! $CHECK_ALL && [[ ! -d "$target_path" ]]; then
    print_summary
  fi

  exit $result
}

main "$@"
