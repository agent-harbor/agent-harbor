# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# SC15 — NixOS cluster aggregator.
#
# Produces a Nix attribute set whose attrs are the per-role NixOS
# system closures the harness ships into Incus. The actual Incus
# image builds (the .squashfs + metadata.tar each role wants in
# `incus image import`) are intended to be wired in `flake.nix`
# under `packages.<system>.sc15-images`. This file is the role
# inventory those builds consume.
#
# Status (SC26, 2026-06-15): the `flake.nix` wiring is not yet
# in place. The role inventory + per-role NixOS modules below are
# complete and consumed by the SC15 design doc, but `run.sh`
# currently launches stock `images:nixos/unstable` Incus instances
# which lack `pkgs.ah` and the per-role systemd units. Until the
# wiring lands, scenarios that need a running `ah` binary inside
# `ah-host` SKIP cleanly via the POSIX exit-77 contract added in
# SC24 (commit 92809643d). The substrate-readiness probe
# (`substrate-readiness.sh`) runs end-to-end on both x86_64-linux
# and aarch64-linux Tart VMs and is the actual upstream-of-run.sh
# acceptance gate today. See specs/Public/SC16-Stabilization-Report.md
# §"SC15 deferred image wiring" for the closeout note.

{
  nixpkgs,
  system ? "x86_64-linux",
}:

let
  pkgs = import nixpkgs { inherit system; };

  mkRole =
    nixosConfig:
    pkgs.nixos {
      imports = [ nixosConfig ];
    };
in
{
  ah-host = mkRole ./nixos-configs/ah-host.nix;
  ah-executor = mkRole ./nixos-configs/ah-executor.nix;
  k3s-control = mkRole ./nixos-configs/k3s-control.nix;
  k3s-worker = mkRole ./nixos-configs/k3s-worker.nix;
  nomad-server = mkRole ./nixos-configs/nomad-server.nix;
  nomad-client = mkRole ./nixos-configs/nomad-client.nix;
  mock-cloud = mkRole ./nixos-configs/mock-cloud.nix;
}
