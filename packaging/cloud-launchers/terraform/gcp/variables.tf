# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

variable "project" {
  type        = string
  description = "GCP project."
}

variable "region" {
  type    = string
  default = "us-central1"
}

variable "zone" {
  type    = string
  default = "us-central1-a"
}

variable "network" {
  type    = string
  default = "default"
}

variable "name" {
  type    = string
  default = "agent-harbor-hub"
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

variable "machine_type" {
  type    = string
  default = "e2-standard-2"
}

variable "image_project" {
  type    = string
  default = "agent-harbor-images"
}

variable "image_family" {
  type        = string
  default     = "agent-harbor-oss-hub"
  description = "Use agent-harbor-oss-hub-arm64 with a T2A machine_type."
}

variable "data_disk_type" {
  type    = string
  default = "pd-ssd"
}

variable "data_disk_size_gb" {
  type    = number
  default = 100
  validation {
    condition     = var.data_disk_size_gb >= 20
    error_message = "The data disk needs at least 20 GB."
  }
}

variable "existing_data_volume_id" {
  type        = string
  default     = ""
  description = "Recovery: the ID (projects/<project>/zones/<zone>/disks/<name>, the data_disk output) of a retained data disk to attach instead of creating one. It must be detached, in zone and in project; the module checks before it creates anything."
  validation {
    condition     = can(regex("^(projects/[^/]+/zones/[^/]+/disks/[^/]+)?$", var.existing_data_volume_id))
    error_message = "existing_data_volume_id is projects/<project>/zones/<zone>/disks/<name> or empty."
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
