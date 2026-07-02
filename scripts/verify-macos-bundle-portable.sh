#!/usr/bin/env bash
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

# Bundle-time guard for macOS app-bundle binaries.
#
# For each binary argument, fail if:
#   - it loads an @rpath/<name> dylib that none of its LC_RPATH entries resolve
#     (the exact failure shipped `ah` binaries hit in the field:
#      `dyld: Library not loaded: @rpath/libonnxruntime.<ver>.dylib`), or
#   - it still references any /nix/store dylib (non-portable on machines w/o Nix).
#
# Run after the dylib closure has been staged next to the binary and the rpath
# added (see electron-app/build-resources/afterPack.cjs). Intentionally NOT part
# of fix-macos-nix-refs.sh, which runs earlier on raw pre-bundle binaries where
# @rpath deps are still expected to be unresolved.
#
# Usage:
#   ./scripts/verify-macos-bundle-portable.sh <binary> [binary...]

set -euo pipefail

readonly SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
# shellcheck source=lib/macos-binary-utils.sh
source "${SCRIPT_DIR}/lib/macos-binary-utils.sh"

if [[ $# -eq 0 ]]; then
  echo "Usage: $0 <binary> [binary...]" >&2
  exit 1
fi

status=0
for binary in "$@"; do
  if [[ ! -f "$binary" ]]; then
    echo "ERROR: $binary not found" >&2
    status=1
    continue
  fi
  if ! is_macho_file "$binary"; then
    continue
  fi
  verify_rpath_resolvable "$binary" || status=1
  verify_no_nix_refs "$binary" || status=1
done

if [[ "$status" -eq 0 ]]; then
  echo "Bundle portability check passed for: $*"
fi
exit "$status"
