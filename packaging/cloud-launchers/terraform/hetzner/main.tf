# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

# Agent Harbor OSS fleet hub on Hetzner Cloud
# (specs/One-Click-Cloud-Launchers.md, "Provider-Specific 1-Click Launchers",
# section 4). The module has no provider block: configure hcloud as usual
# (HCLOUD_TOKEN).

locals {
  is_arm = var.server_type == "cax21"
  # Snapshots have no names: the image is the newest snapshot whose label
  # matches, of the server type's architecture.
  image_selector = var.image_selector != "" ? var.image_selector : (local.is_arm ? "agent-harbor-image=oss-hub-arm64" : "agent-harbor-image=oss-hub-x86_64")
  architecture   = local.is_arm ? "arm" : "x86"
  # The primary IPv4 exists before the server does, so it leads the
  # certificate's addresses (as the Elastic IP does on AWS).
  tls_sans = join(",", concat([hcloud_primary_ip.hub.ip_address], var.tls_extra_sans))
}

data "hcloud_image" "hub" {
  count             = var.image_id == "" ? 1 : 0
  with_selector     = local.image_selector
  with_architecture = local.architecture
  most_recent       = true
}

resource "hcloud_primary_ip" "hub" {
  name     = "${var.name}-ipv4"
  type     = "ipv4"
  location = var.location
  # The address is part of the hub's identity (certificate, DNS record): it
  # outlives the server.
  auto_delete = false
}

# TCP 22 from the required ranges, TCP 80 (ACME HTTP-01) and 443, and UDP 9443
# (the QUIC fleet gateway) from anywhere.
resource "hcloud_firewall" "hub" {
  name = var.name

  rule {
    direction  = "in"
    protocol   = "tcp"
    port       = "22"
    source_ips = var.ssh_source_ranges
  }
  rule {
    direction  = "in"
    protocol   = "tcp"
    port       = "80"
    source_ips = ["0.0.0.0/0", "::/0"]
  }
  rule {
    direction  = "in"
    protocol   = "tcp"
    port       = "443"
    source_ips = ["0.0.0.0/0", "::/0"]
  }
  rule {
    direction  = "in"
    protocol   = "udp"
    port       = "9443"
    source_ips = ["0.0.0.0/0", "::/0"]
  }
}

# The state of the hub. prevent_destroy makes `terraform destroy` refuse;
# the volume is its own resource, so deleting the server never removes it
# either. No automount and no format: ah-hub-volume-mount.service formats it
# only when it holds no file system and mounts it at /var/lib/ah.
resource "hcloud_volume" "data" {
  name     = "${var.name}-data"
  size     = var.data_volume_size_gb
  location = var.location
  labels = {
    "agent-harbor" = "hub-data"
  }

  lifecycle {
    prevent_destroy = true
  }
}

resource "hcloud_server" "hub" {
  name         = var.name
  server_type  = var.server_type
  location     = var.location
  image        = var.image_id != "" ? var.image_id : data.hcloud_image.hub[0].id
  firewall_ids = [hcloud_firewall.hub.id]
  labels = {
    "agent-harbor" = "hub"
  }

  public_net {
    ipv4_enabled = true
    ipv4         = hcloud_primary_ip.hub.id
    ipv6_enabled = true
  }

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
  }
}

# Attached after the server exists, so ah-hub-volume-mount.service waits for it
# (up to three minutes) rather than failing. automount stays off.
resource "hcloud_volume_attachment" "data" {
  volume_id = hcloud_volume.data.id
  server_id = hcloud_server.hub.id
  automount = false
}
