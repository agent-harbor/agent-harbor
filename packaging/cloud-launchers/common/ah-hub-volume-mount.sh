#!/usr/bin/env bash
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# ah-hub-volume-mount: find the attached block volume, create a file system on
# it only if it holds none, and mount it at /var/lib/ah before the hub starts
# (specs/One-Click-Cloud-Launchers.md, "Hetzner Cloud" and "DigitalOcean";
# milestone M5). Run by ah-hub-volume-mount.service on every boot.
#
# Hetzner and DigitalOcean attach a volume with no stable device name known to
# the launcher, so cloud-init's fs_setup (which needs one) cannot be used.
# The provider links the volume under /dev/disk/by-id/ by a name this script
# is given as a glob in AH_DATA_VOLUME_GLOB (scsi-0HC_Volume_<id> on Hetzner,
# scsi-0DO_Volume_<name> on DigitalOcean); a volume formatted earlier is found
# by its file-system label (ah-data) first.
#
# This file is embedded verbatim in the first-boot cloud-config that
# render_launcher_cloud_config (crates/ah-cloud-bootstrap) renders, which
# lives inside a Terraform template: it therefore contains no dollar-brace
# sequence (Terraform would read it as an interpolation) and uses only plain
# $NAME expansions.
set -euo pipefail

LABEL=ah-data
MOUNTPOINT=/var/lib/ah
WAIT_SECONDS=180

# Refuse to guess: a wrong device must never be formatted.
fail() {
  echo "ah-hub-volume-mount: $*" >&2
  exit 1
}

# Print the device of the data volume, or nothing while it has not appeared.
# Exactly one candidate is acceptable; several are ambiguous and fatal.
find_device() {
  local dev
  if [ -e "/dev/disk/by-label/$LABEL" ]; then
    readlink -f "/dev/disk/by-label/$LABEL"
    return 0
  fi
  shopt -s nullglob
  # The glob is intentionally expanded here (SC2086).
  # shellcheck disable=SC2086
  set -- $AH_DATA_VOLUME_GLOB
  shopt -u nullglob
  local found=""
  for dev in "$@"; do
    case "$dev" in
    *-part*) continue ;; # a partition, not the volume
    esac
    if [ -n "$found" ]; then
      fail "more than one volume matches $AH_DATA_VOLUME_GLOB ($found and $dev); detach the extra one"
    fi
    found=$dev
  done
  if [ -n "$found" ]; then
    readlink -f "$found"
  fi
}

# The volume is attached by the cloud shortly after the server starts.
wait_for_device() {
  local waited=0 dev=""
  while [ "$waited" -lt "$WAIT_SECONDS" ]; do
    dev=$(find_device)
    if [ -n "$dev" ] && [ -b "$dev" ]; then
      printf '%s\n' "$dev"
      return 0
    fi
    sleep 2
    waited=$((waited + 2))
  done
  fail "no data volume appeared within $WAIT_SECONDS seconds"
}

# Succeeds when the device carries a file system or a partition table. blkid
# exits 2 when it finds nothing, which is the only case that may be formatted;
# any other failure is an error, not an empty disk.
has_signature() {
  local rc=0
  blkid --probe --output value --match-tag TYPE --match-tag PTTYPE "$1" >/dev/null || rc=$?
  case "$rc" in
  0) return 0 ;;
  2) return 1 ;;
  *) fail "cannot probe $1 (blkid exit $rc)" ;;
  esac
}

if findmnt --noheadings --mountpoint "$MOUNTPOINT" >/dev/null; then
  exit 0 # already mounted (an earlier run of this boot, or the image's own mount)
fi

device=$(wait_for_device)

# Whoever else mounts the volume does so as soon as its label appears (the
# NixOS image's own mount of the ah-data label, systemd's .mount unit), which can
# be while this script waited for the device: never mount it a second time.
if findmnt --noheadings --mountpoint "$MOUNTPOINT" >/dev/null; then
  echo "ah-hub-volume-mount: $MOUNTPOINT is already mounted"
  exit 0
fi

if has_signature "$device"; then
  echo "ah-hub-volume-mount: $device already holds a file system; keeping it"
else
  echo "ah-hub-volume-mount: $device is blank; creating an ext4 file system labelled $LABEL"
  mkfs.ext4 -q -L "$LABEL" "$device"
  # The new label makes udev (and so anything that mounts by label) act; let
  # that finish, then look again before mounting.
  udevadm settle || true
  if findmnt --noheadings --mountpoint "$MOUNTPOINT" >/dev/null; then
    echo "ah-hub-volume-mount: $MOUNTPOINT was mounted once the file system existed"
    exit 0
  fi
fi

mkdir -p "$MOUNTPOINT"

# cloud-init writes /var/lib/ah/bootstrap.json before the volume is mounted, and
# the mount would hide it. Move it onto the volume first, unless the volume
# already holds one (a retained volume re-attached to a new server).
if [ -f "$MOUNTPOINT/bootstrap.json" ]; then
  stage=$(mktemp -d)
  mount -o nosuid,nodev "$device" "$stage"
  if [ ! -e "$stage/bootstrap.json" ]; then
    install -m 0600 "$MOUNTPOINT/bootstrap.json" "$stage/bootstrap.json"
  fi
  umount "$stage"
  rmdir "$stage"
  rm -f "$MOUNTPOINT/bootstrap.json"
fi

# Where systemd has a mount unit for the mount point (the NixOS image mounts the
# ah-data label itself), ask it to mount instead of mounting beside it: it starts
# that unit on its own as soon as the label appears, and a second mounter
# stacked the volume twice. Starting a unit is idempotent and serialised with the
# automatic start. Where there is none (Ubuntu), mount directly.
unit=$(systemd-escape --path --suffix=mount "$MOUNTPOINT" 2>/dev/null || true)
if [ -n "$unit" ] && command -v systemctl >/dev/null 2>&1 && systemctl cat "$unit" >/dev/null 2>&1; then
  systemctl start "$unit"
else
  mount -o nosuid,nodev "$device" "$MOUNTPOINT"
fi
echo "ah-hub-volume-mount: mounted $device at $MOUNTPOINT"
