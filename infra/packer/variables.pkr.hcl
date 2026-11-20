# Copyright 2025 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# Common Packer variables for Agent Harbor ZFS-enabled VM images.
#
# These variables are shared across all Packer templates (Alpine, Ubuntu)
# and can be overridden at build time via:
#   packer build -var 'ah_version=1.2.3' -var 'disk_size=20G' .
#
# Or via a .pkrvars.hcl file:
#   packer build -var-file=custom.pkrvars.hcl alpine-zfs.pkr.hcl
#
# References:
#   - Packer variables: https://developer.hashicorp.com/packer/docs/templates/hcl_templates/variables

variable "ah_version" {
  type        = string
  default     = "latest"
  description = "Agent Harbor version to install. Use 'latest' for the most recent release."
}

variable "ah_install_flags" {
  type        = string
  default     = ""
  description = "Additional flags to pass to the AH install script (e.g., '--variant agent-harbor-cli')."
}

variable "disk_size" {
  type        = string
  default     = "10G"
  description = "Root disk size for the VM image."
}

variable "zfs_disk_size" {
  type        = string
  default     = "20G"
  description = "Size of the secondary disk used for the ZFS pool."
}

variable "memory" {
  type        = number
  default     = 2048
  description = "Memory in MB allocated to the build VM."
}

variable "cpus" {
  type        = number
  default     = 2
  description = "Number of CPUs allocated to the build VM."
}

variable "output_dir" {
  type        = string
  default     = "output"
  description = "Directory where built images are placed."
}

variable "headless" {
  type        = bool
  default     = true
  description = "Run the VM in headless mode (no GUI). Set to false for debugging."
}

variable "ssh_username" {
  type        = string
  default     = "ah"
  description = "SSH username for Packer to connect to the build VM."
}

variable "ssh_password" {
  type        = string
  default     = "packer"
  sensitive   = true
  description = "Temporary SSH password for Packer provisioning. This is removed during image cleanup."
}

variable "zfs_pool_name" {
  type        = string
  default     = "tank"
  description = "Name for the ZFS pool created on the data disk."
}

variable "zfs_disk_device" {
  type        = string
  default     = "/dev/vdb"
  description = "Block device path for the ZFS data disk inside the VM."
}
