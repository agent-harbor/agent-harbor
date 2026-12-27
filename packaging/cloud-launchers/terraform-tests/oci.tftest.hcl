# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# Plans of terraform/oci with a mock provider (`tofu test`, run by
# ../validate-offline.sh): recovery onto a retained data volume
# (specs/One-Click-Cloud-Launchers.md, "Recovering a hub onto a retained data
# volume"; milestone M8). The provider is mocked because a real plan reads the
# availability domains, the named volume and its attachments (listed in the
# volume's compartment and in the deployment's) from a tenancy;
# what is tested is the module's own logic, with those answers given by the
# runs below. An override must give every attribute of an attachment object
# (OpenTofu refuses a partial one), hence the long literals.

mock_provider "oci" {
  mock_data "oci_identity_availability_domains" { defaults = { availability_domains = [{ name = "AD-1", id = "ad1", compartment_id = "c" }] } }
}

variables {
  compartment_ocid  = "ocid1.compartment.oc1..x"
  image_ocid        = "ocid1.image.oc1..x"
  ssh_source_ranges = ["203.0.113.0/24"]
  ssh_public_key    = "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIEXAMPLEKEY op@example"
}

run "fresh" {
  command = plan
  assert {
    condition     = length(oci_core_volume.data) == 1 && length(data.oci_core_volume.existing) == 0 && length(data.oci_core_volume_attachments.existing) == 0 && length(data.oci_core_volume_attachments.existing_in_deployment) == 0 && oci_core_instance.hub.availability_domain == "AD-1"
    error_message = "without existing_data_volume_id the module creates its volume in the first availability domain"
  }
}

# The volume is in its own compartment, not the deployment's. The instance
# goes to the volume's availability domain; a former attachment that is
# DETACHED does not refuse the volume.
run "recover" {
  command = plan
  variables {
    existing_data_volume_id = "ocid1.volume.oc1.eu-frankfurt-1.abtheljexample"
  }
  override_data {
    target = data.oci_core_volume.existing
    values = { availability_domain = "AD-2", compartment_id = "ocid1.compartment.oc1..vol" }
  }
  override_data {
    target = data.oci_core_volume_attachments.existing
    values = { volume_attachments = [{
      id                                  = "ocid1.volumeattachment.oc1..former"
      state                               = "DETACHED"
      attachment_type                     = "paravirtualized"
      availability_domain                 = "AD-2"
      chap_secret                         = ""
      chap_username                       = ""
      compartment_id                      = "ocid1.compartment.oc1..vol"
      device                              = "/dev/oracleoci/oraclevdb"
      display_name                        = "former"
      encryption_in_transit_type          = "NONE"
      instance_id                         = "ocid1.instance.oc1..former"
      ipv4                                = ""
      ipv6                                = ""
      iqn                                 = ""
      is_agent_auto_iscsi_login_enabled   = false
      is_encryption_in_transit_enabled    = false
      is_multipath                        = false
      is_pv_encryption_in_transit_enabled = false
      is_read_only                        = false
      is_shareable                        = false
      is_volume_created_during_launch     = false
      iscsi_login_state                   = ""
      multipath_devices                   = []
      port                                = 0
      time_created                        = "2026-01-01T00:00:00Z"
      use_chap                            = false
      volume_id                           = "ocid1.volume.oc1.eu-frankfurt-1.abtheljexample"
    }] }
  }
  override_data {
    target = data.oci_core_volume_attachments.existing_in_deployment
    values = { volume_attachments = [] }
  }
  assert {
    condition     = length(oci_core_volume.data) == 0 && oci_core_volume_attachment.data.volume_id == "ocid1.volume.oc1.eu-frankfurt-1.abtheljexample" && oci_core_instance.hub.availability_domain == "AD-2" && data.oci_core_volume_attachments.existing[0].compartment_id == "ocid1.compartment.oc1..vol" && data.oci_core_volume_attachments.existing_in_deployment[0].compartment_id == "ocid1.compartment.oc1..x"
    error_message = "with existing_data_volume_id the named volume is attached in its availability domain, after its attachments are listed in both compartments"
  }
}

