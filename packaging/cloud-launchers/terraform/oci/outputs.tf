# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

output "public_ip" {
  description = "Public address of the hub (assigned by OCI at launch). Point public_domain's DNS record here."
  value       = oci_core_instance.hub.public_ip
}

output "hub_url" {
  value = "https://${oci_core_instance.hub.public_ip}"
}

output "data_volume" {
  description = "The hub's data volume: the one created here, or existing_data_volume_id."
  value       = local.create_data_volume ? oci_core_volume.data[0].id : var.existing_data_volume_id
}
