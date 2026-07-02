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

# List the LC_RPATH entries of a Mach-O binary (one per line).
list_macho_rpaths() {
  local binary="$1"
  [[ -f "$binary" ]] || return 0

  if command -v otool >/dev/null 2>&1; then
    # Each LC_RPATH load command prints a `path <value> (offset N)` line.
    otool -l "$binary" 2>/dev/null | awk '
      /cmd LC_RPATH/ { inrpath = 1; next }
      inrpath && /path / { print $2; inrpath = 0 }
    '
  fi
}

# Verify that every @rpath/<name> dylib a binary loads is resolvable using the
# binary's own LC_RPATH entries (with @loader_path / @executable_path expanded to
# the binary's own directory — the layout we ship, where `ah` and its dylibs are
# colocated under Contents/Resources/cli). Fails (return 1) if any @rpath dep has
# no matching file on any rpath. This is the bundle-time guard that catches an
# onnxruntime (or any) dylib that was linked but never bundled — the exact class
# of failure that shipped `ah` binaries hit in the field with
#   dyld: Library not loaded: @rpath/libonnxruntime.<ver>.dylib
verify_rpath_resolvable() {
  local binary="$1"
  local bindir
  bindir="$(cd "$(dirname "$binary")" && pwd)"

  local -a rpaths=()
  local rp
  while IFS= read -r rp; do
    [[ -n "$rp" ]] || continue
    # Expand loader-relative anchors to the binary's directory.
    rp="${rp//@loader_path/$bindir}"
    rp="${rp//@executable_path/$bindir}"
    rpaths+=("$rp")
  done < <(list_macho_rpaths "$binary")

  local dep name resolved unresolved=0
  while IFS= read -r dep; do
    [[ "$dep" == @rpath/* ]] || continue
    name="${dep#@rpath/}"
    resolved=0
    for rp in "${rpaths[@]}"; do
      if [[ -f "$rp/$name" ]]; then
        resolved=1
        break
      fi
    done
    if [[ "$resolved" -ne 1 ]]; then
      printf 'ERROR: %s loads %s but no LC_RPATH resolves it (rpaths: %s)\n' \
        "$binary" "$dep" "${rpaths[*]:-<none>}" >&2
      unresolved=1
    fi
  done < <(list_macho_dylibs "$binary")

  return "$unresolved"
}
