# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# One-Click-Cloud-Launchers M6: the provider disk formats of the OSS Hub
# appliance image, derived from ONE built disk (specs/One-Click-Cloud-Launchers.md
# § Release Pipeline & Documentation; milestone M6).
#
# The appliance is built once per architecture (nix/ah-oss-hub-images.nix: a
# UEFI qcow2, which needs a QEMU VM at build time). Every provider's container
# is a plain file conversion of that disk, done here with `qemu-img`, `tar`,
# `gzip` and `xz` in sandboxed `runCommand`s: no VM, no KVM, and no second
# evaluation of the NixOS configuration (re-evaluating it per provider with
# nixpkgs' provider modules would add their agents and policies and make the
# "one image per architecture" claim untrue).
#
#   qcow2 (the built disk) --qemu-img--> raw --+--> Azure fixed VHD
#                                              +--> GCE disk.raw in a tar.gz
#                                              +--> Hetzner raw.xz
#   AWS imports the raw disk itself; OCI imports the qcow2 itself.
#
# The conversions are shell functions (`shellFunctions`) that the real outputs
# and the synthetic-disk check
# (nix/nixos-modules/tests/ah-oss-hub-image-formats-test.nix) both source, so
# the check runs the code the release runs, on a 64 MiB disk instead of 20 GiB.
#
# Sources of each format's contract (read 2026-11-22; no provider import has
# been run with these files):
#
#   AWS    raw. VM Import/Export lists "Raw format for importing disks and VMs":
#          https://docs.aws.amazon.com/vm-import/latest/userguide/prerequisites.html
#          `aws ec2 import-image` takes Format=raw, as does `aws ec2
#          import-snapshot`; the EBS direct APIs (what `coldsnap` uses) also
#          take a raw disk, block by block. CAUTION: that page says ARM64 VMs
#          "are not currently supported" by import-image and lists no NixOS, so
#          import-image may refuse the image; the raw file is also what the
#          snapshot routes need. Which route the release uses is unverified.
#   Azure  fixed VHD, virtual size aligned to 1 MiB; the documented conversion
#          is `qemu-img convert -f raw -o subformat=fixed,force_size -O vpc`
#          after rounding the raw size up with `qemu-img resize`:
#          https://learn.microsoft.com/en-us/azure/virtual-machines/linux/create-upload-generic#resize-vhds
#   GCE    a gzip tarball whose single file is named `disk.raw`, made with
#          `tar --format=oldgnu -Sczf`, the raw size a multiple of 1 GB (the
#          documentation means GiB: 1 GB increments; the appliance's 20 GiB
#          satisfies both readings):
#          https://docs.cloud.google.com/compute/docs/import/import-existing-image
#   OCI    the qcow2 as it is: "The disk image must be a VMDK or QCOW2 file."
#          https://docs.oracle.com/en-us/iaas/Content/Compute/Tasks/importingcustomimagelinux.htm
#          CAUTION: the same page says "The image must be set up for BIOS
#          boot" and never mentions UEFI, while the appliance is a UEFI image.
#          Whether OCI boots it is unverified.
#   Hetzner `.raw.xz`, imported by `hcloud-upload-image upload --compression
#          xz` (compression is not detected from the file name; see
#          packaging/cloud-launchers/release/publish-images.sh).
{ lib, pkgs }:
let
  # Published image file names are `ah-oss-hub-<arch>.<ext>` where <arch> is
  # what packaging/cloud-launchers/release/publish-images.sh calls --arch
  # (x86_64 or arm64), not the Nix system string.
  archOf = {
    x86_64-linux = "x86_64";
    aarch64-linux = "arm64";
  };

  # The extension each provider's file carries. One table: the Nix outputs,
  # the release directory and the publication plan all name files from it.
  extensions = {
    aws = "raw";
    azure = "vhd";
    gce = "tar.gz";
    oci = "qcow2";
    hetzner = "raw.xz";
  };

  fileName = system: provider: "ah-oss-hub-${archOf.${system}}.${extensions.${provider}}";

  # Tools the functions below call.
  tools = [
    pkgs.coreutils
    pkgs.gnutar
    pkgs.gzip
    pkgs.qemu-utils
    pkgs.xz
  ];

  # Bash functions; each takes the input file then the output file and fails
  # (with `set -e` in the caller) on any error. They are plain text so that a
  # derivation and the check can embed them verbatim.
  shellFunctions = ''
    # qcow2 -> raw. qemu-img writes zero runs as holes, so the output is sparse.
    ah_qcow2_to_raw() {
      qemu-img convert -f qcow2 -O raw "$1" "$2"
    }

    # raw -> fixed VHD. Azure requires the VHD's virtual size to be a whole
    # number of MiB (the error it raises otherwise reads "The size must be a
    # whole number (in MBs)"), so a raw disk of any other size is first
    # extended with zeros to the next MiB, on a copy (the input may be
    # read-only), and converted with `force_size` so that qemu-img does not
    # round the size to a CHS geometry again (QEMU >= 2.6). The VHD file is the
    # rounded raw disk followed by the 512-byte footer.
    ah_raw_to_vhd() {
      local raw=$1 out=$2 size rounded src mib=1048576
      size=$(stat -c %s "$raw")
      rounded=$(( (size + mib - 1) / mib * mib ))
      src=$raw
      if [ "$rounded" -ne "$size" ]; then
        src=$(mktemp "''${TMPDIR:-/tmp}/ah-vhd-src.XXXXXX")
        cp --sparse=always "$raw" "$src"
        qemu-img resize -q -f raw "$src" "$rounded"
      fi
      qemu-img convert -f raw -O vpc -o subformat=fixed,force_size "$src" "$out"
      ah_vhd_normalize_footer "$out" "$(sha256sum "$src" | cut -c1-32)"
      if [ "$src" != "$raw" ]; then rm -f "$src"; fi
    }

    # qemu-img stamps the footer with the current time (offset 24, seconds
    # since 2000-01-01) and a random 16-byte Unique Id (offset 68), so two
    # conversions of one disk differ. Set the time to 0 and the Unique Id to the given
    # 32 hex digits (the caller passes the disk's own digest: stable, and
    # different for different disks) and write the footer checksum again (offset
    # 64, big endian: the one's complement of the sum of the other 508 bytes,
    # per "Hard Disk Footer Format" in Microsoft's Virtual Hard Disk Image
    # Format Specification; the check recomputes it independently).
    ah_vhd_normalize_footer() {
      local vhd=$1 hex=$2 off sum
      off=$(( $(stat -c %s "$vhd") - 512 ))
      ah_poke_hex "$vhd" $(( off + 24 )) 00000000
      ah_poke_hex "$vhd" $(( off + 68 )) "$hex"
      sum=$(tail -c 512 "$vhd" | od -An -v -tu1 -w1 | awk 'NR <= 64 || NR > 68 { s += $1 } END { print s }')
      ah_poke_hex "$vhd" $(( off + 64 )) "$(printf '%08x' $(( 4294967295 - sum )))"
    }

    # Overwrite bytes of FILE from byte offset OFFSET with the given hex digits.
    ah_poke_hex() {
      local file=$1 offset=$2 hex=$3 i
      for (( i = 0; i < ''${#hex}; i += 2 )); do
        printf "\\x''${hex:i:2}" \
          | dd of="$file" bs=1 seek=$(( offset + i / 2 )) conv=notrunc status=none
      done
    }

    # raw -> GCE tarball. The one member must be named exactly `disk.raw`
    # (whatever the input file is called), in GNU tar format (--format=oldgnu)
    # with sparse files stored as such (-S), gzip-compressed. Ownership, times
    # and the gzip header are fixed so that the output is reproducible.
    ah_raw_to_gce_tarball() {
      local raw=$1 out=$2
      tar --format=oldgnu -Sc --owner=0 --group=0 --numeric-owner --mtime=@0 \
        -C "$(dirname "$raw")" --transform='s|.*|disk.raw|' "$(basename "$raw")" \
        | gzip -n > "$out"
    }

    # raw -> xz, as `hcloud-upload-image upload --compression xz` reads it. A
    # fixed thread count (xz's output depends on whether it runs threaded, not
    # on how many threads above one it uses) keeps the output reproducible on
    # a builder with any number of cores.
    ah_raw_to_xz() {
      xz -T4 -6 -c "$1" > "$2"
    }
  '';

  # One conversion as a derivation: $out/<file> from `src` (a file).
  mkConversion =
    {
      name,
      src,
      file,
      fn,
    }:
    pkgs.runCommand name { nativeBuildInputs = tools; } ''
      ${shellFunctions}
      mkdir -p "$out/nix-support"
      ${fn} ${lib.escapeShellArg src} "$out/${file}"
      echo "file disk-image $out/${file}" >> "$out/nix-support/hydra-build-products"
    '';

  # Every provider's file for one system, from the built qcow2.
  #   qcow2: the derivation holding the built disk (`system.build.image`)
  #   qcow2File: its file name inside that derivation
  mkFormats =
    {
      system,
      qcow2,
      qcow2File,
    }:
    let
      aws = mkConversion {
        name = "ah-oss-hub-${archOf.${system}}-aws-raw";
        src = "${qcow2}/${qcow2File}";
        file = fileName system "aws";
        fn = "ah_qcow2_to_raw";
      };
      fromRaw =
        provider: fn:
        mkConversion {
          name = "ah-oss-hub-${archOf.${system}}-${provider}";
          src = "${aws}/${fileName system "aws"}";
          file = fileName system provider;
          inherit fn;
        };
      oci = pkgs.runCommand "ah-oss-hub-${archOf.${system}}-oci" { } ''
        mkdir -p "$out"
        ln -s ${qcow2}/${qcow2File} "$out/${fileName system "oci"}"
      '';
      azure = fromRaw "azure" "ah_raw_to_vhd";
      gce = fromRaw "gce" "ah_raw_to_gce_tarball";
      hetzner = fromRaw "hetzner" "ah_raw_to_xz";
      providers = {
        inherit
          aws
          azure
          gce
          oci
          hetzner
          ;
      };
      # The release directory: every file under its published name, and the
      # SHA256SUMS the manifest's artifact list refers to.
      release = pkgs.runCommand "ah-oss-hub-${archOf.${system}}-release" { nativeBuildInputs = tools; } ''
        mkdir -p "$out"
        ${lib.concatStringsSep "\n" (
          lib.mapAttrsToList (
            provider: drv: ''ln -s ${drv}/${fileName system provider} "$out/${fileName system provider}"''
          ) providers
        )}
        (cd "$out" && sha256sum ${
          lib.concatStringsSep " " (map (p: fileName system p) (lib.attrNames providers))
        }) > "$out/SHA256SUMS"
      '';
    in
    providers // { inherit release; };
in
{
  inherit
    archOf
    extensions
    fileName
    mkFormats
    shellFunctions
    tools
    ;
}
