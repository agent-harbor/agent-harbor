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
    -h | --help)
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
  # `oq` is the bundled Org query/schema CLI (scripts/build-oq-from-cargo-lock.py,
  # run by the build-cli-darwin-* recipes); `ah` finds it beside itself, or
  # beside the target of the Homebrew bin/ symlink, and names it in AH_OQ_BIN.
  # `ah-mcp-connector` is the built-in SaaS connector server; the Connector Tool
  # Gateway starts it only from beside `ah` (or beside the target of that
  # symlink; decision S, specs/Department-SaaS-Connectors.md).
  for binary in ah ah-fs-snapshots-daemon ah-mcp-connector oq; do
    cp "${build_dir}/${binary}" "${out_dir}/${binary}"
    chmod u+w "${out_dir}/${binary}"
    rewrite_nix_refs_to_system "${out_dir}/${binary}"
    verify_no_nix_refs "${out_dir}/${binary}"
  done

  # `ah` links ONNX Runtime as @rpath/libonnxruntime.<ver>.dylib (fastembed ->
  # ah-semantic-index, plus the voice neural-vad-onnx feature). On a machine
  # without /nix/store that dylib is unreachable and `ah` aborts at load, so bundle
  # the relocatable closure next to the binary with a @loader_path/lib rpath — the
  # same self-contained layout the Electron .app uses. See 0.5.0 M2.
  local closure_src="${AH_ONNXRUNTIME_CLOSURE_DIR:-nix-out/onnxruntime/lib}"
  for binary in ah ah-fs-snapshots-daemon; do
    bundle_onnxruntime_closure "${out_dir}/${binary}" "${out_dir}" "${closure_src}"
  done

  # Guard: fail if any bundled binary still has an unresolved @rpath dylib
  # (closure not staged) or a remaining /nix/store reference.
  for binary in ah ah-fs-snapshots-daemon ah-mcp-connector oq; do
    verify_rpath_resolvable "${out_dir}/${binary}"
    verify_no_nix_refs "${out_dir}/${binary}"
  done

  tar czf "${out_dir}.tar.gz" "$out_dir"
}

main "$@"
