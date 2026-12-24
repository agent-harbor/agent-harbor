# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

variable "name" {
  type    = string
  default = "agent-harbor-hub"
  validation {
    condition     = can(regex("^[A-Za-z0-9_-]{3,40}$", var.name))
    error_message = "name is 3-40 letters, digits, - or _."
  }
}

variable "existing_data_volume_id" {
  type        = string
  default     = ""
  description = "Recovery: the ID (a number) of a retained data Volume to attach instead of creating one. It must be detached and in location; the module checks before it creates the server."
  validation {
    condition     = can(regex("^([0-9]+)?$", var.existing_data_volume_id))
    error_message = "existing_data_volume_id is a Hetzner Volume ID (digits) or empty."
  }
}

variable "location" {
  type        = string
  default     = "fsn1"
  description = "Hetzner location of the server, its primary IP and the data volume (cax21 is offered in the European locations only)."
  validation {
    condition     = can(regex("^[a-z]{3}[0-9]$", var.location))
    error_message = "location is a Hetzner location name such as fsn1."
  }
}

variable "server_type" {
  type        = string
  default     = "cpx21"
  description = "cpx21 (x86_64) or cax21 (Ampere arm64)."
  validation {
    condition     = contains(["cpx21", "cax21"], var.server_type)
    error_message = "server_type is cpx21 or cax21."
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

variable "image_selector" {
  type        = string
  default     = ""
  description = "Label selector of the appliance snapshot; empty selects agent-harbor-image=oss-hub-<arch> for the server type."
  validation {
    condition     = can(regex("^[A-Za-z0-9._=,/-]*$", var.image_selector))
    error_message = "image_selector is a label selector."
  }
}

variable "image_id" {
  type        = string
  default     = ""
  description = "Numeric ID of the snapshot; overrides the lookup by image_selector."
  validation {
    condition     = can(regex("^[0-9]*$", var.image_id))
    error_message = "image_id is a number."
  }
}

variable "data_volume_size_gb" {
  type    = number
  default = 100
  validation {
    condition     = var.data_volume_size_gb >= 10 && var.data_volume_size_gb <= 10240
    error_message = "A Hetzner Volume is 10-10240 GB."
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
  description = "AH_PUBLIC_DOMAIN. Must resolve to the public_ip output for ACME to issue."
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
