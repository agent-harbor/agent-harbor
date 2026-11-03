#!/usr/bin/env bash
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

# Helpers for classifying files bundled into macOS release artifacts.
#
# References:
#   - Mach-O File Format
#     https://developer.apple.com/documentation/kernel/mach-o

# The Nix store directory whose paths are non-portable in a shipped binary.
# Nix exports NIX_STORE inside builds; it is always /nix/store in practice, and
# the unit tests point it at a scratch directory so they can model store paths.
nix_store_dir() {
  printf '%s' "${NIX_STORE:-/nix/store}"
}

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

  list_macho_dylibs "$candidate" | awk -v store="$(nix_store_dir)/" 'index($0, store) == 1' || true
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

# List the /nix/store LC_RPATH entries of a Mach-O binary (one per line).
list_nix_store_rpaths() {
  local binary="$1"
  list_macho_rpaths "$binary" | awk -v store="$(nix_store_dir)/" 'index($0, store) == 1' || true
}

# Delete the /nix/store LC_RPATH entries of a binary that loads nothing through
# @rpath, then re-sign it ad hoc (install_name_tool invalidates the signature).
# The dev shell's RUSTFLAGS bake an onnxruntime rpath into every binary cargo
# builds there (nix/devshell.nix). A binary that does not link onnxruntime, such
# as ah-background built on its own, never uses it, and a shipped binary must not
# point into /nix/store (specs/Packaging.md, "Binary Portability Requirements").
# A binary that does load @rpath dylibs keeps its rpaths: bundle_onnxruntime_closure
# and electron-app/build-resources/afterPack.cjs replace them with the bundled
# closure. Prints nothing and changes nothing when there is no such rpath.
drop_unused_nix_store_rpaths() {
  local binary="$1"
  local install_name_tool_bin="${AH_MACOS_INSTALL_NAME_TOOL_BIN:-/usr/bin/install_name_tool}"
  local codesign_bin="${AH_MACOS_CODESIGN_BIN:-/usr/bin/codesign}"

  # Captured first: `grep -q` exiting early would SIGPIPE the lister, and under
  # pipefail that would read as "no @rpath dependency".
  local deps
  deps="$(list_macho_dylibs "$binary")" || return 1
  if grep -q '^@rpath/' <<<"$deps"; then
    return 0
  fi

  local -a store_rpaths=()
  local rp
  while IFS= read -r rp; do
    [[ -n "$rp" ]] && store_rpaths+=("$rp")
  done < <(list_nix_store_rpaths "$binary")
  [[ ${#store_rpaths[@]} -gt 0 ]] || return 0

  for rp in "${store_rpaths[@]}"; do
    "$install_name_tool_bin" -delete_rpath "$rp" "$binary"
  done
  "$codesign_bin" --force --sign - "$binary"
}

# Make a binary's @rpath/libonnxruntime.<ver>.dylib load resolvable on machines
# without /nix/store, by bundling the relocatable ONNX Runtime dylib closure next
# to it. `closure_src` is the flat, @loader_path-relative closure produced by the
# `onnxruntime-portable` Nix derivation (staged at nix-out/onnxruntime/lib). The
# closure is copied once into `<dest_dir>/lib`; then on `binary` we drop any baked
# /nix/store rpath (the dev shell's RUSTFLAGS bakes one for local/CI runs, useless
# and unclean in a shipped artifact), add a @loader_path/lib rpath, and re-sign
# (install_name_tool invalidates the signature). Ad-hoc signature to match the
# tarball's other binaries; a hardened/Developer-ID packaging path would pass its
# identity via AH_MACOS_CODESIGN_IDENTITY instead. No-op for binaries that do not
# load onnxruntime via @rpath (e.g. ah-fs-snapshots-daemon).
bundle_onnxruntime_closure() {
  local binary="$1" dest_dir="$2" closure_src="$3"
  local install_name_tool_bin="${AH_MACOS_INSTALL_NAME_TOOL_BIN:-/usr/bin/install_name_tool}"
  local codesign_bin="${AH_MACOS_CODESIGN_BIN:-/usr/bin/codesign}"
  local identity="${AH_MACOS_CODESIGN_IDENTITY:--}" # ad-hoc unless an identity is given

  list_macho_dylibs "$binary" | grep -q '^@rpath/libonnxruntime' || return 0

  if [[ ! -d "$closure_src" ]]; then
    printf 'ERROR: onnxruntime closure not found at %s (run: just build-onnxruntime-portable-darwin)\n' \
      "$closure_src" >&2
    return 1
  fi

  # Copy the closure once (subsequent binaries that share it reuse the same lib/).
  if ! compgen -G "$dest_dir/lib/libonnxruntime.*.dylib" >/dev/null; then
    mkdir -p "$dest_dir/lib"
    cp "$closure_src"/*.dylib "$dest_dir/lib/"
    chmod u+w "$dest_dir/lib/"*.dylib
    "$codesign_bin" --force --sign "$identity" "$dest_dir/lib/"*.dylib
  fi

  local rp
  while IFS= read -r rp; do
    [[ -n "$rp" ]] || continue
    "$install_name_tool_bin" -delete_rpath "$rp" "$binary" 2>/dev/null || true
  done < <(list_nix_store_rpaths "$binary")

  "$install_name_tool_bin" -add_rpath "@loader_path/lib" "$binary"
  "$codesign_bin" --force --sign "$identity" "$binary"
}
