#!/usr/bin/env bash
# Copyright 2025 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# setup-zfs.sh -- Install ZFS and create the Agent Harbor workspace pool.
#
# This script is executed as a Packer provisioner inside the VM being built.
# It detects the guest distribution (Alpine or Ubuntu) and installs ZFS
# kernel modules and userspace tools accordingly, then creates a ZFS pool
# on a dedicated data disk with properties optimised for workspace snapshots.
#
# The pool layout:
#   tank                  - top-level pool (compression=lz4, atime=off)
#   tank/workspaces       - dataset for AH workspace storage
#
# Environment variables (set by Packer):
#   AH_ZFS_DISK       - Block device for the ZFS pool (default: /dev/vdb)
#   AH_ZFS_POOL_NAME  - Pool name (default: tank)
#
# References:
#   - ZFS on Linux:      https://openzfs.github.io/openzfs-docs/
#   - Alpine ZFS:        https://wiki.alpinelinux.org/wiki/ZFS
#   - Ubuntu ZFS:        https://ubuntu.com/tutorials/setup-zfs-storage-pool
#   - ZFS properties:    https://openzfs.github.io/openzfs-docs/man/master/7/zfsprops.7.html

set -euo pipefail

AH_ZFS_DISK="${AH_ZFS_DISK:-/dev/vdb}"
AH_ZFS_POOL_NAME="${AH_ZFS_POOL_NAME:-tank}"

echo "=== Agent Harbor ZFS Setup ==="
echo "ZFS disk:      ${AH_ZFS_DISK}"
echo "ZFS pool name: ${AH_ZFS_POOL_NAME}"

# ---------------------------------------------------------------------------
# Detect distribution
# ---------------------------------------------------------------------------

detect_distro() {
  if [ -f /etc/os-release ]; then
    # shellcheck disable=SC1091
    . /etc/os-release
    echo "${ID}"
  elif [ -f /etc/alpine-release ]; then
    echo "alpine"
  else
    echo "unknown"
  fi
}

DISTRO="$(detect_distro)"
echo "Detected distribution: ${DISTRO}"

# ---------------------------------------------------------------------------
# Install ZFS packages
# ---------------------------------------------------------------------------

case "${DISTRO}" in
alpine)
  echo "Installing ZFS on Alpine Linux..."
  # Alpine provides ZFS via community repository.  The kernel module
  # package name depends on the running kernel flavour.
  apk update
  apk add zfs zfs-libs zfs-udev
  # Load the ZFS kernel module.
  modprobe zfs || true
  # Enable the ZFS services so the pool is imported automatically on boot.
  rc-update add zfs-import boot 2>/dev/null || true
  rc-update add zfs-mount boot 2>/dev/null || true
  ;;
ubuntu | debian)
  echo "Installing ZFS on Ubuntu/Debian..."
  export DEBIAN_FRONTEND=noninteractive
  apt-get update -y
  apt-get install -y zfsutils-linux
  # The ZFS kernel module is typically loaded automatically by the
  # zfsutils-linux package, but ensure it explicitly.
  modprobe zfs || true
  # Enable ZFS import and mount services.
  systemctl enable zfs-import-cache.service 2>/dev/null || true
  systemctl enable zfs-mount.service 2>/dev/null || true
  systemctl enable zfs.target 2>/dev/null || true
  ;;
*)
  echo "ERROR: Unsupported distribution '${DISTRO}' for ZFS setup."
  exit 1
  ;;
esac

# ---------------------------------------------------------------------------
# Wait for the data disk to appear
# ---------------------------------------------------------------------------

echo "Waiting for data disk ${AH_ZFS_DISK} to appear..."
RETRIES=30
while [ ! -b "${AH_ZFS_DISK}" ] && [ "${RETRIES}" -gt 0 ]; do
  sleep 1
  RETRIES=$((RETRIES - 1))
done

if [ ! -b "${AH_ZFS_DISK}" ]; then
  echo "WARNING: Data disk ${AH_ZFS_DISK} not found after 30 seconds."
  echo "ZFS pool creation will be skipped.  Users can create a pool later with:"
  echo "  zpool create ${AH_ZFS_POOL_NAME} <device>"
  echo "  zfs create ${AH_ZFS_POOL_NAME}/workspaces"
  exit 0
fi

# ---------------------------------------------------------------------------
# Create ZFS pool and dataset
# ---------------------------------------------------------------------------

echo "Creating ZFS pool '${AH_ZFS_POOL_NAME}' on ${AH_ZFS_DISK}..."

# Force-create the pool.  The -f flag is needed because the disk may not
# have any existing partition table.
zpool create -f \
  -o ashift=12 \
  -O compression=lz4 \
  -O atime=off \
  -O recordsize=128k \
  -O mountpoint=none \
  "${AH_ZFS_POOL_NAME}" "${AH_ZFS_DISK}"

echo "Creating dataset '${AH_ZFS_POOL_NAME}/workspaces'..."
zfs create -o mountpoint=/var/lib/agent-harbor/workspaces \
  "${AH_ZFS_POOL_NAME}/workspaces"

# Set sensible defaults for the workspaces dataset.
# - xattr=sa: Store extended attributes as system attributes for performance.
# - dnodesize=auto: Let ZFS pick the best dnode size (improves metadata perf).
# - relatime=on: Reduce atime updates while keeping access-time tracking.
# See https://openzfs.github.io/openzfs-docs/man/master/7/zfsprops.7.html
zfs set xattr=sa "${AH_ZFS_POOL_NAME}/workspaces"
zfs set dnodesize=auto "${AH_ZFS_POOL_NAME}/workspaces"

# Verify the pool and dataset.
echo ""
echo "=== ZFS Pool Status ==="
zpool status "${AH_ZFS_POOL_NAME}"
echo ""
echo "=== ZFS Datasets ==="
zfs list -r "${AH_ZFS_POOL_NAME}"

echo ""
echo "ZFS setup complete."
