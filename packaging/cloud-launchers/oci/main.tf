# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

# Agent Harbor OSS fleet hub as an OCI Resource Manager stack
# (specs/One-Click-Cloud-Launchers.md, "Provider-Specific 1-Click Launchers",
# section 6). This file, schema.yaml and a copy of ../terraform/oci as ./module
# make up stack.zip (the Deploy to Oracle Cloud button's stack source); the
# resources live in that module once, so the stack and the plain Terraform
# module cannot drift apart. schema.yaml renders the variables below as the
# Console form (dropdowns for the compartment, the shape and the SSH key).

variable "region" {
  type        = string
  description = "Supplied by Resource Manager."
}

variable "compartment_ocid" {
  type = string
}

variable "shape" {
  type    = string
  default = "VM.Standard.E4.Flex"
}

variable "ocpus" {
  type    = number
  default = 2
}

variable "memory_in_gbs" {
  type    = number
  default = 12
}

variable "ssh_public_key" {
  type = string
}

variable "ssh_source_cidr" {
  type = string
}

variable "data_volume_size_gb" {
  type    = number
  default = 100
}

variable "public_domain" {
  type    = string
  default = ""
}

variable "acme_email" {
  type    = string
  default = ""
}

variable "tls_mode" {
  type    = string
  default = "auto"
}

variable "database_backend" {
  type        = string
  default     = "sqlite"
  description = "AH_DATABASE_BACKEND: the hub's database, sqlite or postgresql, written to /etc/ah/hub-launcher.env at first boot. PostgreSQL needs an instance with at least 8 GiB of RAM (the default settings); on a smaller instance the boot-time selection refuses PostgreSQL and the hub does not start (the refusal is on the serial console)."
  validation {
    condition     = contains(["sqlite", "postgresql"], var.database_backend)
    error_message = "database_backend is sqlite or postgresql."
  }
}

variable "tls_extra_sans" {
  type    = string
  default = ""
}

variable "image_ocid" {
  type    = string
  default = ""
}

# Recovery onto a retained Block Volume (specs/One-Click-Cloud-Launchers.md,
# "Recovering a hub onto a retained data volume"): the module creates no volume,
# attaches this one, and places the instance in its availability domain.
variable "existing_data_volume_id" {
  type    = string
  default = ""
}

# The root must name the provider's source itself: a provider block whose local
# name the root does not declare means hashicorp/oci, a different provider from
# the module's oracle/oci, which then would not receive this region. The
# version constraint stays in module/versions.tf, once.
terraform {
  required_providers {
    oci = {
      source = "oracle/oci"
    }
  }
}

provider "oci" {
  region = var.region
}

module "hub" {
  source = "./module"

  compartment_ocid    = var.compartment_ocid
  shape               = var.shape
  ocpus               = var.ocpus
  memory_in_gbs       = var.memory_in_gbs
  ssh_public_key      = var.ssh_public_key
  ssh_source_ranges   = [var.ssh_source_cidr]
  data_volume_size_gb = var.data_volume_size_gb
  public_domain       = var.public_domain
  acme_email          = var.acme_email
  tls_mode            = var.tls_mode
  database_backend    = var.database_backend
  # Resource Manager variables are strings: a comma-separated list here.
  tls_extra_sans = var.tls_extra_sans == "" ? [] : split(",", var.tls_extra_sans)
  image_ocid     = var.image_ocid

  existing_data_volume_id = var.existing_data_volume_id
}

output "public_ip" {
  description = "Public address of the hub. Point the public domain's DNS record here."
  value       = module.hub.public_ip
}

output "hub_url" {
  value = module.hub.hub_url
}

output "data_volume" {
  value = module.hub.data_volume
}
