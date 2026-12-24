# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# Plans of terraform/hetzner with a mock provider (`tofu test`, run by
# ../validate-offline.sh): recovery onto a retained data volume
# (specs/One-Click-Cloud-Launchers.md, "Recovering a hub onto a retained data
# volume"; milestone M8). The provider is mocked because a real plan reads the
# named volume from a Hetzner project.
#
# The module reads the project's volumes (hcloud_volumes, whose objects the
# provider computes) and picks the named one; each run gives that list. The
# accepting run "recover" makes a check that refused every volume fail the test.

mock_provider "hcloud" {
  mock_resource "hcloud_server" { defaults = { id = "1234" } }
  mock_resource "hcloud_volume" { defaults = { id = "5678" } }
  mock_resource "hcloud_primary_ip" { defaults = { id = "91" } }
  mock_resource "hcloud_firewall" { defaults = { id = "92" } }
}

variables {
  image_id          = "42"
  ssh_source_ranges = ["203.0.113.0/24"]
  ssh_public_key    = "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIEXAMPLEKEY op@example"
}

run "fresh" {
  command = plan
  assert {
    condition     = length(hcloud_volume.data) == 1 && length(data.hcloud_volumes.existing) == 0
    error_message = "without existing_data_volume_id the module creates its volume and reads no existing volume"
  }
}

# The named volume is in the server's location and attached to no server (a
# second, attached volume elsewhere in the project does not matter): no data
# volume is created and the named one is attached.
run "recover" {
  command = plan
  variables {
    existing_data_volume_id = "100123456"
    location                = "nbg1"
  }
  override_data {
    target = data.hcloud_volumes.existing
    values = {
      volumes = [
        { id = 100123456, name = "ah-hub-data", location = "nbg1", server_id = null, size = 50, linux_device = "/dev/disk/by-id/scsi-0HC_Volume_100123456", labels = { "agent-harbor" = "hub-data" }, delete_protection = false },
        { id = 100999999, name = "other-data", location = "fsn1", server_id = 4242, size = 50, linux_device = "/dev/disk/by-id/scsi-0HC_Volume_100999999", labels = { "agent-harbor" = "hub-data" }, delete_protection = false },
      ]
    }
  }
  assert {
    condition     = length(hcloud_volume.data) == 0 && length(data.hcloud_volumes.existing) == 1 && hcloud_volume_attachment.data.volume_id == 100123456
    error_message = "with existing_data_volume_id the named volume is attached and none is created"
  }
}

# The named volume is in another location.
run "wrong_location" {
  command = plan
  variables {
    existing_data_volume_id = "100123456"
    location                = "nbg1"
  }
  override_data {
    target = data.hcloud_volumes.existing
    values = {
      volumes = [
        { id = 100123456, name = "ah-hub-data", location = "fsn1", server_id = null, size = 50, linux_device = "/dev/disk/by-id/scsi-0HC_Volume_100123456", labels = { "agent-harbor" = "hub-data" }, delete_protection = false },
        { id = 100999999, name = "other-data", location = "fsn1", server_id = 4242, size = 50, linux_device = "/dev/disk/by-id/scsi-0HC_Volume_100999999", labels = { "agent-harbor" = "hub-data" }, delete_protection = false },
      ]
    }
  }
  expect_failures = [hcloud_server.hub]
}

# The ID names no volume of the project.
run "unknown_id" {
  command = plan
  variables {
    existing_data_volume_id = "100123456"
    location                = "nbg1"
  }
  override_data {
    target = data.hcloud_volumes.existing
    values = {
      volumes = [
        { id = 100999999, name = "other-data", location = "fsn1", server_id = 4242, size = 50, linux_device = "/dev/disk/by-id/scsi-0HC_Volume_100999999", labels = { "agent-harbor" = "hub-data" }, delete_protection = false },
      ]
    }
  }
  expect_failures = [hcloud_server.hub]
}

# The named volume is still attached to a server.
run "attached" {
  command = plan
  variables {
    existing_data_volume_id = "100123456"
    location                = "nbg1"
  }
  override_data {
    target = data.hcloud_volumes.existing
    values = {
      volumes = [
        { id = 100123456, name = "ah-hub-data", location = "nbg1", server_id = 4141, size = 50, linux_device = "/dev/disk/by-id/scsi-0HC_Volume_100123456", labels = { "agent-harbor" = "hub-data" }, delete_protection = false },
        { id = 100999999, name = "other-data", location = "fsn1", server_id = 4242, size = 50, linux_device = "/dev/disk/by-id/scsi-0HC_Volume_100999999", labels = { "agent-harbor" = "hub-data" }, delete_protection = false },
      ]
    }
  }
  expect_failures = [hcloud_server.hub]
}
