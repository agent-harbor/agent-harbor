# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# SC29 (Linux-Build-Host-Required-Work §2): wire the SC15 per-role
# Incus images into the flake — the "deferred image wiring" that
# `tests/sc15-incus/cluster.nix` documents as "intended to be wired in
# flake.nix under packages.<system>.sc15-images".
#
# Each role under `tests/sc15-incus/nixos-configs/<role>.nix` imports
# `common.nix`, which pulls `pkgs.ah` into the system closure. As with
# the SC27 base image (`nix/sc27-base-images.nix`), a bare
# `inputs.nixpkgs` has no `ah` attribute, so we overlay the flake's own
# `ah` package into each role's `pkgs` via flake-parts `withSystem`.
#
# Exposes:
#   - flake.nixosConfigurations.sc15-<role>  (x86_64-linux)
#       so operators can
#       `nix build .#nixosConfigurations.sc15-<role>.config.system.build.toplevel`
#       and convert to an Incus lxc image (rootfs + metadata) with
#       `nixos-generate --format lxc` / `--format lxc-metadata`, then
#       `incus image import <meta> <rootfs> --alias sc15-<role>`.
#
# `tests/sc15-incus/scripts/build-role-images.sh` wraps the build +
# import for every role; `run.sh` launches each role from its
# `sc15-<role>` alias.

{ inputs, lib, withSystem, ... }:
{
  flake.nixosConfigurations =
    let
      nixpkgs = inputs.nixpkgs;
      roleModules = {
        "sc15-ah-host" = ../tests/sc15-incus/nixos-configs/ah-host.nix;
        "sc15-ah-executor" = ../tests/sc15-incus/nixos-configs/ah-executor.nix;
        "sc15-k3s-control" = ../tests/sc15-incus/nixos-configs/k3s-control.nix;
        "sc15-k3s-worker" = ../tests/sc15-incus/nixos-configs/k3s-worker.nix;
        "sc15-nomad-server" = ../tests/sc15-incus/nixos-configs/nomad-server.nix;
        "sc15-nomad-client" = ../tests/sc15-incus/nixos-configs/nomad-client.nix;
        "sc15-mock-cloud" = ../tests/sc15-incus/nixos-configs/mock-cloud.nix;
      };
      mkRole =
        roleModule:
        withSystem "x86_64-linux" (
          { self', ... }:
          nixpkgs.lib.nixosSystem {
            system = "x86_64-linux";
            modules = [
              roleModule
              (
                { lib, ... }:
                {
                  nixpkgs.overlays = [
                    (_final: _prev: {
                      ah = self'.packages.ah;
                    })
                  ];
                  # Nomad moved to the BSL-1.1 license (`bsl11`), which
                  # nixpkgs treats as unfree; the nomad-{server,client}
                  # roles use `pkgs.nomad`, so permit just that package.
                  nixpkgs.config.allowUnfreePredicate =
                    pkg: builtins.elem (lib.getName pkg) [ "nomad" ];
                }
              )
            ];
          }
        );
    in
    lib.mapAttrs (_name: mkRole) roleModules;
}
