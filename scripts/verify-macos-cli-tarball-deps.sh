#!/usr/bin/env bash
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

set -euo pipefail

readonly SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
# shellcheck source=lib/macos-binary-utils.sh
source "${SCRIPT_DIR}/lib/macos-binary-utils.sh"

usage() {
  cat <<'USAGE'
Usage: verify-macos-cli-tarball-deps.sh <path-to-ah-macos-*.tar.gz>

Extracts a macOS CLI tarball and fails if ah or ah-fs-snapshots-daemon still
contain any /nix/store dylib references.
USAGE
}

main() {
  local tarball="${1:-}"
  [[ -n "$tarball" ]] || {
    usage >&2
    exit 1
  }

  local tmpdir
  tmpdir="$(mktemp -d)"
  trap "rm -rf $(printf '%q' "$tmpdir")" EXIT

  tar -xzf "$tarball" -C "$tmpdir"

  local root_dir=""
  root_dir="$(find "$tmpdir" -mindepth 1 -maxdepth 1 -type d | head -n 1)"
  [[ -n "$root_dir" ]] || {
    printf 'Could not find extracted tarball directory in %s\n' "$tarball" >&2
    exit 1
  }

  local binary deps
  for binary in ah ah-fs-snapshots-daemon; do
    [[ -f "${root_dir}/${binary}" ]] || {
      printf 'Expected %s in %s\n' "$binary" "$tarball" >&2
      exit 1
    }

    deps="$(list_nix_store_dylibs "${root_dir}/${binary}")"
    if [[ -n "$deps" ]]; then
      printf 'Found unexpected /nix/store dylibs in %s:\n%s\n' "${root_dir}/${binary}" "$deps" >&2
      exit 1
    fi
  done
}

main "$@"
