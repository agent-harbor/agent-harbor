# VM ISO and Cloud Image Fetchers
#
# This module provides fixed-output derivations (FODs) for fetching VM images
# from official sources. FODs are required for Nix sandbox builds since they
# allow network access during the fetch phase while ensuring reproducibility
# through hash verification.
#
# References:
# - Ubuntu Cloud Images: https://cloud-images.ubuntu.com/releases/
# - Nix FOD documentation: https://nixos.org/manual/nix/stable/language/advanced-attributes.html#adv-attr-outputHash

{ pkgs }:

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
}
