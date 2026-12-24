# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

# Agent Harbor OSS fleet hub on DigitalOcean
# (specs/One-Click-Cloud-Launchers.md, "Provider-Specific 1-Click Launchers",
# section 5). The module has no provider block: configure digitalocean as usual
# (DIGITALOCEAN_TOKEN).

locals {
  # The reserved IP exists before the Droplet does, so it leads the
  # certificate's addresses (as the Elastic IP does on AWS).
  tls_sans = join(",", concat([digitalocean_reserved_ip.hub.ip_address], var.tls_extra_sans))
}

resource "digitalocean_ssh_key" "operator" {
  name       = "${var.name}-operator"
  public_key = var.ssh_public_key
}

# Recovery onto a retained volume (specs/One-Click-Cloud-Launchers.md,
# "Recovering a hub onto a retained data volume", and section 5): with
# existing_data_volume_id set the module creates no data volume and attaches
# the named one. The provider's volume data source finds a volume by its name,
# optionally within one region, not by its ID, so the module looks the volume
# up by name in var.region (existing_data_volume_name, or the name this module
# gives its volume) when it plans. The Droplet's preconditions then refuse,
# before anything is created, a volume that is not in var.region under that
# name with that ID (the lookup fails when no volume of the name is in the
# region) and a volume attached to a Droplet (its droplet_ids).
locals {
  create_data_volume   = var.existing_data_volume_id == ""
  existing_volume_name = var.existing_data_volume_name != "" ? var.existing_data_volume_name : "${var.name}-data"
}

data "digitalocean_volume" "existing" {
  count  = local.create_data_volume ? 0 : 1
  name   = local.existing_volume_name
  region = var.region
}

# Adding count moved the volume to index 0. This block records the move, so a
# state written before the input existed keeps the volume.
moved {
  from = digitalocean_volume.data
  to   = digitalocean_volume.data[0]
}

# The state of the hub. prevent_destroy makes `terraform destroy` refuse; the
# volume is its own resource, so destroying the Droplet never removes it
# either. No initial file system: ah-hub-volume-mount.service formats it only
# when it holds none and mounts it at /var/lib/ah.
resource "digitalocean_volume" "data" {
  count  = local.create_data_volume ? 1 : 0
  name   = "${var.name}-data"
  region = var.region
  size   = var.data_volume_size_gb
  tags   = ["agent-harbor-hub-data"]

  lifecycle {
    prevent_destroy = true
  }
}

resource "digitalocean_reserved_ip" "hub" {
  region = var.region
}

resource "digitalocean_droplet" "hub" {
  name       = var.name
  image      = var.image
  size       = var.size
  region     = var.region
  ssh_keys   = [digitalocean_ssh_key.operator.fingerprint]
  volume_ids = [local.create_data_volume ? digitalocean_volume.data[0].id : var.existing_data_volume_id]
  monitoring = true
  tags       = ["agent-harbor-hub"]

  # The first-boot BootstrapPayload (Cloud-VM-Bootstrap-Wire.md). Kept in
  # step with render_launcher_cloud_config() in crates/ah-cloud-bootstrap; the
  # validation test compares the two. ssh_cidr is joined with quote-comma-quote
  # because the template writes ["${ssh_cidr}"]: the result is a JSON array of
  # every range the firewall admits (a validated CIDR cannot contain a quote).
  user_data = templatefile("${path.module}/user-data.yaml.tftpl", {
    vm_id                   = var.name
    ssh_public_key          = var.ssh_public_key
    ssh_cidr                = join("\",\"", var.ssh_source_ranges)
    tls_sans                = local.tls_sans
    tls_mode                = var.tls_mode
    public_domain           = var.public_domain
    acme_email              = var.acme_email
    custom_certificate_file = var.custom_certificate_file
    custom_key_file         = var.custom_key_file
    database_backend        = var.database_backend
  })

  lifecycle {
    precondition {
      condition     = var.public_domain == "" || var.acme_email != "" || contains(["custom", "internal-ca"], var.tls_mode)
      error_message = "public_domain needs acme_email (NixOS's ACME module refuses to register without one)."
    }
    precondition {
      condition     = (var.custom_certificate_file == "") == (var.custom_key_file == "")
      error_message = "custom_certificate_file and custom_key_file are given together or not at all."
    }
    precondition {
      condition     = local.create_data_volume ? true : data.digitalocean_volume.existing[0].id == var.existing_data_volume_id
      error_message = "existing_data_volume_id is not the volume named existing_data_volume_name (default: <name>-data) in region: set region to the volume's and existing_data_volume_name to its name."
    }
    precondition {
      condition     = local.create_data_volume ? true : (data.digitalocean_volume.existing[0].droplet_ids == null ? 0 : length(data.digitalocean_volume.existing[0].droplet_ids)) == 0
      error_message = "existing_data_volume_id is attached to a Droplet: power off or destroy the former Droplet and detach the volume first; the module never takes a volume from another Droplet."
    }
  }
}

resource "digitalocean_reserved_ip_assignment" "hub" {
  ip_address = digitalocean_reserved_ip.hub.ip_address
  droplet_id = digitalocean_droplet.hub.id
}

# A DigitalOcean Cloud Firewall denies all outbound traffic that no rule
# allows, so the outbound rules are explicit.
resource "digitalocean_firewall" "hub" {
  name        = var.name
  droplet_ids = [digitalocean_droplet.hub.id]

  inbound_rule {
    protocol         = "tcp"
    port_range       = "22"
    source_addresses = var.ssh_source_ranges
  }
  inbound_rule {
    protocol         = "tcp"
    port_range       = "80" # ACME HTTP-01
    source_addresses = ["0.0.0.0/0", "::/0"]
  }
  inbound_rule {
    protocol         = "tcp"
    port_range       = "443"
    source_addresses = ["0.0.0.0/0", "::/0"]
  }
  inbound_rule {
    protocol         = "udp"
    port_range       = "9443" # QUIC fleet gateway
    source_addresses = ["0.0.0.0/0", "::/0"]
  }

  outbound_rule {
    protocol              = "tcp"
    port_range            = "1-65535"
    destination_addresses = ["0.0.0.0/0", "::/0"]
  }
  outbound_rule {
    protocol              = "udp"
    port_range            = "1-65535"
    destination_addresses = ["0.0.0.0/0", "::/0"]
  }
  outbound_rule {
    protocol              = "icmp"
    destination_addresses = ["0.0.0.0/0", "::/0"]
  }
}
