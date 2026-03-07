#!/usr/bin/env bash
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

set -euo pipefail

readonly SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
# shellcheck source=lib/macos-binary-utils.sh
source "${SCRIPT_DIR}/lib/macos-binary-utils.sh"

usage() {
  cat <<'USAGE'
Usage: package-macos-cli-tarball.sh --triple <rust-target> --arch <arm64|x86_64> [--build-dir DIR] [--out-dir DIR]

Copies the macOS CLI binaries into a release tarball, rewrites any leaked
/libiconv.2.dylib Nix store reference to /usr/lib/libiconv.2.dylib, and fails
if any /nix/store dylib remains afterwards.
USAGE
}

require_macos_tools() {
  if [[ "${AH_MACOS_SKIP_PLATFORM_CHECK:-false}" == "true" ]]; then
    return 0
  fi

  if [[ "$(uname -s)" != "Darwin" ]]; then
    printf 'This script must run on macOS.\n' >&2
    exit 1
  fi

  command -v "${AH_MACOS_INSTALL_NAME_TOOL_BIN:-/usr/bin/install_name_tool}" >/dev/null 2>&1 || {
    printf 'install_name_tool is required.\n' >&2
    exit 1
  }

  command -v "${AH_MACOS_CODESIGN_BIN:-/usr/bin/codesign}" >/dev/null 2>&1 || {
    printf 'codesign is required.\n' >&2
    exit 1
  }
}

rewrite_system_libiconv() {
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

verify_binary_is_portable() {
  local binary="$1"
  local remaining

  remaining="$(list_nix_store_dylibs "$binary")"
  if [[ -n "$remaining" ]]; then
    printf 'Found unexpected /nix/store dylibs in %s:\n%s\n' "$binary" "$remaining" >&2
    return 1
  fi
}

main() {
  local triple=""
  local arch_name=""
  local build_dir=""
  local out_dir=""

  while [[ $# -gt 0 ]]; do
    case "$1" in
      --triple)
        triple="${2:-}"
        shift 2
        ;;
      --arch)
        arch_name="${2:-}"
        shift 2
        ;;
      --build-dir)
        build_dir="${2:-}"
        shift 2
        ;;
      --out-dir)
        out_dir="${2:-}"
        shift 2
        ;;
      -h|--help)
        usage
        exit 0
        ;;
      *)
        printf 'Unknown argument: %s\n' "$1" >&2
        usage >&2
        exit 1
        ;;
    esac
  done

  [[ -n "$triple" && -n "$arch_name" ]] || {
    usage >&2
    exit 1
  }

  require_macos_tools

  if [[ -z "$build_dir" ]]; then
    build_dir="target/${triple}/release"
  fi
  if [[ -z "$out_dir" ]]; then
    out_dir="ah-macos-${arch_name}"
  fi

  mkdir -p "$out_dir"

  local binary
  for binary in ah ah-fs-snapshots-daemon; do
    cp "${build_dir}/${binary}" "${out_dir}/${binary}"
    chmod u+w "${out_dir}/${binary}"
    rewrite_system_libiconv "${out_dir}/${binary}"
    verify_binary_is_portable "${out_dir}/${binary}"
  done

  tar czf "${out_dir}.tar.gz" "$out_dir"
}

main "$@"
