# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

# Conversion check of the OSS Hub appliance's provider disk formats
# (specs/One-Click-Cloud-Launchers.md § Release Pipeline & Documentation;
# milestone M6; nix/image-formats.nix).
#
# The release converts a 20 GiB disk, which takes minutes and tens of
# gigabytes; this check runs the SAME conversion functions
# (`shellFunctions` of nix/image-formats.nix, sourced, not copied) on a 64 MiB
# synthetic disk and verifies every output with tools independent of the code
# under test (qemu-img info, tar, xz, od, cmp, sha256sum):
#
#   - qcow2 -> raw: a real qcow2 of the synthetic disk converts back to the
#     same bytes (sha256) as a raw disk of the same virtual size;
#   - fixed VHD: `qemu-img info` says format vpc with the raw disk's virtual
#     size, the size is a whole number of MiB, the file is that size plus the
#     512-byte footer ("conectix" cookie, disk type 2 = fixed), and reading
#     the VHD back gives the original bytes. A second disk of 64 MiB + 512
#     bytes (not MiB-aligned) must come out rounded up to 65 MiB with the
#     original bytes first and zeros after: that is the rounding Azure demands;
#   - GCE tarball: exactly one member, named `disk.raw`, in GNU (oldgnu) tar
#     format inside a gzip stream with no file name or time in its header, and
#     extracting it gives the original bytes;
#   - Hetzner: the xz stream is valid and decompresses to the raw sha256;
#   - every output is byte-identical when produced a second time.
#
# Nothing is stubbed: real qemu-img, tar, gzip and xz on a real (small) disk.
# What the check cannot see is whether a cloud accepts the files; that needs a
# provider account and is recorded as unverified in the milestone.
#
# Run it with (the repository's rule for Nix builds):
#   ~/dotfiles/bin/fleet-nix-build --max-jobs 4 --cores 4 -- \
#     .#checks.x86_64-linux.ah-oss-hub-image-formats-test

{
  pkgs ? import <nixpkgs> { },
  # The conversion library under test; overridable only so a test of the test
  # can hand it a broken one.
  imageFormats ? import ../../image-formats.nix {
    inherit (pkgs) lib;
    inherit pkgs;
  },
}:

