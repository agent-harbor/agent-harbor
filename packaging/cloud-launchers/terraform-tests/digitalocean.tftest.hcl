# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# Plans of terraform/digitalocean with a mock provider (`tofu test`, run by
# ../validate-offline.sh): recovery onto a retained data volume
# (specs/One-Click-Cloud-Launchers.md, "Recovering a hub onto a retained data
# volume" and section 5; milestone M8). The provider is mocked because a real
# plan reads the named volume from a DigitalOcean account; what is tested is the
# module's own logic, with the volume's answers (its ID and droplet_ids, both
# computed by the data source) given by the runs below.

mock_provider "digitalocean" {
  mock_resource "digitalocean_reserved_ip" { defaults = { ip_address = "198.51.100.7" } }
  mock_resource "digitalocean_droplet" { defaults = { id = "123456" } }
}

variables {
  ssh_source_ranges = ["203.0.113.0/24"]
  ssh_public_key    = "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIEXAMPLEKEY op@example"
}

run "fresh" {
  command = plan
  assert {
    condition     = length(digitalocean_volume.data) == 1 && length(data.digitalocean_volume.existing) == 0
    error_message = "without existing_data_volume_id the module creates its volume and reads no existing volume"
  }
}

# The volume is looked up by the module's own volume name in the Droplet's
# region, and the one found has the given ID: it is attached.
run "recover" {
  command = plan
  variables { existing_data_volume_id = "506f78a4-e098-11e5-ad9f-000f53306ae1" }
  override_data {
    target = data.digitalocean_volume.existing
    values = { id = "506f78a4-e098-11e5-ad9f-000f53306ae1", droplet_ids = [] }
  }
  assert {
    condition     = length(digitalocean_volume.data) == 0 && digitalocean_droplet.hub.volume_ids == toset(["506f78a4-e098-11e5-ad9f-000f53306ae1"])
    error_message = "with existing_data_volume_id the named volume is attached and no volume is created"
  }
  assert {
    condition     = data.digitalocean_volume.existing[0].name == "agent-harbor-hub-data" && data.digitalocean_volume.existing[0].region == "nyc3"
    error_message = "the volume is looked up as <name>-data in region"
  }
}

run "recover_named" {
  command = plan
  variables {
    existing_data_volume_id   = "506f78a4-e098-11e5-ad9f-000f53306ae1"
    existing_data_volume_name = "old-hub-data"
  }
  override_data {
    target = data.digitalocean_volume.existing
    values = { id = "506f78a4-e098-11e5-ad9f-000f53306ae1", droplet_ids = [] }
  }
  assert {
    condition     = data.digitalocean_volume.existing[0].name == "old-hub-data"
    error_message = "existing_data_volume_name names the volume to look up"
  }
}

# The volume of that name in region is another volume: the given one is not
# there, so it is refused before the Droplet.
run "not_in_region" {
  command = plan
  variables { existing_data_volume_id = "506f78a4-e098-11e5-ad9f-000f53306ae1" }
  override_data {
    target = data.digitalocean_volume.existing
    values = { id = "11111111-2222-3333-4444-555555555555", droplet_ids = [] }
  }
  expect_failures = [digitalocean_droplet.hub]
}

# A volume attached to a Droplet is refused before the Droplet.
run "attached" {
  command = plan
  variables { existing_data_volume_id = "506f78a4-e098-11e5-ad9f-000f53306ae1" }
  override_data {
    target = data.digitalocean_volume.existing
    values = { id = "506f78a4-e098-11e5-ad9f-000f53306ae1", droplet_ids = [987654] }
  }
  expect_failures = [digitalocean_droplet.hub]
}
