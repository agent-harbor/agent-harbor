#!/usr/bin/env bash
# Copyright 2025 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# cleanup.sh -- Final cleanup before snapshotting the image.
#
# This script removes transient state, caches, and sensitive data so the
# resulting VM image is small, clean, and safe to distribute.  It is the
# last Packer provisioner to run.
#
# Steps:
#   1. Remove package manager caches.
#   2. Clear cloud-init artifacts so it re-runs on first boot.
#   3. Remove SSH host keys (they will be regenerated on first boot), and the
#      authorized keys the build logged in with, so no build credential
#      ships in the image (cloud-init installs the instance's own on first
#      boot).
#   4. Remove shell history and temporary files.
#   5. Zero free space for better image compression (optional, slow).
#
# References:
#   - Packer image best practices:
#     https://developer.hashicorp.com/packer/docs/templates/hcl_templates

set -euo pipefail

echo "=== Image Cleanup ==="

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
echo "Distribution: ${DISTRO}"

# ---------------------------------------------------------------------------
# 1. Package manager cache
# ---------------------------------------------------------------------------

echo "Removing package manager caches..."
case "${DISTRO}" in
alpine)
  rm -rf /var/cache/apk/*
  ;;
ubuntu | debian)
  apt-get clean -y
  rm -rf /var/lib/apt/lists/*
  ;;
*)
  echo "Unknown distro; skipping package cache cleanup."
  ;;
esac

# ---------------------------------------------------------------------------
# 2. Cloud-init state
# ---------------------------------------------------------------------------

echo "Cleaning cloud-init state..."
if command -v cloud-init >/dev/null 2>&1; then
  cloud-init clean --logs 2>/dev/null || true
fi
# Remove cloud-init instance data so it re-runs on next boot.
rm -rf /var/lib/cloud/instance /var/lib/cloud/data 2>/dev/null || true
rm -f /var/log/cloud-init*.log 2>/dev/null || true

# ---------------------------------------------------------------------------
# 3. SSH host keys
# ---------------------------------------------------------------------------

# Remove host keys so each deployed instance generates unique keys.
# This is important for security -- shared host keys allow MITM attacks.
# AH_BUILD_SSH_USER names the account the build logged in as (for example
# `ubuntu` on a cloud image). Its authorized_keys holds the build's key; the
# running build session keeps working without the file.
if [ -n "${AH_BUILD_SSH_USER:-}" ]; then
  build_home="$(getent passwd "${AH_BUILD_SSH_USER}" | cut -d: -f6)"
  if [ -n "${build_home}" ] && [ -f "${build_home}/.ssh/authorized_keys" ]; then
    echo "Removing the build's authorized keys of ${AH_BUILD_SSH_USER}..."
    rm -f "${build_home}/.ssh/authorized_keys"
  fi
fi

echo "Removing SSH host keys (will be regenerated on first boot)..."
rm -f /etc/ssh/ssh_host_*_key /etc/ssh/ssh_host_*_key.pub 2>/dev/null || true

# ---------------------------------------------------------------------------
# 4. Temporary files, logs, and shell history
# ---------------------------------------------------------------------------

echo "Removing temporary files and logs..."

# Shell history for all users.
rm -f /root/.bash_history /home/*/.bash_history 2>/dev/null || true
rm -f /root/.ash_history /home/*/.ash_history 2>/dev/null || true

# Packer-specific temporary files.
rm -rf /tmp/packer-* 2>/dev/null || true

# System logs that are no longer useful in the golden image.
rm -rf /var/log/journal/* 2>/dev/null || true
truncate -s 0 /var/log/syslog 2>/dev/null || true
truncate -s 0 /var/log/messages 2>/dev/null || true
truncate -s 0 /var/log/auth.log 2>/dev/null || true
truncate -s 0 /var/log/kern.log 2>/dev/null || true

# Machine ID: remove so systemd regenerates it on first boot.
# This ensures unique machine IDs per VM instance.
# See https://www.freedesktop.org/software/systemd/man/latest/machine-id.html
truncate -s 0 /etc/machine-id 2>/dev/null || true
rm -f /var/lib/dbus/machine-id 2>/dev/null || true

# ---------------------------------------------------------------------------
# 5. Optional: zero free space for better compression
# ---------------------------------------------------------------------------

# This makes the resulting QCOW2/VHD/VMDK image compress much smaller
# because freed blocks are zeroed rather than containing stale data.
# Skip if AH_SKIP_ZERO_FREE is set (saves ~30 seconds on large disks).
if [ "${AH_SKIP_ZERO_FREE:-}" != "1" ]; then
  echo "Zeroing free space for better image compression..."
  dd if=/dev/zero of=/zero.fill bs=1M 2>/dev/null || true
  rm -f /zero.fill
  sync
fi

echo ""
echo "Image cleanup complete."
