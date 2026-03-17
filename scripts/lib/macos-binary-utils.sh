#!/usr/bin/env bash
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

# Helpers for classifying files bundled into macOS release artifacts.
#
# References:
#   - Mach-O File Format
#     https://developer.apple.com/documentation/kernel/mach-o

is_macho_file() {
  local candidate="$1"

  [[ -f "$candidate" ]] || return 1

  local file_type
  file_type=$(file -b "$candidate" 2>/dev/null || true)

  [[ "$file_type" == *"Mach-O"* ]]
}

should_verify_cli_code_object() {
  local candidate="$1"

  [[ -f "$candidate" && -x "$candidate" ]] || return 1
  is_macho_file "$candidate"
}

list_macho_dylibs() {
  local candidate="$1"

  [[ -f "$candidate" ]] || return 1

  if [[ -n "${AH_MACOS_DYLIB_LISTER:-}" ]]; then
    "${AH_MACOS_DYLIB_LISTER}" "$candidate"
    return 0
  fi

  if command -v otool >/dev/null 2>&1; then
    otool -L "$candidate" | sed -n '2,$s/^[[:space:]]*\([^[:space:]]*\).*/\1/p'
    return 0
  fi

  if command -v llvm-objdump >/dev/null 2>&1; then
    llvm-objdump --macho --dylibs-used "$candidate" | sed -n '2,$s/^[[:space:]]*//p'
    return 0
  fi

  printf 'No macOS dylib inspection tool found for %s\n' "$candidate" >&2
  return 1
}

list_nix_store_dylibs() {
  local candidate="$1"

  list_macho_dylibs "$candidate" | grep '^/nix/store/' || true
}

# Rewrite /nix/store libiconv references to the system /usr/lib/libiconv.2.dylib.
# Re-signs the binary with an ad-hoc signature afterwards (install_name_tool
# invalidates the existing code signature).
rewrite_nix_refs_to_system() {
  local binary="$1"
  local install_name_tool_bin="${AH_MACOS_INSTALL_NAME_TOOL_BIN:-/usr/bin/install_name_tool}"
  local codesign_bin="${AH_MACOS_CODESIGN_BIN:-/usr/bin/codesign}"
  local needs_resign=false
  local dep

  while IFS= read -r dep; do
    [[ -n "$dep" ]] || continue

    case "$dep" in
    /nix/store/*/lib/libiconv.2.dylib)
      "$install_name_tool_bin" -change "$dep" /usr/lib/libiconv.2.dylib "$binary"
      needs_resign=true
      ;;
    esac
  done < <(list_nix_store_dylibs "$binary")

  if [[ "$needs_resign" == "true" ]]; then
    "$codesign_bin" --force --sign - "$binary"
  fi
}

# Verify that a binary has no remaining /nix/store dylib references.
verify_no_nix_refs() {
  local binary="$1"
  local remaining

  remaining="$(list_nix_store_dylibs "$binary")"
  if [[ -n "$remaining" ]]; then
    printf 'ERROR: %s still references /nix/store dylibs:\n%s\n' "$binary" "$remaining" >&2
    return 1
  fi
}
