#!/usr/bin/env bash
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

# Make the Mach-O files in a macOS app bundle's `cli/` directory self-contained.
#
# Nix-built binaries load their libraries (openssl, zlib, libc++, ONNX Runtime
# and its abseil/protobuf closure, ...) from absolute /nix/store paths or through
# /nix/store LC_RPATH entries. Inside `Agent Harbor.app` they must keep working
# after the bundle is copied to /Applications and the store paths are garbage
# collected, and on machines with no Nix at all. For every Mach-O file directly
# in <cli-dir> this script:
#
#   1. copies the transitive closure of non-system dylibs into <cli-dir>/lib,
#      walking dylib-to-dylib references to a fixpoint (abseil dylibs reference
#      each other several levels deep);
#   2. rewrites each reference to a loader-relative path: `@loader_path/lib/<n>`
#      from <cli-dir>, `@loader_path/<n>` between the bundled dylibs, and the
#      system `/usr/lib/libiconv.2.dylib` for Nix's libiconv (the convention of
#      scripts/lib/macos-binary-utils.sh `rewrite_nix_refs_to_system`);
#   3. gives every dylib a loader-relative install name and deletes /nix/store
#      LC_RPATH entries;
#   4. verifies that no /nix/store reference or unresolvable @rpath dependency
#      remains (`verify_no_nix_refs`, `verify_rpath_resolvable`).
#
# It generalises the `onnxruntime-portable` derivation in nix/packages.nix (which
# relocates ONNX Runtime alone, for electron-builder's afterPack.cjs to place
# next to a cargo-built `ah`) to every library a Nix-built binary links. It does
# not sign: install_name_tool invalidates signatures, and the caller signs the
# finished bundle (nix/macos-app.nix runs `rcodesign sign` over the whole app).
#
# Runs on macOS only (it needs otool and install_name_tool; inside Nix they come
# from darwin.cctools). Tool paths can be overridden for tests with
# AH_MACOS_INSTALL_NAME_TOOL_BIN and AH_MACOS_OTOOL_BIN.
#
# Mach-O load commands: https://developer.apple.com/documentation/kernel/mach-o
# dyld path tokens (@loader_path, @rpath): `man dyld` on macOS.
#
# Usage:
#   ./scripts/bundle-macos-dylib-closure.sh <cli-dir>

set -euo pipefail

readonly SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
# shellcheck source=lib/macos-binary-utils.sh
source "${SCRIPT_DIR}/lib/macos-binary-utils.sh"

