# Copyright 2025 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# Packer template: Alpine Linux + ZFS pre-built image for Agent Harbor.
#
# Builds a minimal Alpine Linux VM image with:
#   - ZFS kernel modules and tools pre-installed
#   - ZFS pool ("tank") pre-configured for workspace snapshots
#   - Agent Harbor installed and verified
#   - SSH hardened (key-only authentication)
#
# Output formats: QCOW2 (primary), VHD, VMDK (via post-processors).
#
# Usage:
#   packer init  alpine-zfs.pkr.hcl
#   packer build alpine-zfs.pkr.hcl
#
#   # Override variables:
#   packer build -var 'ah_version=1.2.3' -var 'disk_size=20G' alpine-zfs.pkr.hcl
#
# Prerequisites:
#   - QEMU/KVM installed (qemu-system-x86_64)
#   - Alpine ISO downloaded or auto-downloaded by Packer
#   - At least 4 GB RAM and 30 GB free disk for the build
#
# References:
#   - Packer QEMU builder: https://developer.hashicorp.com/packer/integrations/hashicorp/qemu
#   - Alpine downloads:    https://alpinelinux.org/downloads/
#   - Alpine wiki:         https://wiki.alpinelinux.org/wiki/Installation

packer {
  required_plugins {
    qemu = {
      version = ">= 1.1.0"
      source  = "github.com/hashicorp/qemu"
    }
  }
}

# Alpine 3.21 "virtual" ISO -- optimised for virtual machines (no firmware
# blobs, smaller kernel).
# See https://alpinelinux.org/downloads/ for the latest version.
locals {
  alpine_version  = "3.21"
  alpine_release  = "3.21.3"
  alpine_iso_url  = "https://dl-cdn.alpinelinux.org/alpine/v${local.alpine_version}/releases/x86_64/alpine-virt-${local.alpine_release}-x86_64.iso"
  alpine_checksum = "none"

  # Image naming follows: agent-harbor-<distro>-zfs-<version>
  image_name = "agent-harbor-alpine-zfs"
}

# ---------------------------------------------------------------------------
# Source: QEMU builder
# ---------------------------------------------------------------------------
#
# Uses QEMU with KVM acceleration to install Alpine from ISO.  Two disks
# are attached:
#   - /dev/vda: Root disk (Alpine OS)
#   - /dev/vdb: ZFS data disk (workspace snapshots)
#
# The built-in HTTP server serves the Alpine answers file for unattended
# installation.  Boot commands type the setup-alpine invocation into the
# console.

source "qemu" "alpine-zfs" {
  vm_name          = "${local.image_name}"
  iso_url          = local.alpine_iso_url
  iso_checksum     = local.alpine_checksum
  output_directory = "${var.output_dir}/alpine-zfs-qcow2"

  # VM hardware configuration.
  memory    = var.memory
  cpus      = var.cpus
  disk_size = var.disk_size

  # Attach a second disk for ZFS.
  # Packer's QEMU builder supports qemuargs for additional disk devices.
  qemuargs = [
    ["-drive", "file=${var.output_dir}/alpine-zfs-data.qcow2,format=qcow2,if=virtio,id=zfs-data"],
  ]

  # Networking: user-mode (SLIRP) with SSH port forwarding.
  # No root privileges required.
  net_device       = "virtio-net"
  communicator     = "ssh"
  ssh_username     = var.ssh_username
  ssh_password     = var.ssh_password
  ssh_timeout      = "30m"
  shutdown_command = "sudo poweroff"
  headless         = var.headless

  # Disk format: QCOW2 (primary output).
  format         = "qcow2"
  disk_interface = "virtio"
  accelerator    = "kvm"

  # HTTP server for the Alpine answers file.
  http_directory = "${path.root}/http"

  # Boot commands to start unattended installation.
  # Alpine's ISO boots to a login prompt; we log in as root (no password),
  # then run setup-alpine with our answers file.
  boot_wait = "30s"
  boot_command = [
    "root<enter>",
    "<wait5>",
    # Set up networking first so we can fetch the answers file.
    "ifconfig eth0 up && udhcpc -i eth0<enter>",
    "<wait5>",
    # Enable the community repository (needed for ZFS and other packages).
    "echo 'https://dl-cdn.alpinelinux.org/alpine/v${local.alpine_version}/community' >> /etc/apk/repositories<enter>",
    "<wait2>",
    # Fetch and run setup-alpine with the answers file.
    "setup-alpine -f http://{{ .HTTPIP }}:{{ .HTTPPort }}/alpine-answers.txt<enter>",
    "<wait5>",
    # Answer the root password prompt.
    "${var.ssh_password}<enter>",
    "<wait2>",
    "${var.ssh_password}<enter>",
    "<wait2>",
    # Answer the disk erase confirmation.
    "y<enter>",
    # Wait for installation to complete.
    "<wait120>",
    # Reboot into the installed system.
    "reboot<enter>",
    "<wait30>",
    # Login after reboot.
    "root<enter>",
    "<wait3>",
    "${var.ssh_password}<enter>",
    "<wait3>",
    # Create the 'ah' user with sudo and enable SSH access.
    "adduser -D ${var.ssh_username}<enter>",
    "<wait2>",
    "echo '${var.ssh_username}:${var.ssh_password}' | chpasswd<enter>",
    "<wait2>",
    "apk add sudo bash curl<enter>",
    "<wait10>",
    "echo '${var.ssh_username} ALL=(ALL) NOPASSWD:ALL' > /etc/sudoers.d/${var.ssh_username}<enter>",
    "<wait2>",
    # Enable and start SSH if not already running.
    "rc-update add sshd default<enter>",
    "<wait2>",
    "service sshd start<enter>",
    "<wait5>",
  ]
}

