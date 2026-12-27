# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

variable "name" {
  type    = string
  default = "agent-harbor-hub"
  validation {
    # Also the prefix of the volume name, which DigitalOcean limits to
    # lower-case letters, digits and hyphens and to 64 characters, and which
    # is the tail of the guest's /dev/disk/by-id link.
    condition     = can(regex("^[a-z0-9][a-z0-9-]{1,38}[a-z0-9]$", var.name))
    error_message = "name is 3-40 lower-case letters, digits or -, starting and ending with a letter or digit."
  }
}

variable "existing_data_volume_id" {
  type        = string
  default     = ""
  description = "Recovery: the ID (a UUID, the data_volume output) of a retained data volume to attach instead of creating one. It must be detached and in region; the module checks both before it creates the Droplet."
  validation {
    condition     = can(regex("^([0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12})?$", var.existing_data_volume_id))
    error_message = "existing_data_volume_id is a DigitalOcean volume ID (a UUID) or empty."
  }
}

# DigitalOcean's volume data source finds a volume by name (and region) only,
# so the region check of existing_data_volume_id needs the volume's name too.
variable "existing_data_volume_name" {
  type        = string
  default     = ""
  description = "Recovery: the name of the volume existing_data_volume_id names, when it is not <name>-data (the name this module gives its volume). Ignored without existing_data_volume_id."
  validation {
    condition     = can(regex("^([a-z0-9][a-z0-9-]{0,63})?$", var.existing_data_volume_name))
    error_message = "existing_data_volume_name is a DigitalOcean volume name (lowercase letters, digits and dashes, at most 64) or empty."
  }
}

variable "region" {
  type        = string
  default     = "nyc3"
  description = "DigitalOcean region of the Droplet, its volume and its reserved IP (the region must support Block Storage)."
  validation {
    condition     = can(regex("^[a-z]{3}[0-9]$", var.region))
    error_message = "region is a DigitalOcean region slug such as nyc3."
  }
}

variable "size" {
  type        = string
  default     = "s-2vcpu-4gb"
  description = "Droplet size slug. Droplets are x86_64 only."
  validation {
    condition     = can(regex("^[a-z0-9-]+$", var.size))
    error_message = "size is a Droplet size slug."
  }
}

variable "image" {
  type        = string
  default     = "agent-harbor-oss-hub"
  description = "Slug or numeric ID of the 1-Click image (provisional until the Marketplace listing exists)."
  validation {
    condition     = can(regex("^[A-Za-z0-9._-]+$", var.image))
    error_message = "image is an image slug or ID."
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

variable "data_volume_size_gb" {
  type    = number
  default = 100
  validation {
    condition     = var.data_volume_size_gb >= 1 && var.data_volume_size_gb <= 16384
    error_message = "A DigitalOcean volume is 1-16384 GB."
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
