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
#       the appliance (nix/ah-oss-hub-appliance.nix); <system> is x86_64-linux
#       or aarch64-linux. It is the only image: the TLS mode and the database
#       (SQLite or PostgreSQL) are chosen at boot from the launcher's document
#       (specs/One-Click-Cloud-Launchers.md § Runtime Selection, section 7).
#   - perSystem.packages.ah-oss-hub-image (Linux systems)
#       the UEFI qcow2 disk image of this system's configuration, i.e.
#       `nix build .#ah-oss-hub-image` on x86_64-linux for the x86_64 image and
#       on aarch64-linux for the arm64 image. From another host,
#       `nix build .#nixosConfigurations.ah-oss-hub-<system>.config.system.build.image`
#       builds a given architecture given a builder for it.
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
#   - perSystem.packages.ah-oss-hub-images-channel-release
#       the same directory built with the release-channel `ah`
#       (`packages.<system>.ah-release`, not `ah`): what the release workflow
#       builds and pushes to the attic cache. It refuses to evaluate for a
#       dirty tree, like `ah-release`.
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
  # `ahPackage` names the flake package that becomes `pkgs.ah` in the image:
  # `ah` (a dev-channel build) for the development images, `ah-release` (the
  # release-channel build of a committed revision; it refuses a dirty tree) for
  # the release images.
  mkConfig =
    system: ahPackage:
    withSystem system (
      { self', ... }:
      inputs.nixpkgs.lib.nixosSystem {
        inherit system;
        modules = [
          ./ah-oss-hub-appliance.nix
          { nixpkgs.overlays = [ (_final: _prev: { ah = self'.packages.${ahPackage}; }) ]; }
        ];
      }
    );
in
{
  flake.nixosConfigurations = lib.listToAttrs (
    map (system: lib.nameValuePair "ah-oss-hub-${system}" (mkConfig system "ah")) systems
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
      # The same appliance with the release-channel `ah`. It is not a flake
      # `nixosConfigurations` output, so `nix flake check` does not evaluate it
      # (and so does not trip over its dirty-tree refusal).
      releaseConfig = (mkConfig system "ah-release").config;
      releaseFormats = imageFormats.mkFormats {
        inherit system;
        qcow2 = releaseConfig.system.build.image;
        qcow2File = releaseConfig.image.fileName;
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
        # The images the release workflow builds
        # (.github/workflows/cloud-launcher-release.yml): the same five files
        # and SHA256SUMS, with the release-channel `ah` of the tagged commit.
        ah-oss-hub-images-channel-release = releaseFormats.release;
      };
    };
}
