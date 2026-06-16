#!/usr/bin/env bash
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# SC29 (Linux-Build-Host-Required-Work §2): build + import the SC15
# per-role Incus images that `run.sh` launches the cluster from.
#
# Each role is a flake nixosConfiguration `sc15-<role>` (wired in
# nix/sc15-role-images.nix, with the `ah` overlay applied). This script
# converts each to an Incus lxc image (rootfs + metadata tarballs via
# nixos-generators) and imports it under the `sc15-<role>` alias.
#
# Usage:
#   ./build-role-images.sh                 # build + import every role
#   ./build-role-images.sh ah-host mock-cloud   # a subset
#
# `nixos-generate` must be reachable (we use `nix run nixpkgs#...`).
# Incus must be reachable (run inside `sg incus-admin -c ...` or as a
# user in the incus-admin group).
set -euo pipefail

HERE="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO="$(cd "$HERE/../../.." && pwd)"

ALL_ROLES=(ah-host ah-executor k3s-control k3s-worker nomad-server nomad-client mock-cloud)
if [ "$#" -gt 0 ]; then
  ROLES=("$@")
else
  ROLES=("${ALL_ROLES[@]}")
fi

log() { printf '[sc15-role-images] %s\n' "$*" >&2; }

cd "$REPO"

for role in "${ROLES[@]}"; do
  cfg="sc15-${role}"
  log "building role image: ${cfg}"
  rootfs_dir="$(mktemp -d)"
  meta_dir="$(mktemp -d)"

  # nixos-generate's `--flake <ref>#<attr>` resolves <attr> against
  # `nixosConfigurations` itself, so pass the bare config name.
  nix run --accept-flake-config nixpkgs#nixos-generators -- \
    --format lxc --flake ".#${cfg}" -o "${rootfs_dir}/out"
  nix run --accept-flake-config nixpkgs#nixos-generators -- \
    --format lxc-metadata --flake ".#${cfg}" -o "${meta_dir}/out"

  rootfs="$(ls "${rootfs_dir}/out"/tarball/*.tar.* | head -1)"
  meta="$(ls "${meta_dir}/out"/tarball/*.tar.* | head -1)"
  [ -n "$rootfs" ] && [ -n "$meta" ] || {
    log "FAILED to locate tarballs for ${cfg}"
    exit 1
  }

  log "importing ${cfg} (replacing any existing alias)"
  incus image delete "${cfg}" >/dev/null 2>&1 || true
  incus image import "$meta" "$rootfs" --alias "${cfg}"

  rm -rf "${rootfs_dir}" "${meta_dir}"
done

log "done. Imported SC15 role images:"
incus image list --format csv -c l | grep '^sc15-' || true
