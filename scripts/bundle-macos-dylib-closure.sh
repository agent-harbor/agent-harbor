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
#   3. gives every dylib a loader-relative install name, deletes /nix/store
#      LC_RPATH entries and, where the file loaded anything through `@rpath`,
#      adds the bundle's own rpath (`@loader_path/lib` from <cli-dir>,
#      `@loader_path` inside lib/), so `@rpath` keeps resolving inside the
#      bundle without the store;
#   4. verifies that no /nix/store reference or unresolvable @rpath dependency
#      remains (`verify_no_nix_refs`, `verify_rpath_resolvable`).
#
# When nothing needed bundling, <cli-dir>/lib is not left behind.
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
#   ./scripts/bundle-macos-dylib-closure.sh <cli-dir> [--lib-subpath <rel>]
#
# `--lib-subpath` names the closure directory relative to <cli-dir> (default
# `lib`). The fleet's standalone `ah` (scripts/fleet_sign_macos.py,
# specs/Packaging.md PKG-AREQ9 item 5) keeps its executables in `bin/` and the
# closure beside it in `lib/`, so it passes `../lib`, and the executables
# reference `@loader_path/../lib/<name>`. Only a path below <cli-dir>'s parent
# without `.` segments other than one leading `..` is accepted.
#
# An `@rpath/<name>` dependency is found through the file's own LC_RPATH entries
# (`@loader_path` and `@executable_path` expanded to its directory), which is
# where dyld looks for it. The flake links ONNX Runtime that way
# (`@rpath/libonnxruntime.<ver>.dylib`) and gives the darwin `ah` an LC_RPATH to
# the Nix onnxruntime lib dir for it (onnxruntimeDarwinRpathEnv in
# nix/packages.nix). A binary with no LC_RPATH leading to the library would not
# load outside the bundle either, so that is a hard error, not a search of
# other directories.

set -euo pipefail

readonly SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
# shellcheck source=lib/macos-binary-utils.sh
source "${SCRIPT_DIR}/lib/macos-binary-utils.sh"

usage() {
  echo "Usage: $0 <cli-dir> [--lib-subpath <rel>]" >&2
  exit 2
}

LIB_SUBPATH="lib"
if [[ $# -eq 3 && "$2" == "--lib-subpath" ]]; then
  LIB_SUBPATH="$3"
elif [[ $# -ne 1 ]]; then
  usage
fi
case "$LIB_SUBPATH" in
"" | /* | */ | *//* | ./* | */./* | */. | */../* | */.. | .. | . | *$'\n'*)
  echo "ERROR: --lib-subpath must be a relative directory below <cli-dir> or beside it (../<name>), got '$LIB_SUBPATH'" >&2
  exit 2
  ;;
esac
readonly LIB_SUBPATH

readonly CLI_DIR="$(cd "$1" && pwd)"
mkdir -p "$CLI_DIR/$LIB_SUBPATH"
# Canonical, so that `dirname` of a bundled file compares equal to it.
LIB_DIR="$(cd "$CLI_DIR/$LIB_SUBPATH" && pwd)"
readonly LIB_DIR
readonly INSTALL_NAME_TOOL="${AH_MACOS_INSTALL_NAME_TOOL_BIN:-install_name_tool}"
readonly OTOOL="${AH_MACOS_OTOOL_BIN:-otool}"
STORE_DIR="$(nix_store_dir)"
readonly STORE_DIR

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
    printf '@loader_path/%s' "$LIB_SUBPATH"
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

# Hidden files too: makeWrapper's real executable is `bin/.ah-wrapped`.
for candidate in "$CLI_DIR"/* "$CLI_DIR"/.[!.]* "$LIB_DIR"/*; do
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
  uses_rpath=""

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

    [[ "$dep" == @rpath/* ]] && uses_rpath=1
    name="$(basename "$dep")"
    real="$(resolve_dep "$file" "$dep")"
    if [[ -z "$real" ]]; then
      if [[ -f "$LIB_DIR/$name" ]]; then
        real="$LIB_DIR/$name"
      else
        echo "ERROR: $file depends on $dep, which cannot be resolved" >&2
        if [[ "$dep" == @rpath/* ]]; then
          rpaths="$(list_macho_rpaths "$file" | paste -sd ' ' -)"
          echo "  LC_RPATH entries searched: ${rpaths:-<none>}" >&2
          echo "  Link the binary with an LC_RPATH to the directory that holds $name" >&2
          echo "  (for ONNX Runtime: onnxruntimeDarwinRpathEnv in nix/packages.nix)." >&2
        fi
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
  # References are rewritten to `$prefix/<name>` above, so this rpath is not
  # needed to load them; it keeps `@rpath` lookups the code makes at run time
  # (dlopen) inside the bundle. Added after the store rpaths are deleted,
  # which frees the load-command space a new entry needs.
  # (The rpath list is captured first: `grep -q` exiting early in a pipeline
  # can fail the producer under pipefail and add a duplicate entry.)
  if [[ -n "$uses_rpath" ]]; then
    current_rpaths="$(list_macho_rpaths "$file")"
    if ! grep -qxF -- "$prefix" <<<"$current_rpaths"; then
      "$INSTALL_NAME_TOOL" -add_rpath "$prefix" "$file"
    fi
  fi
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
bundled_count="$(find "$LIB_DIR" -maxdepth 1 -type f | wc -l | tr -d ' ')"
# A binary that links only system libraries (`ah-background` in the
# Background Process bundle) leaves lib/ empty. Remove it rather than ship an
# empty directory inside the signed bundle (`rmdir` refuses a non-empty one).
if [[ "$bundled_count" -eq 0 ]]; then
  rmdir "$LIB_DIR"
fi
echo "Bundled ${bundled_count} dylibs for ${CLI_DIR}"
