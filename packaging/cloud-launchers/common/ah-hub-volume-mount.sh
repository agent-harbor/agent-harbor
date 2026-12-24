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

# cloud-init writes /var/lib/ah/bootstrap.json (the launcher's payload) onto the
# root file system, before the volume is mounted there, and the mount hides it.
# Once the volume is mounted, move that copy onto the volume and remove it from
# the root file system. This launch's copy replaces one the volume may already
# hold: a retained volume can carry an earlier launch's handoff that was never
# consumed (a refused boot leaves it), and the creator key is taken only from
# the handoff this launch wrote (specs/One-Click-Cloud-Launchers.md, "A retained
# volume with a different payload"). The replacement is a rename on the volume,
# so the file is always either the old handoff or the whole new one. When this
# boot wrote no handoff (a reboot), the volume's copy is left alone.
# The copy is read through a
# non-recursive bind mount of / (which shows the root file system without the
# volume on top), never from $MOUNTPOINT before the mount and never through a
# second mount of the device: either could race whoever else mounts the volume
# (issues/2026-11-24-ah-hub-volume-mount-races-the-cloud-init-write-of-bootstrap-json.org).
# The bind mount is a global so that the EXIT trap still names it when a
# failure ends the script inside the function.
view=""
move_payload() {
  view=$(mktemp -d)
  trap 'umount "$view" 2>/dev/null || true; rmdir "$view" 2>/dev/null || true' EXIT
  mount --bind / "$view"
  if [ -f "$view$MOUNTPOINT/bootstrap.json" ]; then
    install -m 0600 "$view$MOUNTPOINT/bootstrap.json" "$MOUNTPOINT/.bootstrap.json.new"
    mv -f "$MOUNTPOINT/.bootstrap.json.new" "$MOUNTPOINT/bootstrap.json"
    rm -f "$view$MOUNTPOINT/bootstrap.json"
  fi
  umount "$view"
  rmdir "$view"
  trap - EXIT
}

# One mounter. Where systemd has a mount unit for the mount point (the NixOS
# image mounts the ah-data label itself), systemd mounts the volume as soon as
# the label appears, after its own fsck of the device (systemd-fsck@), and this
# script never mounts the device itself: it starts that unit, which waits for
# the fsck and joins a mount already under way, and does nothing else with the
# device while the fsck may hold it (a mount beside it was refused with "Can't
# open blockdev", and a second mounter stacked the volume twice). Where there
# is no such unit (Ubuntu), nothing else mounts the volume and the script
# mounts it directly. In every case the payload is moved only once the volume
# is mounted, whichever mounter won.
if findmnt --noheadings --mountpoint "$MOUNTPOINT" >/dev/null; then
  move_payload # already mounted (an earlier run of this boot, or the image's own mount)
  exit 0
fi

device=$(wait_for_device)

# Whoever else mounts the volume does so as soon as its label appears (the
# NixOS image's own mount of the ah-data label, systemd's .mount unit), which can
# be while this script waited for the device: never mount it a second time.
if findmnt --noheadings --mountpoint "$MOUNTPOINT" >/dev/null; then
  echo "ah-hub-volume-mount: $MOUNTPOINT is already mounted"
  move_payload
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
    move_payload
    exit 0
  fi
fi

mkdir -p "$MOUNTPOINT"

# Starting a unit is idempotent and serialised with systemd's automatic start
# of the same unit.
unit=$(systemd-escape --path --suffix=mount "$MOUNTPOINT" 2>/dev/null || true)
if [ -n "$unit" ] && command -v systemctl >/dev/null 2>&1 && systemctl cat "$unit" >/dev/null 2>&1; then
  systemctl start "$unit"
else
  mount -o nosuid,nodev "$device" "$MOUNTPOINT"
fi
echo "ah-hub-volume-mount: mounted $device at $MOUNTPOINT"
move_payload
