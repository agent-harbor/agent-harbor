# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

variable "compartment_ocid" {
  type        = string
  description = "Compartment the hub's resources are created in."
}

variable "availability_domain" {
  type        = string
  default     = ""
  description = "Availability domain name; empty selects the first of the region."
}

variable "existing_data_volume_id" {
  type        = string
  default     = ""
  description = "Recovery: the OCID of a retained data Block Volume to attach instead of creating one. It must be detached and in the instance's availability domain (used when availability_domain is empty); the module checks before it creates the instance."
  validation {
    condition     = can(regex("^(ocid1\\.volume\\.[A-Za-z0-9._-]+)?$", var.existing_data_volume_id))
    error_message = "existing_data_volume_id is a volume OCID (ocid1.volume....) or empty."
  }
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

variable "shape" {
  type        = string
  default     = "VM.Standard.E4.Flex"
  description = "VM.Standard.E4.Flex (x86_64) or VM.Standard.A1.Flex (arm64, Always Free compatible)."
  validation {
    condition     = contains(["VM.Standard.E4.Flex", "VM.Standard.A1.Flex"], var.shape)
    error_message = "shape is VM.Standard.E4.Flex or VM.Standard.A1.Flex."
  }
}

variable "ocpus" {
  type    = number
  default = 2
  validation {
    condition     = var.ocpus >= 1 && var.ocpus <= 64
    error_message = "ocpus is 1-64."
  }
}

variable "memory_in_gbs" {
  type    = number
  default = 12
  validation {
    condition     = var.memory_in_gbs >= 1 && var.memory_in_gbs <= 1024
    error_message = "memory_in_gbs is 1-1024."
  }
}

variable "image_name" {
  type        = string
  default     = ""
  description = "Display name of the custom image; empty selects agent-harbor-oss-hub-<arch> for the shape."
  validation {
    condition     = can(regex("^[A-Za-z0-9._-]*$", var.image_name))
    error_message = "image_name is letters, digits, . _ and -."
  }
}

variable "image_ocid" {
  type        = string
  default     = ""
  description = "OCID of the image; overrides the lookup by image_name."
  validation {
    condition     = can(regex("^(ocid1\\.image\\.[A-Za-z0-9._-]+)?$", var.image_ocid))
    error_message = "image_ocid is an image OCID."
  }
}

variable "data_volume_size_gb" {
  type    = number
  default = 100
  validation {
    condition     = var.data_volume_size_gb >= 50
    error_message = "A Block Volume is at least 50 GB."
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
