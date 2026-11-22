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
# in a scratch directory under this tree, removed by an EXIT trap: the collector
# drops a root whose link is gone, so nothing outlives the caller. The directory is
# canonical because a symlink in the out-link path is what Nix refuses for lock
# files (see scripts/nix-override-shim.sh); roots get the same treatment.
#
# They live under the tree and never in TMPDIR, because `--out-link` records an
# *indirect* root: a link under /nix/var/nix/gcroots/auto pointing at the out-link,
# which the daemon resolves when it decides what is live. A systemd service with
# `PrivateTmp=yes` gets its own /tmp and /var/tmp, so an out-link there is readable
# by the build and dangling for the daemon -- and a root the daemon cannot resolve
# is silently ignored, which leaves the output collectable the moment the build
# returns. Every self-hosted runner here is such a service
# (`systemctl show github-runner-agent-harbor-001 -p PrivateTmp` prints yes), which
# is why `lint` failed `unrooted_path_is_deleted_rooted_path_is_kept` on
# gpu-server-001 while the same script passed in a shell on that host: run inside
# `systemd-run -p PrivateTmp=yes`, `nix-store --delete` took a rooted path; run
# outside it, the same delete was refused.

# A CI job can keep its outputs rooted across steps by exporting
# AH_NIX_JOB_GC_ROOTS_DIR: an existing directory under the checkout that the job
# created and removes in its last step. The roots then outlive the recipe. The
# macOS release job needs this: "Build Electron App" and "Package CLI tarball"
# both stage `onnxruntime-portable`, and in dry run 44885723023 an auto-GC took
# the first step's output once its recipe exited, so the second rebuilt the same
# derivation for 38 minutes. The same directory rules apply as for the scratch
# directory below, so a value the daemon may not resolve is refused, not used.

# Create the roots directory and arrange its removal when this shell exits. Not
# for a subshell: its EXIT trap would remove the roots when the subshell ends, and
# `$(...)` around a later `ah_nix_build_rooted` runs in one. With
# AH_NIX_JOB_GC_ROOTS_DIR set, use that directory and leave its removal to the job.
ah_nix_gc_roots_begin() {
  local tree parent
  if [[ -n "${AH_NIX_JOB_GC_ROOTS_DIR:-}" ]]; then
    ah_nix_gc_roots_use_job_dir "$AH_NIX_JOB_GC_ROOTS_DIR"
    return
  fi
  # This tree: not $PWD, which a caller may have moved, and not TMPDIR, which may
  # be private to the service running the build (see above). `target/` is ignored
  # by Git, and canonical here because `mkdir -p` accepts a symlinked `target`.
  tree="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd -P)" || return 1
  mkdir -p "$tree/target" || return 1
  parent="$(cd "$tree/target" && pwd -P)" || return 1
  AH_NIX_GC_ROOTS_DIR="$(mktemp -d "${parent}/ah-nix-gc-roots.XXXXXX")" || return 1
  trap 'rm -rf -- "$AH_NIX_GC_ROOTS_DIR"' EXIT
}

# Validate a job-scoped roots directory and select it. It must be absolute,
# existing and canonical (no symlink anywhere in it, as for the scratch
# directory), and outside TMPDIR, which a runner service may keep private from
# the Nix daemon (see the header).
ah_nix_gc_roots_use_job_dir() {
  local dir="$1" canonical tmp
  if [[ "$dir" != /* || ! -d "$dir" ]]; then
    echo "AH_NIX_JOB_GC_ROOTS_DIR must be an existing absolute directory: $dir" >&2
    return 1
  fi
  canonical="$(cd "$dir" && pwd -P)" || return 1
  if [[ "$canonical" != "${dir%/}" ]]; then
    echo "AH_NIX_JOB_GC_ROOTS_DIR must be canonical (no symlinks): $dir resolves to $canonical" >&2
    return 1
  fi
  for tmp in "${TMPDIR:-}" /tmp /private/tmp /var/tmp; do
    [[ -n "$tmp" && -d "$tmp" ]] || continue
    tmp="$(cd "$tmp" && pwd -P)" || continue
    if [[ "$canonical" == "$tmp" || "$canonical" == "$tmp"/* ]]; then
      echo "AH_NIX_JOB_GC_ROOTS_DIR must not be under $tmp, which the Nix daemon may not see: $dir" >&2
      return 1
    fi
  done
  AH_NIX_GC_ROOTS_DIR="$canonical"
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
