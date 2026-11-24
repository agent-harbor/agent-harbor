# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

# Agent Harbor OSS fleet hub on Oracle Cloud Infrastructure
# (specs/One-Click-Cloud-Launchers.md, "Provider-Specific 1-Click Launchers",
# section 6). The module has no provider block so that it serves both uses: a
# Terraform root configures the oci provider as usual (OCI_* environment
# variables or ~/.oci/config), and the Resource Manager stack in ../../oci
# instantiates it as ./module.

locals {
  is_arm = var.shape == "VM.Standard.A1.Flex"
  # The image is per architecture; the OCI custom image is looked up by
  # display name unless an OCID is given (an OCID is per region).
  image_name = var.image_name != "" ? var.image_name : (local.is_arm ? "agent-harbor-oss-hub-arm64" : "agent-harbor-oss-hub-x86_64")
  image_id   = var.image_ocid != "" ? var.image_ocid : data.oci_core_images.hub[0].images[0].id
  # OCI assigns the public address after launch, so it cannot be in the
  # first-boot document: tls_extra_sans carries what the certificate covers.
  tls_sans = join(",", var.tls_extra_sans)
}

data "oci_identity_availability_domains" "ads" {
  compartment_id = var.compartment_ocid
}

data "oci_core_images" "hub" {
  count          = var.image_ocid == "" ? 1 : 0
  compartment_id = var.compartment_ocid
  display_name   = local.image_name
  sort_by        = "TIMECREATED"
  sort_order     = "DESC"
}

locals {
  availability_domain = var.availability_domain != "" ? var.availability_domain : data.oci_identity_availability_domains.ads.availability_domains[0].name
}

resource "oci_core_vcn" "hub" {
  compartment_id = var.compartment_ocid
  display_name   = "${var.name}-vcn"
  cidr_blocks    = ["10.42.0.0/16"]
}

resource "oci_core_internet_gateway" "hub" {
  compartment_id = var.compartment_ocid
  vcn_id         = oci_core_vcn.hub.id
  display_name   = "${var.name}-igw"
  enabled        = true
}

resource "oci_core_route_table" "hub" {
  compartment_id = var.compartment_ocid
  vcn_id         = oci_core_vcn.hub.id
  display_name   = "${var.name}-rt"

  route_rules {
    destination       = "0.0.0.0/0"
    destination_type  = "CIDR_BLOCK"
    network_entity_id = oci_core_internet_gateway.hub.id
  }
}

# Protocol numbers: 6 is TCP, 17 is UDP.
resource "oci_core_security_list" "hub" {
  compartment_id = var.compartment_ocid
  vcn_id         = oci_core_vcn.hub.id
  display_name   = "${var.name}-sl"

  egress_security_rules {
    destination = "0.0.0.0/0"
    protocol    = "all"
  }

  dynamic "ingress_security_rules" {
    for_each = var.ssh_source_ranges
    content {
      source   = ingress_security_rules.value
      protocol = "6"
      tcp_options {
        min = 22
        max = 22
      }
    }
  }
  ingress_security_rules {
    source   = "0.0.0.0/0"
    protocol = "6"
    tcp_options {
      min = 80 # ACME HTTP-01
      max = 80
    }
  }
  ingress_security_rules {
    source   = "0.0.0.0/0"
    protocol = "6"
    tcp_options {
      min = 443
      max = 443
    }
  }
  ingress_security_rules {
    source   = "0.0.0.0/0"
    protocol = "17"
    udp_options {
      min = 9443 # QUIC fleet gateway
      max = 9443
    }
  }
}

resource "oci_core_subnet" "hub" {
  compartment_id    = var.compartment_ocid
  vcn_id            = oci_core_vcn.hub.id
  display_name      = "${var.name}-subnet"
  cidr_block        = "10.42.0.0/24"
  route_table_id    = oci_core_route_table.hub.id
  security_list_ids = [oci_core_security_list.hub.id]
}

# The state of the hub. prevent_destroy makes `terraform destroy` (and a
# Resource Manager Destroy job) refuse; the volume is its own resource, so
# terminating the instance never removes it either.
resource "oci_core_volume" "data" {
  compartment_id      = var.compartment_ocid
  availability_domain = local.availability_domain
  display_name        = "${var.name}-data"
  size_in_gbs         = var.data_volume_size_gb
  vpus_per_gb         = 10
  freeform_tags = {
    "agent-harbor" = "hub-data"
  }

  lifecycle {
    prevent_destroy = true
  }
}

resource "oci_core_instance" "hub" {
  compartment_id      = var.compartment_ocid
  availability_domain = local.availability_domain
  display_name        = var.name
  shape               = var.shape

  shape_config {
    ocpus         = var.ocpus
    memory_in_gbs = var.memory_in_gbs
  }

  source_details {
    source_type             = "image"
    source_id               = local.image_id
    boot_volume_size_in_gbs = 50
  }

  create_vnic_details {
    subnet_id        = oci_core_subnet.hub.id
    assign_public_ip = true
  }

  metadata = {
    ssh_authorized_keys = var.ssh_public_key
    # The first-boot BootstrapPayload (Cloud-VM-Bootstrap-Wire.md), carried as
    # user_data (base64). Kept in step with render_launcher_cloud_config() in
    # crates/ah-cloud-bootstrap; the validation test compares the two. ssh_cidr
    # is joined with quote-comma-quote because the template writes
    # ["${ssh_cidr}"]: the result is a JSON array of every range the security
    # list admits (a validated CIDR cannot contain a quote).
    user_data = base64encode(templatefile("${path.module}/user-data.yaml.tftpl", {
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
    }))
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
    precondition {
      condition     = !local.is_arm || (var.ocpus >= 2 && var.ocpus <= 4 && var.memory_in_gbs >= 12 && var.memory_in_gbs <= 24)
      error_message = "VM.Standard.A1.Flex (Always Free compatible) takes 2-4 OCPUs and 12-24 GiB of memory."
    }
  }
}

# Paravirtualized attachment under a fixed device path, which the guest sees as
# /dev/oracleoci/oraclevdb.
resource "oci_core_volume_attachment" "data" {
  attachment_type = "paravirtualized"
  instance_id     = oci_core_instance.hub.id
  volume_id       = oci_core_volume.data.id
  device          = "/dev/oracleoci/oraclevdb"
  is_read_only    = false
}
