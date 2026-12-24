# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

variable "subscription_id" {
  type        = string
  default     = null
  description = "Azure subscription. Null reads ARM_SUBSCRIPTION_ID or the Azure CLI's."
}

variable "location" {
  type    = string
  default = "westeurope"
}

variable "name" {
  type    = string
  default = "agent-harbor-hub"
  validation {
    condition     = can(regex("^[A-Za-z0-9_-]{3,40}$", var.name))
    error_message = "name is 3-40 letters, digits, - or _."
  }
}

variable "ssh_source_ranges" {
  type        = list(string)
  description = "CIDR ranges SSH is open to. There is deliberately no default."
  validation {
    condition     = length(var.ssh_source_ranges) > 0 && alltrue([for c in var.ssh_source_ranges : can(cidrhost(c, 0))])
    error_message = "ssh_source_ranges are CIDR blocks."
  }
}

variable "ssh_public_key" {
  type        = string
  description = "OpenSSH public key for break-glass access as user admin."
  validation {
    condition     = can(regex("^(ssh|ecdsa|sk)-[A-Za-z0-9@.+/= -]+$", var.ssh_public_key))
    error_message = "ssh_public_key must be a single-line OpenSSH public key."
  }
}

variable "vm_size" {
  type        = string
  default     = "Standard_B2s_v2"
  description = "A Gen2, Trusted Launch capable size. Ampere (ps) sizes need the arm64 image."
}

variable "image_id" {
  type        = string
  default     = "/communityGalleries/agent-harbor-images/images/AgentHarborOssHub/versions/latest"
  description = "Community Gallery image version. Use the AgentHarborOssHub-arm64 definition with an Ampere (ps) vm_size."
}

variable "data_disk_size_gb" {
  type    = number
  default = 100
  validation {
    condition     = var.data_disk_size_gb >= 20
    error_message = "The data disk needs at least 20 GB."
  }
}

variable "dns_label" {
  type        = string
  default     = ""
  description = "Optional Azure DNS label: <label>.<location>.cloudapp.azure.com points at the hub."
  validation {
    condition     = can(regex("^([a-z][a-z0-9-]{0,61}[a-z0-9])?$", var.dns_label))
    error_message = "dns_label is a lower-case DNS label."
  }
}

variable "existing_data_volume_id" {
  type        = string
  default     = ""
  description = "Recovery: the resource ID (/subscriptions/.../resourceGroups/<group>/providers/Microsoft.Compute/disks/<name>, the data_disk output) of a retained data disk to attach instead of creating one. It must be detached, regional and in location; the module checks the region and the zones before it creates anything, while a disk still attached elsewhere fails the attachment after the VM is created."
  validation {
    condition     = can(regex("(?i)^(/subscriptions/[^/]+/resourceGroups/[^/]+/providers/Microsoft\\.Compute/disks/[^/]+)?$", var.existing_data_volume_id))
    error_message = "existing_data_volume_id is a managed disk resource ID or empty."
  }
}

# The TLS parameters map onto services.agent-harbor.fleet-hub.tls.* (see the
# spec's Automatic TLS Provisioning).
variable "tls_mode" {
  type    = string
  default = "auto"
  validation {
    condition     = contains(["auto", "acme", "internal-ca", "custom"], var.tls_mode)
    error_message = "tls_mode is auto, acme, internal-ca or custom."
  }
}

variable "public_domain" {
  type        = string
  default     = ""
  description = "AH_PUBLIC_DOMAIN. Must resolve to the external_ip output for ACME to issue."
  validation {
    condition     = can(regex("^([A-Za-z0-9.-]+)?$", var.public_domain))
    error_message = "public_domain is a DNS name."
  }
}

variable "acme_email" {
  type        = string
  default     = ""
  description = "AH_ACME_EMAIL. Required whenever public_domain is set and tls_mode is not custom."
  validation {
    condition     = can(regex("^([A-Za-z0-9._+-]+@[A-Za-z0-9.-]+)?$", var.acme_email))
    error_message = "acme_email is an email address."
  }
}

variable "tls_extra_sans" {
  type    = list(string)
  default = []
  validation {
    condition     = alltrue([for s in var.tls_extra_sans : can(regex("^[A-Za-z0-9.:_-]+$", s))])
    error_message = "tls_extra_sans entries are IP addresses or DNS names."
  }
}

variable "custom_certificate_file" {
  type    = string
  default = ""
  validation {
    condition     = can(regex("^(/[A-Za-z0-9._/-]+)?$", var.custom_certificate_file))
    error_message = "An absolute path."
  }
}

variable "custom_key_file" {
  type    = string
  default = ""
  validation {
    condition     = can(regex("^(/[A-Za-z0-9._/-]+)?$", var.custom_key_file))
    error_message = "An absolute path."
  }
}

# The database the hub runs on (specs/One-Click-Cloud-Launchers.md, Runtime
# Selection of TLS Mode and Database). The image's first-boot selector reads
# AH_DATABASE_BACKEND from /etc/ah/hub-launcher.env once and records the choice
# on the data volume; a volume that already holds the other database is refused.
variable "database_backend" {
  type        = string
  default     = "sqlite"
  description = "AH_DATABASE_BACKEND: the hub's database, sqlite or postgresql, written to /etc/ah/hub-launcher.env at first boot. PostgreSQL needs an instance with at least 8 GiB of RAM (the default settings); on a smaller instance the boot-time selection refuses PostgreSQL and the hub does not start (the refusal is on the serial console)."
  validation {
    condition     = contains(["sqlite", "postgresql"], var.database_backend)
    error_message = "database_backend is sqlite or postgresql."
  }
}
