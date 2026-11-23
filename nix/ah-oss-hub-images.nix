# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# One-Click-Cloud-Launchers M6: wire the OSS Hub appliance image into the flake
# (specs/One-Click-Cloud-Launchers.md § Release Pipeline & Documentation). The
# release job builds these; publishing them is a separate, credentialed step
# (packaging/cloud-launchers/release/publish-images.sh).
#
# Exposes:
#   - flake.nixosConfigurations.ah-oss-hub-<system>
#       the appliance (nix/ah-oss-hub-appliance.nix) with the `sqlite` database
#       profile, the spec's default; <system> is x86_64-linux or aarch64-linux.
#   - flake.nixosConfigurations.ah-oss-hub-postgresql-<system>
#       the same with `database.backend = "postgresql"`.
#   - perSystem.packages.ah-oss-hub-image (Linux systems)
#       the UEFI qcow2 disk image of this system's sqlite configuration, i.e.
#       `nix build .#ah-oss-hub-image` on x86_64-linux for the x86_64 image and
#       on aarch64-linux for the arm64 image. From another host,
#       `nix build .#nixosConfigurations.ah-oss-hub-<system>.config.system.build.image`
#       builds a given architecture given a builder for it.
#   - perSystem.packages.ah-oss-hub-image-postgresql
#       the same for the postgresql profile.
#
#   - perSystem.packages.ah-oss-hub-image-{aws,azure,gce,oci,hetzner}
#       the provider containers of that ONE built qcow2 (nix/image-formats.nix,
#       which says where each format's contract comes from): AWS the raw disk,
#       Azure the fixed VHD, GCE `disk.raw` in a tar.gz, OCI the qcow2 itself,
#       Hetzner the raw.xz. Each is a plain file conversion (no VM, no second
#       evaluation of the configuration); the qcow2 is the only image built
#       with a VM. The files are named `ah-oss-hub-<x86_64|arm64>.<ext>`.
#   - perSystem.packages.ah-oss-hub-images-release
#       the directory of all five files under those names and a SHA256SUMS.
#       `nix build .#ah-oss-hub-images-release` on x86_64-linux for x86_64.
#       Their conversions are checked on a small synthetic disk by
#       checks.ah-oss-hub-image-formats-test.
#
# As in nix/sc27-base-images.nix, the flake's own `ah` is overlaid into the
# configuration's `pkgs`, because a bare nixpkgs has no `ah` attribute.

{
  inputs,
  lib,
  self,
  withSystem,
  ...
}:
let
  systems = [
    "x86_64-linux"
    "aarch64-linux"
  ];
  mkConfig =
    system: profileModules:
    withSystem system (
      { self', ... }:
      inputs.nixpkgs.lib.nixosSystem {
        inherit system;
        modules = [
          ./ah-oss-hub-appliance.nix
          { nixpkgs.overlays = [ (_final: _prev: { ah = self'.packages.ah; }) ]; }
        ]
        ++ profileModules;
      }
    );
  # The build-time PostgreSQL profile (retired by the runtime selection spec,
  # which realises PostgreSQL at boot in a later stage): it keeps the
  # build-time path, because the runtime selection realises SQLite only so far.
  postgresqlProfile = {
    services.agent-harbor.fleet-hub = {
      database.backend = "postgresql";
      runtimeSelection.enable = false;
    };
  };
in
{
  flake.nixosConfigurations = lib.listToAttrs (
    lib.concatMap (system: [
      (lib.nameValuePair "ah-oss-hub-${system}" (mkConfig system [ ]))
      (lib.nameValuePair "ah-oss-hub-postgresql-${system}" (mkConfig system [ postgresqlProfile ]))
    ]) systems
  );

  perSystem =
    { pkgs, system, ... }:
    let
      imageFormats = import ./image-formats.nix { inherit lib pkgs; };
      config = self.nixosConfigurations."ah-oss-hub-${system}".config;
      formats = imageFormats.mkFormats {
        inherit system;
        qcow2 = config.system.build.image;
        qcow2File = config.image.fileName;
      };
    in
    {
      packages = lib.optionalAttrs (lib.elem system systems) {
        ah-oss-hub-image = config.system.build.image;
        ah-oss-hub-image-aws = formats.aws;
        ah-oss-hub-image-azure = formats.azure;
        ah-oss-hub-image-gce = formats.gce;
        ah-oss-hub-image-oci = formats.oci;
        ah-oss-hub-image-hetzner = formats.hetzner;
        ah-oss-hub-images-release = formats.release;
        ah-oss-hub-image-postgresql =
          self.nixosConfigurations."ah-oss-hub-postgresql-${system}".config.system.build.image;
      };
    };
}
