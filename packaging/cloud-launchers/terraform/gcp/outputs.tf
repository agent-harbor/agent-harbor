# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

output "external_ip" {
  description = "Public address of the hub. Point public_domain's DNS record here."
  value       = google_compute_address.hub.address
}

output "hub_url" {
  value = "https://${google_compute_address.hub.address}"
}

output "data_disk" {
  description = "The hub's data disk: the one created here, or existing_data_volume_id."
  value       = local.data_disk_id
}
