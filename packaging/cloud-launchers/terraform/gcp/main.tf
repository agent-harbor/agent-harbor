# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

# Agent Harbor OSS fleet hub on GCP (specs/One-Click-Cloud-Launchers.md,
# "Provider-Specific 1-Click Launchers", section 2).

provider "google" {
  project = var.project
  region  = var.region
  zone    = var.zone
}

data "google_compute_image" "hub" {
  project = var.image_project
  family  = var.image_family
}

resource "google_compute_address" "hub" {
  name         = var.name
  address_type = "EXTERNAL"
}

# The state of the hub. prevent_destroy makes `terraform destroy` refuse; the
# instance attaches it with auto_delete = false, so deleting the instance never
# removes it either.
resource "google_compute_disk" "data" {
  name = "${var.name}-data"
  type = var.data_disk_type
  size = var.data_disk_size_gb
  zone = var.zone
  labels = {
    agent-harbor = "hub-data"
  }

  lifecycle {
    prevent_destroy = true
  }
}

resource "google_compute_firewall" "ssh" {
  name          = "${var.name}-ssh"
  network       = var.network
  direction     = "INGRESS"
  source_ranges = var.ssh_source_ranges
  target_tags   = [var.name]

  allow {
    protocol = "tcp"
    ports    = ["22"]
  }
}

resource "google_compute_firewall" "web" {
  name          = "${var.name}-web"
  network       = var.network
  direction     = "INGRESS"
  source_ranges = ["0.0.0.0/0"]
  target_tags   = [var.name]

  allow {
    protocol = "tcp"
    ports    = ["80", "443"] # ACME HTTP-01 / HTTPS
  }
  allow {
    protocol = "udp"
    ports    = ["9443"] # QUIC fleet gateway
  }
}

locals {
  tls_sans = join(",", concat([google_compute_address.hub.address], var.tls_extra_sans))
}

resource "google_compute_instance" "hub" {
  name         = var.name
  machine_type = var.machine_type
  zone         = var.zone
  tags         = [var.name]

  shielded_instance_config {
    enable_secure_boot          = true
    enable_vtpm                 = true
    enable_integrity_monitoring = true
  }

  boot_disk {
    initialize_params {
      image = data.google_compute_image.hub.self_link
      type  = "pd-ssd"
      size  = 30
    }
  }

  attached_disk {
    source      = google_compute_disk.data.id
    device_name = "ah-data"
    mode        = "READ_WRITE"
  }

  network_interface {
    network = var.network
    access_config {
      nat_ip = google_compute_address.hub.address
    }
  }

  metadata = {
    block-project-ssh-keys = "TRUE"
    # The first-boot BootstrapPayload (Cloud-VM-Bootstrap-Wire.md). Kept in
    # step with render_launcher_cloud_config() in crates/ah-cloud-bootstrap;
    # the validation test compares the two. ssh_cidr is joined with
    # quote-comma-quote because the template writes ["${ssh_cidr}"]: the result
    # is a JSON array of every range the firewall admits (a validated CIDR
    # cannot contain a quote).
    user-data = templatefile("${path.module}/user-data.yaml.tftpl", {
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
  }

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
