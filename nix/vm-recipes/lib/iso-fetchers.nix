# VM ISO and Cloud Image Fetchers
#
# This module provides fixed-output derivations (FODs) for fetching VM images
# from official sources. FODs are required for Nix sandbox builds since they
# allow network access during the fetch phase while ensuring reproducibility
# through hash verification.
#
# References:
# - Ubuntu Cloud Images: https://cloud-images.ubuntu.com/releases/
# - macOS Recovery Images: fetch-macOS-v2.py from OSX-KVM
# - Nix FOD documentation: https://nixos.org/manual/nix/stable/language/advanced-attributes.html#adv-attr-outputHash

{
  pkgs,
  osx-kvm ? null,
}:

{
  # Fetch Ubuntu cloud-init QCOW2 images from official Ubuntu cloud images repository.
  #
  # Parameters:
  #   version: Ubuntu version (e.g., "24.04", "22.04")
  #   codename: Ubuntu codename (e.g., "noble", "jammy")
  #   sha256: Expected SHA256 hash of the image file
  #
  # Returns: A derivation that downloads and verifies the Ubuntu cloud image
  #
  # Example usage:
  #   fetchUbuntuCloudImage {
  #     version = "24.04";
  #     codename = "noble";
  #     sha256 = "2b5f90ffe8180def601c021c874e55d8303e8bcbfc66fee2b94414f43ac5eb1f";
  #   }
  fetchUbuntuCloudImage =
    {
      version,
      codename,
      sha256,
    }:
    let
      # Construct the download URL for the release image
      # Format: https://cloud-images.ubuntu.com/releases/{codename}/release/ubuntu-{version}-server-cloudimg-amd64.img
      url = "https://cloud-images.ubuntu.com/releases/${codename}/release/ubuntu-${version}-server-cloudimg-amd64.img";

      # Image name for the derivation
      name = "ubuntu-${version}-server-cloudimg-amd64.img";
    in
    pkgs.fetchurl {
      inherit name url sha256;

      # Additional metadata for better derivation documentation
      meta = {
        description = "Ubuntu ${version} (${codename}) server cloud image for QEMU/KVM";
        homepage = "https://cloud-images.ubuntu.com/";
        # Cloud images are published under Ubuntu's standard license
        license = pkgs.lib.licenses.free;
      };
    };

  # Fetch macOS BaseSystem.img from Apple CDN using fetch-macOS-v2.py
  #
  # Parameters:
  #   release: macOS release name (e.g., "ventura", "sonoma")
  #   sha256: Expected SHA256 hash of the resulting BaseSystem.img file
  #
  # Returns: A derivation that downloads BaseSystem.dmg from Apple CDN and converts it to .img
  #
  # Example usage:
  #   fetchMacOSBaseSystem {
  #     release = "ventura";
  #     sha256 = "sha256-Qy9Whu8pqHo+m6wHnCIqURAR53LYQKc0r87g9eHgnS4=";
  #   }
  #
  # This function uses the fetch-macOS-v2.py script from OSX-KVM to download the BaseSystem.dmg
  # from Apple's CDN, then converts it to .img format using dmg2img. The resulting image can be
  # used to boot macOS in QEMU for automated VM testing.
  #
  # References:
  # - OSX-KVM: https://github.com/kholia/OSX-KVM
  # - fetch-macOS-v2.py: https://github.com/kholia/OSX-KVM/blob/master/fetch-macOS-v2.py
  fetchMacOSBaseSystem =
    {
      release,
      sha256,
    }:
    if osx-kvm == null then
      throw "fetchMacOSBaseSystem requires osx-kvm input to be provided"
    else
      pkgs.runCommand "BaseSystem-${release}.img"
        {
          nativeBuildInputs = [
            pkgs.python3
            pkgs.dmg2img
            pkgs.qemu_kvm
          ];
          outputHashAlgo = "sha256";
          outputHash = sha256;
          outputHashMode = "recursive";
        }
        ''
          # Copy fetch-macOS-v2.py script from osx-kvm input
          cp --no-preserve=mode ${osx-kvm}/fetch-macOS-v2.py .
          chmod +x ./fetch-macOS-v2.py
          patchShebangs ./fetch-macOS-v2.py

          # Download BaseSystem.dmg from Apple CDN
          # The --shortname parameter specifies the macOS release (e.g., ventura, sonoma)
          ./fetch-macOS-v2.py --shortname ${release}

          # Convert DMG to IMG format for QEMU
          # dmg2img extracts the disk image from the DMG container
          dmg2img -i BaseSystem.dmg $out
        '';
}
