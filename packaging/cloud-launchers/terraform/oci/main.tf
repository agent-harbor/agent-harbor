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

# Recovery onto a retained volume (specs/One-Click-Cloud-Launchers.md,
# "Recovering a hub onto a retained data volume"): with existing_data_volume_id
# set the module creates no data volume, attaches the named one, and reads it
# when it plans, so that the instance's preconditions can refuse, before
# anything is created, a volume outside the instance's availability domain and
# a volume still attached to an instance (a volume of another region is not
# found by the lookup). With no availability_domain
# given, the instance goes to the volume's.
locals {
  create_data_volume = var.existing_data_volume_id == ""
}

data "oci_core_volume" "existing" {
  count     = local.create_data_volume ? 0 : 1
  volume_id = var.existing_data_volume_id
}

# The named volume's attachments. An attachment lives in its instance's
# compartment, and the API lists them one compartment at a time, so they are
# listed in two: the volume's own compartment (where the former stack created
# its instance) and this deployment's compartment (var.compartment_ocid, where
# the new instance goes). Any attachment in either that is not DETACHED
# (ATTACHING, ATTACHED or DETACHING) refuses the volume: the module never takes
# a volume from another instance. An attachment by an instance in a third
# compartment is not seen here; the attachment itself then fails, after the
# instance is created.
data "oci_core_volume_attachments" "existing" {
  count          = local.create_data_volume ? 0 : 1
  compartment_id = data.oci_core_volume.existing[0].compartment_id
  volume_id      = var.existing_data_volume_id
}

data "oci_core_volume_attachments" "existing_in_deployment" {
  count          = local.create_data_volume ? 0 : 1
  compartment_id = var.compartment_ocid
  volume_id      = var.existing_data_volume_id
}

locals {
  availability_domain = var.availability_domain != "" ? var.availability_domain : (local.create_data_volume ? data.oci_identity_availability_domains.ads.availability_domains[0].name : data.oci_core_volume.existing[0].availability_domain)
}

# Adding count moved the volume to index 0. This block records the move, so a
# state written before the input existed keeps the volume.
moved {
  from = oci_core_volume.data
  to   = oci_core_volume.data[0]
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
  count               = local.create_data_volume ? 1 : 0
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
    precondition {
      condition     = local.create_data_volume ? true : data.oci_core_volume.existing[0].availability_domain == local.availability_domain
      error_message = "existing_data_volume_id is not in availability_domain: leave availability_domain empty or set it to the volume's."
    }
    precondition {
      condition = local.create_data_volume ? true : length([for a in concat(
        data.oci_core_volume_attachments.existing[0].volume_attachments == null ? [] : data.oci_core_volume_attachments.existing[0].volume_attachments,
        data.oci_core_volume_attachments.existing_in_deployment[0].volume_attachments == null ? [] : data.oci_core_volume_attachments.existing_in_deployment[0].volume_attachments,
      ) : a if a.state != "DETACHED"]) == 0
      error_message = "existing_data_volume_id is attached to an instance: stop or terminate the former instance and detach the volume first; the module never takes a volume from another instance."
    }
  }
}

# Paravirtualized attachment under a fixed device path, which the guest sees as
# /dev/oracleoci/oraclevdb.
resource "oci_core_volume_attachment" "data" {
  attachment_type = "paravirtualized"
  instance_id     = oci_core_instance.hub.id
  volume_id       = local.create_data_volume ? oci_core_volume.data[0].id : var.existing_data_volume_id
  device          = "/dev/oracleoci/oraclevdb"
  is_read_only    = false
}