# ---------------------------------------------------------------------------
# Build
# ---------------------------------------------------------------------------

build {
  name = "agent-harbor-alpine-zfs"

  sources = ["source.qemu.alpine-zfs"]

  # Each execute_command starts with {{ .Vars }}: Packer passes a
  # provisioner's environment_vars to the script only through it
  # (https://developer.hashicorp.com/packer/docs/provisioners/shell#execute_command).

  # --- Pre-build: create the ZFS data disk ---
  # This must exist before the QEMU VM starts.
  provisioner "shell-local" {
    inline = [
      "mkdir -p ${var.output_dir}",
      "qemu-img create -f qcow2 ${var.output_dir}/alpine-zfs-data.qcow2 ${var.zfs_disk_size}",
    ]
  }

  # --- Enable community repository (needed for ZFS) ---
  provisioner "shell" {
    inline = [
      "echo 'https://dl-cdn.alpinelinux.org/alpine/v${local.alpine_version}/community' | sudo tee -a /etc/apk/repositories",
      "sudo apk update",
    ]
  }

  # --- Install ZFS ---
  provisioner "shell" {
    script = "${path.root}/scripts/setup-zfs.sh"
    environment_vars = [
      "AH_ZFS_DISK=${var.zfs_disk_device}",
      "AH_ZFS_POOL_NAME=${var.zfs_pool_name}",
    ]
    execute_command = "{{ .Vars }} sudo -E sh '{{ .Path }}'"
  }

  # --- Install Agent Harbor ---
  provisioner "shell" {
    script = "${path.root}/scripts/install-ah.sh"
    environment_vars = [
      "AH_VERSION=${var.ah_version}",
      "AH_INSTALL_FLAGS=${var.ah_install_flags}",
    ]
    execute_command = "{{ .Vars }} sudo -E sh '{{ .Path }}'"
  }

  # --- Harden SSH ---
  provisioner "shell" {
    script          = "${path.root}/scripts/harden-ssh.sh"
    execute_command = "{{ .Vars }} sudo -E sh '{{ .Path }}'"
  }

  # --- Cleanup ---
  provisioner "shell" {
    script          = "${path.root}/scripts/cleanup.sh"
    execute_command = "{{ .Vars }} sudo -E sh '{{ .Path }}'"
  }

  # --- Post-processors: convert to multiple formats ---

  # The primary output is already QCOW2 from the QEMU builder.
  # Generate VHD and VMDK via qemu-img convert.

  post-processor "shell-local" {
    inline = [
      "echo '=== Converting to VHD format ==='",
      "qemu-img convert -f qcow2 -O vpc ${var.output_dir}/alpine-zfs-qcow2/${local.image_name} ${var.output_dir}/${local.image_name}.vhd",
      "echo '=== Converting to VMDK format ==='",
      "qemu-img convert -f qcow2 -O vmdk ${var.output_dir}/alpine-zfs-qcow2/${local.image_name} ${var.output_dir}/${local.image_name}.vmdk",
      "echo '=== Renaming QCOW2 output ==='",
      "cp ${var.output_dir}/alpine-zfs-qcow2/${local.image_name} ${var.output_dir}/${local.image_name}.qcow2",
      "echo '=== All image formats generated ==='",
      "ls -lh ${var.output_dir}/${local.image_name}.*",
    ]
  }

  # Generate SHA256 checksums for all image formats.
  post-processor "shell-local" {
    inline = [
      "cd ${var.output_dir} && sha256sum ${local.image_name}.qcow2 ${local.image_name}.vhd ${local.image_name}.vmdk > ${local.image_name}.SHA256SUMS",
      "echo '=== SHA256 Checksums ==='",
      "cat ${var.output_dir}/${local.image_name}.SHA256SUMS",
    ]
  }
}