run "wrong_ad" {
  command = plan
  variables {
    existing_data_volume_id = "ocid1.volume.oc1.eu-frankfurt-1.abtheljexample"
    availability_domain     = "AD-1"
  }
  override_data {
    target = data.oci_core_volume.existing
    values = { availability_domain = "AD-2", compartment_id = "ocid1.compartment.oc1..vol" }
  }
  override_data {
    target = data.oci_core_volume_attachments.existing
    values = { volume_attachments = [] }
  }
  override_data {
    target = data.oci_core_volume_attachments.existing_in_deployment
    values = { volume_attachments = [] }
  }
  expect_failures = [oci_core_instance.hub]
}

# A volume with an attachment that is not DETACHED, listed in the volume's
# compartment, is refused before the instance.
run "attached" {
  command = plan
  variables {
    existing_data_volume_id = "ocid1.volume.oc1.eu-frankfurt-1.abtheljexample"
  }
  override_data {
    target = data.oci_core_volume.existing
    values = { availability_domain = "AD-2", compartment_id = "ocid1.compartment.oc1..vol" }
  }
  override_data {
    target = data.oci_core_volume_attachments.existing
    values = { volume_attachments = [{
      id                                  = "ocid1.volumeattachment.oc1..former"
      state                               = "ATTACHED"
      attachment_type                     = "paravirtualized"
      availability_domain                 = "AD-2"
      chap_secret                         = ""
      chap_username                       = ""
      compartment_id                      = "ocid1.compartment.oc1..vol"
      device                              = "/dev/oracleoci/oraclevdb"
      display_name                        = "former"
      encryption_in_transit_type          = "NONE"
      instance_id                         = "ocid1.instance.oc1..former"
      ipv4                                = ""
      ipv6                                = ""
      iqn                                 = ""
      is_agent_auto_iscsi_login_enabled   = false
      is_encryption_in_transit_enabled    = false
      is_multipath                        = false
      is_pv_encryption_in_transit_enabled = false
      is_read_only                        = false
      is_shareable                        = false
      is_volume_created_during_launch     = false
      iscsi_login_state                   = ""
      multipath_devices                   = []
      port                                = 0
      time_created                        = "2026-01-01T00:00:00Z"
      use_chap                            = false
      volume_id                           = "ocid1.volume.oc1.eu-frankfurt-1.abtheljexample"
    }] }
  }
  override_data {
    target = data.oci_core_volume_attachments.existing_in_deployment
    values = { volume_attachments = [] }
  }
  expect_failures = [oci_core_instance.hub]
}

# The same, for an attachment by an instance in the deployment's compartment.
run "attached_in_deployment_compartment" {
  command = plan
  variables {
    existing_data_volume_id = "ocid1.volume.oc1.eu-frankfurt-1.abtheljexample"
  }
  override_data {
    target = data.oci_core_volume.existing
    values = { availability_domain = "AD-2", compartment_id = "ocid1.compartment.oc1..vol" }
  }
  override_data {
    target = data.oci_core_volume_attachments.existing
    values = { volume_attachments = [] }
  }
  override_data {
    target = data.oci_core_volume_attachments.existing_in_deployment
    values = { volume_attachments = [{
      id                                  = "ocid1.volumeattachment.oc1..former"
      state                               = "ATTACHED"
      attachment_type                     = "paravirtualized"
      availability_domain                 = "AD-2"
      chap_secret                         = ""
      chap_username                       = ""
      compartment_id                      = "ocid1.compartment.oc1..x"
      device                              = "/dev/oracleoci/oraclevdb"
      display_name                        = "former"
      encryption_in_transit_type          = "NONE"
      instance_id                         = "ocid1.instance.oc1..former"
      ipv4                                = ""
      ipv6                                = ""
      iqn                                 = ""
      is_agent_auto_iscsi_login_enabled   = false
      is_encryption_in_transit_enabled    = false
      is_multipath                        = false
      is_pv_encryption_in_transit_enabled = false
      is_read_only                        = false
      is_shareable                        = false
      is_volume_created_during_launch     = false
      iscsi_login_state                   = ""
      multipath_devices                   = []
      port                                = 0
      time_created                        = "2026-01-01T00:00:00Z"
      use_chap                            = false
      volume_id                           = "ocid1.volume.oc1.eu-frankfurt-1.abtheljexample"
    }] }
  }
  expect_failures = [oci_core_instance.hub]
}
