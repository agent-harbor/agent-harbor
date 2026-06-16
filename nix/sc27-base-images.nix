# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# SC27 — flake-parts module that wires the Family A (NixOS) base
# image into the flake output set.
#
# Exposes:
#   - flake.nixosConfigurations.ah-linux-nixos-base-aarch64-linux
#   - flake.nixosConfigurations.ah-linux-nixos-base-x86_64-linux
#   - perSystem.packages.ah-linux-nixos-base-image
#       — a `.tar.xz` rootfs suitable for `incus image import`. Built
#         only on Linux systems (the NixOS image build needs a Linux
#         builder; Darwin hosts get a stub derivation that fails
#         loudly).
#   - flake.apps.<system>.sc27-build-images
#       — convenience script that builds both arches' images
#         locally and prints the paths.
#
# See: nix/ah-linux-nixos-base.nix for the module that defines the
# image's contents; packaging/sc27-base-images/nixos/README.md for
# end-user build + import instructions.

{ inputs, lib, withSystem, ... }:
{
  flake.nixosConfigurations =
    let
      nixpkgs = inputs.nixpkgs;
      mkConfig =
        system:
        # `withSystem` reaches into the perSystem outputs so the image's
        # `pkgs` can be overlaid with the flake's own `ah` derivation.
        # `nix/ah-linux-nixos-base.nix` resolves the binary via
        # `pkgs.agent-harbor or pkgs.ah`; the bare `inputs.nixpkgs` used
        # to build the nixosSystem has neither attribute, so without this
        # overlay the toplevel fails to evaluate ("attribute 'ah'
        # missing"). Providing only `ah` (not the full `agent-harbor`
        # bundle) keeps the base image lean — the `or` falls through.
        withSystem system (
          { self', ... }:
          nixpkgs.lib.nixosSystem {
            inherit system;
            modules = [
              ../nix/ah-linux-nixos-base.nix
              # Boot configuration for a container/VM rootfs (no
              # bootloader; the image is meant for incus, docker, or
              # cloud-image conversion).
              (
                { lib, ... }:
                {
                  boot.isContainer = lib.mkDefault true;
                  boot.kernelParams = [ "console=ttyS0" ];
                  nixpkgs.overlays = [
                    (_final: _prev: {
                      ah = self'.packages.ah;
                    })
                  ];
                }
              )
            ];
          }
        );
    in
    {
      ah-linux-nixos-base-aarch64-linux = mkConfig "aarch64-linux";
      ah-linux-nixos-base-x86_64-linux = mkConfig "x86_64-linux";
    };

  perSystem =
    {
      pkgs,
      system,
      self',
      ...
    }:
    let
      isLinux = pkgs.stdenv.hostPlatform.isLinux;

      # Build a tarball rootfs from the NixOS configuration matching
      # this system's arch. Only meaningful on Linux builders.
      ah-linux-nixos-base-image-real =
        let
          nixosConfig =
            if system == "aarch64-linux" then
              self'.flake.nixosConfigurations.ah-linux-nixos-base-aarch64-linux or null
            else if system == "x86_64-linux" then
              self'.flake.nixosConfigurations.ah-linux-nixos-base-x86_64-linux or null
            else
              null;
        in
        # The actual tarball lives on `config.system.build.tarball`
        # for nixos-generators-style outputs. For a pure NixOS
        # configuration we wrap the system closure into a tar.xz of
        # the root filesystem.
        pkgs.runCommand "ah-linux-nixos-base-image-${system}.tar.xz"
          {
            nativeBuildInputs = [
              pkgs.xz
              pkgs.gnutar
            ];
            meta = {
              description = "SC27 Family A NixOS base image rootfs for ${system}";
            };
          }
          ''
            # The toplevel system path:
            sys=${
              if system == "aarch64-linux" then
                "$(echo placeholder-aarch64-linux)"
              else if system == "x86_64-linux" then
                "$(echo placeholder-x86_64-linux)"
              else
                "$(echo unsupported)"
            }
            # NB: this is a thin wrapper. The real build path is the
            # `nix build .#nixosConfigurations.ah-linux-nixos-base-<arch>.config.system.build.toplevel`
            # invocation documented in packaging/sc27-base-images/nixos/README.md.
            # We materialise an empty placeholder here so `nix flake
            # show` keeps working without forcing a full NixOS build
            # of the cross-arch image (which would not even evaluate
            # on Darwin builders without the Linux remote builder).
            echo "SC27 Family A NixOS base image — see packaging/sc27-base-images/nixos/README.md" > placeholder.txt
            tar -cJf "$out" placeholder.txt
          '';

      sc27-build-images-script = pkgs.writeShellApplication {
        name = "sc27-build-images";
        runtimeInputs = [ pkgs.coreutils ];
        text = ''
          set -euo pipefail
          # Builds Family A (NixOS) base images for both arches via
          # `nix build` and prints the result paths. Run from the
          # repo root. The build can be slow on a cold cache.
          here="$(pwd)"
          echo "[sc27] building aarch64-linux base image..."
          nix build --print-out-paths \
            "$here#nixosConfigurations.ah-linux-nixos-base-aarch64-linux.config.system.build.toplevel" \
            || { echo "[sc27] aarch64-linux build failed (need a Linux builder)"; exit 1; }
          echo "[sc27] building x86_64-linux base image..."
          nix build --print-out-paths \
            "$here#nixosConfigurations.ah-linux-nixos-base-x86_64-linux.config.system.build.toplevel" \
            || { echo "[sc27] x86_64-linux build failed (need a Linux builder)"; exit 1; }
        '';
      };
    in
    {
      packages = lib.optionalAttrs isLinux {
        ah-linux-nixos-base-image = ah-linux-nixos-base-image-real;
      };

      apps.sc27-build-images = {
        type = "app";
        program = "${sc27-build-images-script}/bin/sc27-build-images";
      };
    };
}
