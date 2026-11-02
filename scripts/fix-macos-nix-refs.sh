#!/usr/bin/env bash
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

# Rewrite /nix/store dylib references to system paths in macOS Mach-O binaries.
#
# Cargo-built binaries in a Nix shell link against /nix/store/…/libiconv.2.dylib,
# which doesn't exist on standard macOS installations. This script rewrites those
# references to /usr/lib/libiconv.2.dylib (which ships with every macOS) and
# re-signs the binary with an ad-hoc signature. It also deletes the /nix/store
# LC_RPATH the dev shell bakes into every binary from those that load nothing
# through @rpath (drop_unused_nix_store_rpaths in lib/macos-binary-utils.sh).
#
# Usage:
#   ./scripts/fix-macos-nix-refs.sh <binary> [binary...]
#
# The script is a no-op for binaries that have no /nix/store references.

set -euo pipefail

readonly SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
# shellcheck source=lib/macos-binary-utils.sh
source "${SCRIPT_DIR}/lib/macos-binary-utils.sh"

if [[ $# -eq 0 ]]; then
  echo "Usage: $0 <binary> [binary...]" >&2
  exit 1
fi

for binary in "$@"; do
  if [[ ! -f "$binary" ]]; then
    echo "Warning: $binary not found, skipping" >&2
    continue
  fi
  if ! is_macho_file "$binary"; then
    continue
  fi
  rewrite_nix_refs_to_system "$binary"
  drop_unused_nix_store_rpaths "$binary"
  verify_no_nix_refs "$binary"
done
