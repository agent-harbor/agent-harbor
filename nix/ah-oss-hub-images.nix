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
# The qcow2 is the one image format built. Other providers' formats (AWS
# raw/VHD import, the Azure fixed VHD, the GCE `disk.raw` tarball, the OCI
# import) are conversions of it that nothing builds yet; see milestone M6.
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
  postgresqlProfile = {
    services.agent-harbor.fleet-hub.database.backend = "postgresql";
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
    { system, ... }:
    {
      packages = lib.optionalAttrs (lib.elem system systems) {
        ah-oss-hub-image = self.nixosConfigurations."ah-oss-hub-${system}".config.system.build.image;
        ah-oss-hub-image-postgresql =
          self.nixosConfigurations."ah-oss-hub-postgresql-${system}".config.system.build.image;
      };
    };
}
