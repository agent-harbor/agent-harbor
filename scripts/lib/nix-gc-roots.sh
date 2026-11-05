# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
# shellcheck shell=bash
#
# Keep a `nix build` output alive until the caller has finished with it.
#
# `nix build --no-link --print-out-paths` leaves its output with no garbage
# collector root once the command returns, and any later Nix command on the host
# can start an automatic collection (Nix's `min-free` setting). Release dry run
# 41948982353 lost `ah-portable-release` that way: built at 07:01, deleted by an
# auto-GC at 07:44 while the next output built, and `cp` then failed at 08:22 with
# `cannot stat .../bin/ah`.
#
# A caller sources this file and runs `ah_nix_gc_roots_begin` in its top-level
# shell, then calls `ah_nix_build_rooted` for each output. The roots are out-links
# in a private temporary directory, removed by an EXIT trap: the collector drops a
# root whose link is gone, so nothing outlives the caller. The directory is
# canonical because a symlink in the out-link path is what Nix refuses for lock
# files (see scripts/nix-override-shim.sh); roots get the same treatment.

# Create the roots directory and arrange its removal when this shell exits. Not
# for a subshell: its EXIT trap would remove the roots when the subshell ends, and
# `$(...)` around a later `ah_nix_build_rooted` runs in one.
ah_nix_gc_roots_begin() {
  local parent
  parent="$(cd "${TMPDIR:-/tmp}" && pwd -P)" || return 1
  AH_NIX_GC_ROOTS_DIR="$(mktemp -d "${parent}/ah-nix-gc-roots.XXXXXX")" || return 1
  trap 'rm -rf -- "$AH_NIX_GC_ROOTS_DIR"' EXIT
}

# ah_nix_build_rooted <root-name> <nix build argument>...
# Print the output paths, each held by a root named after <root-name>. Use a
# distinct name per output: a second build under one name replaces the first root.
ah_nix_build_rooted() {
  local name="$1"
  shift
  if [[ -z "${AH_NIX_GC_ROOTS_DIR:-}" ]]; then
    echo "ah_nix_build_rooted: call ah_nix_gc_roots_begin first" >&2
    return 1
  fi
  nix --extra-experimental-features 'nix-command flakes' build "$@" \
    --out-link "${AH_NIX_GC_ROOTS_DIR}/${name}" --print-out-paths
}