if [[ $# -ne 1 ]]; then
  echo "Usage: $0 <cli-dir>" >&2
  exit 2
fi

readonly CLI_DIR="$(cd "$1" && pwd)"
readonly LIB_DIR="$CLI_DIR/lib"
readonly INSTALL_NAME_TOOL="${AH_MACOS_INSTALL_NAME_TOOL_BIN:-install_name_tool}"
readonly OTOOL="${AH_MACOS_OTOOL_BIN:-otool}"
STORE_DIR="$(nix_store_dir)"
readonly STORE_DIR

mkdir -p "$LIB_DIR"

# The install name (LC_ID_DYLIB) of a dylib, or nothing for an executable.
# `otool -D` prints the file name on the first line and the id on the second.
dylib_id() {
  "$OTOOL" -D "$1" 2>/dev/null | sed -n '2p'
}

# Resolve a dependency of $1 to an existing file, or print nothing.
# @loader_path in a bundled copy's LC_RPATH means the directory the library was
# copied FROM (its siblings there are not necessarily bundled yet), so it is
# expanded against the recorded source.
resolve_dep() {
  local file="$1" dep="$2" file_dir rp name
  file_dir="$(dirname "${source_of[$file]:-$file}")"
  case "$dep" in
  "$STORE_DIR"/*)
    [[ -f "$dep" ]] && printf '%s\n' "$dep"
    ;;
  @rpath/*)
    name="${dep#@rpath/}"
    while IFS= read -r rp; do
      [[ -n "$rp" ]] || continue
      rp="${rp//@loader_path/$file_dir}"
      rp="${rp//@executable_path/$file_dir}"
      if [[ -f "$rp/$name" ]]; then
        printf '%s\n' "$rp/$name"
        return 0
      fi
    done < <(list_macho_rpaths "$file")
    ;;
  esac
  return 0
}

# Prefix a file uses to reach the bundled closure.
loader_prefix_for() {
  if [[ "$(dirname "$1")" == "$LIB_DIR" ]]; then
    printf '@loader_path'
  else
    printf '@loader_path/lib'
  fi
}

declare -a queue=()
declare -A queued=()
# Bundled file name -> the canonical source it was copied from, and the same
# keyed by the bundled path (for resolve_dep).
declare -A origin=()
declare -A source_of=()

enqueue() {
  if [[ -z "${queued[$1]:-}" ]]; then
    queued[$1]=1
    queue+=("$1")
  fi
}

for candidate in "$CLI_DIR"/* "$LIB_DIR"/*; do
  [[ -f "$candidate" && ! -L "$candidate" ]] || continue
  is_macho_file "$candidate" || continue
  chmod u+w "$candidate"
  enqueue "$candidate"
done

if [[ ${#queue[@]} -eq 0 ]]; then
  echo "ERROR: no Mach-O files found in $CLI_DIR" >&2
  exit 1
fi

index=0
while [[ $index -lt ${#queue[@]} ]]; do
  file="${queue[$index]}"
  index=$((index + 1))
  prefix="$(loader_prefix_for "$file")"
  own_id="$(dylib_id "$file")"

  while IFS= read -r dep; do
    [[ -n "$dep" && "$dep" != "$own_id" ]] || continue
    case "$dep" in
    /usr/lib/* | /System/* | @loader_path/* | @executable_path/*)
      continue
      ;;
    "$STORE_DIR"/*/lib/libiconv.2.dylib)
      "$INSTALL_NAME_TOOL" -change "$dep" /usr/lib/libiconv.2.dylib "$file"
      continue
      ;;
    esac

    name="$(basename "$dep")"
    real="$(resolve_dep "$file" "$dep")"
    if [[ -z "$real" ]]; then
      if [[ -f "$LIB_DIR/$name" ]]; then
        real="$LIB_DIR/$name"
      else
        echo "ERROR: $file depends on $dep, which cannot be resolved" >&2
        exit 1
      fi
    fi

    bundled="$LIB_DIR/$name"
    real_canonical="$(readlink -f "$real")"
    if [[ ! -e "$bundled" ]]; then
      cp -L "$real" "$bundled"
      chmod u+w "$bundled"
      origin[$name]="$real_canonical"
      source_of[$bundled]="$real_canonical"
      enqueue "$bundled"
    elif [[ -n "${origin[$name]:-}" && "${origin[$name]}" != "$real_canonical" ]] &&
      ! cmp -s "${origin[$name]}" "$real_canonical"; then
      # Two different libraries with one file name cannot share a flat lib/.
      # (Compare the originals: the bundled copy has already been rewritten.)
      echo "ERROR: conflicting libraries named $name: ${origin[$name]} and $real_canonical" >&2
      exit 1
    fi
    "$INSTALL_NAME_TOOL" -change "$dep" "$prefix/$name" "$file"
  done < <(list_macho_dylibs "$file")

  if [[ -n "$own_id" ]]; then
    "$INSTALL_NAME_TOOL" -id "@loader_path/$(basename "$file")" "$file"
  fi
  while IFS= read -r rp; do
    [[ -n "$rp" ]] || continue
    "$INSTALL_NAME_TOOL" -delete_rpath "$rp" "$file"
  done < <(list_nix_store_rpaths "$file")
done

status=0
for file in "${queue[@]}"; do
  verify_no_nix_refs "$file" || status=1
  verify_rpath_resolvable "$file" || status=1
  if [[ -n "$(list_nix_store_rpaths "$file")" ]]; then
    echo "ERROR: $file still has a /nix/store LC_RPATH" >&2
    status=1
  fi
done

if [[ "$status" -ne 0 ]]; then
  exit "$status"
fi
echo "Bundled $(find "$LIB_DIR" -maxdepth 1 -type f | wc -l | tr -d ' ') dylibs for ${CLI_DIR}"
