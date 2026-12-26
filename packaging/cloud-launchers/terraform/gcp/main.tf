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

# Recovery onto a retained volume (specs/One-Click-Cloud-Launchers.md,
# "Recovering a hub onto a retained data volume"): with existing_data_volume_id
# set the module creates no data volume, attaches the named one, and reads it
# when it plans, so that the instance's preconditions can refuse, before
# anything is created, a disk outside var.zone and a disk that an instance
# still uses (the disk's `users`, the instances it is attached to). The ID is
# the disk's Terraform ID (the data_disk output),
# projects/<project>/zones/<zone>/disks/<name>.
# local.create_data_volume is defined in the locals block before the instance.

data "google_compute_disk" "existing" {
  count   = local.create_data_volume ? 0 : 1
  project = local.existing_disk.project
  zone    = local.existing_disk.zone
  name    = local.existing_disk.name
}

# Adding count moved the disk to index 0. This block records the move, so a
# state written before the input existed keeps the disk (the module never
# renames or drops it: the spec's GCP Retention).
moved {
  from = google_compute_disk.data
  to   = google_compute_disk.data[0]
}

# The state of the hub. prevent_destroy makes `terraform destroy` refuse; the
# instance attaches it with auto_delete = false, so deleting the instance never
# removes it either.
resource "google_compute_disk" "data" {
  count = local.create_data_volume ? 1 : 0
  name  = "${var.name}-data"
  type  = var.data_disk_type
  size  = var.data_disk_size_gb
  zone  = var.zone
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
  # Whether this module creates the data volume (no existing_data_volume_id).
  create_data_volume = var.existing_data_volume_id == ""
  existing_disk      = local.create_data_volume ? null : regex("^projects/(?P<project>[^/]+)/zones/(?P<zone>[^/]+)/disks/(?P<name>[^/]+)$", var.existing_data_volume_id)
  tls_sans           = join(",", concat([google_compute_address.hub.address], var.tls_extra_sans))
  # The disk the instance gets: the one created here, or the named one.
  data_disk_id = local.create_data_volume ? google_compute_disk.data[0].id : var.existing_data_volume_id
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
    source      = local.data_disk_id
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
    # The disk is read by the project, zone and name in its ID (the data
    # source takes them as arguments), so a disk that the read finds is in the
    # ID's project and zone; these compare them with the deployment's. A disk
    # of another project cannot be attached to this instance.
    precondition {
      condition     = local.create_data_volume ? true : local.existing_disk.project == var.project
      error_message = "existing_data_volume_id is a disk of another project: deploy into the disk's project."
    }
    precondition {
      condition     = local.create_data_volume ? true : basename(data.google_compute_disk.existing[0].zone) == var.zone
      error_message = "existing_data_volume_id is not in var.zone: set zone (and region) to the disk's zone."
    }
    precondition {
      condition     = local.create_data_volume ? true : (data.google_compute_disk.existing[0].users == null ? 0 : length(data.google_compute_disk.existing[0].users)) == 0
      error_message = "existing_data_volume_id is attached to an instance: stop or delete the former instance and detach the disk first; the module never takes a disk from another instance."
    }
  }
}
