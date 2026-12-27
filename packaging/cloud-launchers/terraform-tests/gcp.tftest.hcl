# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# Plans of terraform/gcp with a mock provider (`tofu test`, run by
# ../validate-offline.sh): recovery onto a retained data volume
# (specs/One-Click-Cloud-Launchers.md, "Recovering a hub onto a retained data
# volume"; milestone M8). The provider is mocked because a real plan reads the
# image and the named disk from a Google Cloud project; what is tested is the
# module's own logic, with the disk's answers given by the runs below.

mock_provider "google" {
  mock_data "google_compute_image" { defaults = { self_link = "projects/p/global/images/i" } }
}

variables {
  project           = "ah-project"
  zone              = "europe-west1-b"
  region            = "europe-west1"
  ssh_source_ranges = ["203.0.113.0/24"]
  ssh_public_key    = "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIEXAMPLEKEY op@example"
}

run "fresh" {
  command = plan
  assert {
    condition     = length(google_compute_disk.data) == 1 && length(data.google_compute_disk.existing) == 0
    error_message = "without existing_data_volume_id the module creates its disk and reads no existing disk"
  }
}

run "recover" {
  command = plan
  variables { existing_data_volume_id = "projects/ah-project/zones/europe-west1-b/disks/agent-harbor-hub-data" }
  override_data {
    target = data.google_compute_disk.existing
    values = { users = [] }
  }
  assert {
    condition     = length(google_compute_disk.data) == 0 && google_compute_instance.hub.attached_disk[0].source == "projects/ah-project/zones/europe-west1-b/disks/agent-harbor-hub-data"
    error_message = "with existing_data_volume_id the named disk is attached and no disk is created"
  }
}

# A disk of another zone is refused before the instance.
run "wrong_zone" {
  command = plan
  variables { existing_data_volume_id = "projects/ah-project/zones/europe-west1-c/disks/agent-harbor-hub-data" }
  override_data {
    target = data.google_compute_disk.existing
    values = { users = [] }
  }
  expect_failures = [google_compute_instance.hub]
}

# A disk of another project is refused before the instance.
run "wrong_project" {
  command = plan
  variables { existing_data_volume_id = "projects/other-project/zones/europe-west1-b/disks/agent-harbor-hub-data" }
  override_data {
    target = data.google_compute_disk.existing
    values = { users = [] }
  }
  expect_failures = [google_compute_instance.hub]
}

# A disk an instance still uses is refused before the instance.
run "attached" {
  command = plan
  variables { existing_data_volume_id = "projects/ah-project/zones/europe-west1-b/disks/agent-harbor-hub-data" }
  override_data {
    target = data.google_compute_disk.existing
    values = { users = ["projects/ah-project/zones/europe-west1-b/instances/agent-harbor-hub"] }
  }
  expect_failures = [google_compute_instance.hub]
}
