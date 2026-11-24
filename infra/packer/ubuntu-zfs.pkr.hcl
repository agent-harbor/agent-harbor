# Copyright 2025 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# Packer template: Ubuntu + ZFS pre-built image for Agent Harbor.
#
# Builds an Ubuntu Server LTS VM image with:
#   - ZFS userspace tools pre-installed (kernel modules included in Ubuntu)
#   - ZFS pool ("tank") pre-configured for workspace snapshots
#   - Agent Harbor installed and verified
#   - SSH hardened (key-only authentication)
#
# Output formats: QCOW2 (primary), VHD, VMDK (via post-processors).
#
# Usage:
#   packer init  ubuntu-zfs.pkr.hcl
#   packer build ubuntu-zfs.pkr.hcl
#
#   # Override variables:
#   packer build -var 'ah_version=1.2.3' ubuntu-zfs.pkr.hcl
#
# Prerequisites:
#   - QEMU/KVM installed (qemu-system-x86_64)
#   - Ubuntu Server ISO downloaded or auto-downloaded by Packer
#   - At least 4 GB RAM and 40 GB free disk for the build
#
# References:
#   - Packer QEMU builder:    https://developer.hashicorp.com/packer/integrations/hashicorp/qemu
#   - Ubuntu server downloads: https://releases.ubuntu.com/
#   - Ubuntu autoinstall:      https://canonical-subiquity.readthedocs-hosted.com/en/latest/reference/autoinstall-reference.html

packer {
  required_plugins {
    qemu = {
      version = ">= 1.1.0"
      source  = "github.com/hashicorp/qemu"
    }
  }
}

# Ubuntu 24.04.2 LTS (Noble Numbat) -- latest LTS with excellent ZFS support.
# Ubuntu includes ZFS kernel modules out-of-the-box; only userspace tools
# (zfsutils-linux) need to be installed.
# See https://releases.ubuntu.com/ for the latest version.
locals {
  ubuntu_version  = "24.04.2"
  ubuntu_iso_url  = "https://releases.ubuntu.com/${local.ubuntu_version}/ubuntu-${local.ubuntu_version}-live-server-amd64.iso"
  ubuntu_checksum = "none"

  # Image naming follows: agent-harbor-<distro>-zfs-<version>
  image_name = "agent-harbor-ubuntu-zfs"
}

# ---------------------------------------------------------------------------
# Source: QEMU builder
# ---------------------------------------------------------------------------
#
# Uses QEMU with KVM acceleration to install Ubuntu from the live server
# ISO.  The autoinstall (subiquity) system reads user-data from Packer's
# built-in HTTP server for a fully unattended installation.
#
# Two disks are attached:
#   - /dev/vda: Root disk (Ubuntu OS)
#   - /dev/vdb: ZFS data disk (workspace snapshots)

source "qemu" "ubuntu-zfs" {
  vm_name          = "${local.image_name}"
  iso_url          = local.ubuntu_iso_url
  iso_checksum     = local.ubuntu_checksum
  output_directory = "${var.output_dir}/ubuntu-zfs-qcow2"

  # VM hardware configuration.
  memory    = var.memory
  cpus      = var.cpus
  disk_size = var.disk_size

  # Attach a second disk for ZFS.
  qemuargs = [
    ["-drive", "file=${var.output_dir}/ubuntu-zfs-data.qcow2,format=qcow2,if=virtio,id=zfs-data"],
  ]

  # Networking: user-mode (SLIRP) with SSH port forwarding.
  net_device       = "virtio-net"
  communicator     = "ssh"
  ssh_username     = var.ssh_username
  ssh_password     = var.ssh_password
  ssh_timeout      = "45m"
  shutdown_command = "sudo shutdown -P now"
  headless         = var.headless

  # Disk format: QCOW2 (primary output).
  format         = "qcow2"
  disk_interface = "virtio"
  accelerator    = "kvm"

  # HTTP server for autoinstall user-data.
  http_directory = "${path.root}/http"

  # Boot commands to trigger Ubuntu autoinstall.
  # The Ubuntu live server ISO shows the GRUB menu; we append kernel
  # parameters to enable autoinstall with our HTTP-served user-data.
  boot_wait = "5s"
  boot_command = [
    # Navigate GRUB menu: press 'e' to edit the default entry.
    "e",
    # Move to the end of the linux kernel command line.
    "<down><down><down><end>",
    # Append autoinstall parameters.
    # ds=nocloud-net tells cloud-init to fetch config from HTTP.
    " autoinstall ds=nocloud-net\\;s=http://{{ .HTTPIP }}:{{ .HTTPPort }}/",
    # Boot with the modified command.
    "<f10>",
    # Wait for the installation to complete (Ubuntu autoinstall can take
    # 10-25 minutes depending on hardware and network speed).
  ]

  # Ubuntu autoinstall typically takes longer than Alpine.
  ssh_handshake_attempts = 100
}

