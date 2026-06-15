# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# SC15 — NixOS cluster aggregator.
#
# Produces a Nix attribute set whose attrs are the per-role NixOS
# system closures the harness ships into Incus. The actual Incus
# image builds (the .squashfs + metadata.tar each role wants in
# `incus image import`) are wired in `flake.nix` under
# `packages.x86_64-linux.sc15-images`. This file is the role
# inventory those builds consume.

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