pkgs.runCommand "ah-oss-hub-image-formats-test"
  {
    nativeBuildInputs = imageFormats.tools ++ [
      pkgs.jq
      pkgs.diffutils
    ];
  }
  ''
    set -euo pipefail
    ${imageFormats.shellFunctions}

    fail() { echo "FAIL: $*" >&2; exit 1; }
    mib=1048576
    info() { qemu-img info --output=json "$@"; }
    sha() { sha256sum "$1" | cut -d' ' -f1; }
    expect_eq() { [ "$2" = "$3" ] || fail "$1: got '$2', want '$3'"; }

    work=$(mktemp -d)
    cd "$work"

    # A synthetic disk: 64 MiB, mostly holes, with data at the start, in the
    # middle and at the very end (so truncation and offset errors show).
    truncate -s 64M disk.raw
    head -c 1000000 /dev/urandom | dd of=disk.raw conv=notrunc status=none
    head -c 1000000 /dev/urandom | dd of=disk.raw bs=1 seek=$((32 * mib)) conv=notrunc status=none
    head -c 4096 /dev/urandom | dd of=disk.raw bs=1 seek=$((64 * mib - 4096)) conv=notrunc status=none
    want=$(sha disk.raw)
    expect_eq "synthetic disk size" "$(stat -c %s disk.raw)" "$((64 * mib))"

    # -- qcow2 -> raw
    qemu-img convert -f raw -O qcow2 disk.raw disk.qcow2
    expect_eq "qcow2 fixture format" "$(info disk.qcow2 | jq -r .format)" qcow2
    ah_qcow2_to_raw disk.qcow2 from-qcow2.raw
    expect_eq "raw format" "$(info -f raw from-qcow2.raw | jq -r .format)" raw
    expect_eq "raw virtual size" "$(info -f raw from-qcow2.raw | jq -r '."virtual-size"')" "$((64 * mib))"
    expect_eq "qcow2 -> raw bytes" "$(sha from-qcow2.raw)" "$want"

    # -- fixed VHD (aligned input)
    ah_raw_to_vhd disk.raw disk.vhd
    # A fixed VHD has its footer at the END of the file, so qemu-img's format
    # probe (which looks at the start) calls it raw; the format is stated.
    expect_eq "vhd format" "$(info -f vpc disk.vhd | jq -r .format)" vpc
    vsize=$(info -f vpc disk.vhd | jq -r '."virtual-size"')
    expect_eq "vhd virtual size" "$vsize" "$((64 * mib))"
    expect_eq "vhd virtual size is whole MiB" "$((vsize % mib))" 0
    expect_eq "vhd file size (virtual size + 512-byte footer)" "$(stat -c %s disk.vhd)" "$((vsize + 512))"
    expect_eq "vhd footer cookie" "$(tail -c 512 disk.vhd | head -c 8)" conectix
    # Footer offset 60: disk type, big endian; 2 = fixed, 3 = dynamic.
    expect_eq "vhd disk type (2 = fixed)" \
      "$(tail -c 512 disk.vhd | od -An -tx1 -j60 -N4 | tr -d ' \n')" 00000002
    # The footer checksum (offset 64, big endian) is the one's complement of
    # the sum of the other 508 footer bytes; qemu-img's random Unique Id is
    # replaced by the disk's digest (first 16 bytes), and the checksum with it.
    vhd_checksum_ok() {
      tail -c 512 "$1" | od -An -v -tu1 -w1 | awk '
        { b[NR - 1] = $1 }
        END {
          for (i = 0; i < 512; i++) if (i < 64 || i > 67) s += b[i]
          stored = ((b[64] * 256 + b[65]) * 256 + b[66]) * 256 + b[67]
          exit (4294967295 - s == stored) ? 0 : 1
        }'
    }
    expect_eq "vhd footer timestamp is fixed" \
      "$(tail -c 512 disk.vhd | od -An -tx1 -j24 -N4 | tr -d ' \n')" 00000000
    vhd_checksum_ok disk.vhd || fail "vhd footer checksum does not match its footer"
    expect_eq "vhd unique id is the disk digest" \
      "$(tail -c 512 disk.vhd | od -An -tx1 -j68 -N16 | tr -d ' \n')" "$(echo "$want" | cut -c1-32)"
    # Fixed means the data is the raw disk, verbatim, at offset 0.
    expect_eq "vhd data is the raw disk" "$(head -c "$vsize" disk.vhd | sha256sum | cut -d' ' -f1)" "$want"
    qemu-img convert -f vpc -O raw disk.vhd from-vhd.raw
    expect_eq "vhd -> raw bytes" "$(sha from-vhd.raw)" "$want"

    # -- fixed VHD (input not a whole number of MiB: must be rounded up)
    cp --sparse=always disk.raw odd.raw
    truncate -s $((64 * mib + 512)) odd.raw
    ah_raw_to_vhd odd.raw odd.vhd
    vsize=$(info -f vpc odd.vhd | jq -r '."virtual-size"')
    expect_eq "odd vhd virtual size rounded up to the next MiB" "$vsize" "$((65 * mib))"
    expect_eq "odd vhd file size" "$(stat -c %s odd.vhd)" "$((vsize + 512))"
    # The input is left as it was (the rounding happens on a copy).
    expect_eq "odd input size untouched" "$(stat -c %s odd.raw)" "$((64 * mib + 512))"
    vhd_checksum_ok odd.vhd || fail "odd vhd footer checksum does not match its footer"
    qemu-img convert -f vpc -O raw odd.vhd odd-back.raw
    expect_eq "odd vhd data starts with the input" \
      "$(head -c $((64 * mib + 512)) odd-back.raw | sha256sum | cut -d' ' -f1)" "$(sha odd.raw)"
    expect_eq "odd vhd padding is zeros" \
      "$(tail -c +$((64 * mib + 513)) odd-back.raw | tr -d '\0' | wc -c)" 0

    # -- GCE tarball
    ah_raw_to_gce_tarball disk.raw disk.tar.gz
    expect_eq "tar members" "$(tar -tzf disk.tar.gz)" disk.raw
    # tar header magic at offset 257: "ustar  \0" is GNU (oldgnu), "ustar\0" 00 is POSIX.
    expect_eq "tar is GNU format" \
      "$(gzip -dc disk.tar.gz 2>/dev/null | head -c 512 | od -An -c -j257 -N8 | tr -s ' ' | sed 's/^ //')" 'u s t a r \0'
    # gzip header: byte 3 = flags (0: no stored file name), bytes 4-7 = mtime (0).
    expect_eq "gzip header has no name or time" \
      "$(head -c 8 disk.tar.gz | od -An -tx1 -j3 -N5 | tr -d ' \n')" 0000000000
    mkdir untar && tar -xzf disk.tar.gz -C untar
    expect_eq "tarball content" "$(sha untar/disk.raw)" "$want"
    # The member name is fixed whatever the input is called.
    cp --sparse=always disk.raw "some other name.img"
    ah_raw_to_gce_tarball "some other name.img" renamed.tar.gz
    expect_eq "renamed input member" "$(tar -tzf renamed.tar.gz)" disk.raw

    # -- Hetzner raw.xz
    ah_raw_to_xz disk.raw disk.raw.xz
    xz --test disk.raw.xz
    expect_eq "xz round trip" "$(xz -dc disk.raw.xz | sha256sum | cut -d' ' -f1)" "$want"

    # -- reproducibility: a second run is byte-identical
    ah_raw_to_vhd disk.raw disk2.vhd
    ah_raw_to_gce_tarball disk.raw disk2.tar.gz
    ah_raw_to_xz disk.raw disk2.raw.xz
    ah_qcow2_to_raw disk.qcow2 disk2.raw
    expect_eq "vhd reproducible" "$(sha disk2.vhd)" "$(sha disk.vhd)"
    expect_eq "tarball reproducible" "$(sha disk2.tar.gz)" "$(sha disk.tar.gz)"
    expect_eq "xz reproducible" "$(sha disk2.raw.xz)" "$(sha disk.raw.xz)"
    expect_eq "raw reproducible" "$(sha disk2.raw)" "$(sha from-qcow2.raw)"

    echo "all provider conversions verified on a 64 MiB disk"
    touch "$out"
  ''
