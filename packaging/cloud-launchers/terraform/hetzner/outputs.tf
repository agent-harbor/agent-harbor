# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

output "public_ip" {
  description = "Public IPv4 address of the hub. Point public_domain's DNS record here."
  value       = hcloud_primary_ip.hub.ip_address
}

output "hub_url" {
  value = "https://${hcloud_primary_ip.hub.ip_address}"
}

output "data_volume" {
  description = "The hub's data volume: the one created here, or existing_data_volume_id."
  value       = local.create_data_volume ? hcloud_volume.data[0].id : var.existing_data_volume_id
}