# ---------------------------------------------------------------------------
# Build
# ---------------------------------------------------------------------------

build {
  name = "agent-harbor-ubuntu-zfs"

  sources = ["source.qemu.ubuntu-zfs"]

  # Each execute_command starts with {{ .Vars }}: Packer passes a
  # provisioner's environment_vars to the script only through it
  # (https://developer.hashicorp.com/packer/docs/provisioners/shell#execute_command).

  # --- Pre-build: create the ZFS data disk ---
  provisioner "shell-local" {
    inline = [
      "mkdir -p ${var.output_dir}",
      "qemu-img create -f qcow2 ${var.output_dir}/ubuntu-zfs-data.qcow2 ${var.zfs_disk_size}",
    ]
  }

  # --- Wait for cloud-init to finish ---
  # After Ubuntu autoinstall completes and the VM reboots, cloud-init
  # runs its modules.  We must wait for it to finish before provisioning.
  provisioner "shell" {
    inline = [
      "echo 'Waiting for cloud-init to complete...'",
      "sudo cloud-init status --wait || true",
      "echo 'Cloud-init finished.'",
    ]
  }

  # --- Install ZFS ---
  provisioner "shell" {
    script = "${path.root}/scripts/setup-zfs.sh"
    environment_vars = [
      "AH_ZFS_DISK=${var.zfs_disk_device}",
      "AH_ZFS_POOL_NAME=${var.zfs_pool_name}",
    ]
    execute_command = "{{ .Vars }} sudo -E bash '{{ .Path }}'"
  }

  # --- Install Agent Harbor ---
  provisioner "shell" {
    script = "${path.root}/scripts/install-ah.sh"
    environment_vars = [
      "AH_VERSION=${var.ah_version}",
      "AH_INSTALL_FLAGS=${var.ah_install_flags}",
    ]
    execute_command = "{{ .Vars }} sudo -E bash '{{ .Path }}'"
  }

  # --- Harden SSH ---
  provisioner "shell" {
    script          = "${path.root}/scripts/harden-ssh.sh"
    execute_command = "{{ .Vars }} sudo -E bash '{{ .Path }}'"
  }

  # --- Cleanup ---
  provisioner "shell" {
    script          = "${path.root}/scripts/cleanup.sh"
    execute_command = "{{ .Vars }} sudo -E bash '{{ .Path }}'"
  }

  # --- Post-processors: convert to multiple formats ---

  post-processor "shell-local" {
    inline = [
      "echo '=== Converting to VHD format ==='",
      "qemu-img convert -f qcow2 -O vpc ${var.output_dir}/ubuntu-zfs-qcow2/${local.image_name} ${var.output_dir}/${local.image_name}.vhd",
      "echo '=== Converting to VMDK format ==='",
      "qemu-img convert -f qcow2 -O vmdk ${var.output_dir}/ubuntu-zfs-qcow2/${local.image_name} ${var.output_dir}/${local.image_name}.vmdk",
      "echo '=== Renaming QCOW2 output ==='",
      "cp ${var.output_dir}/ubuntu-zfs-qcow2/${local.image_name} ${var.output_dir}/${local.image_name}.qcow2",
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
