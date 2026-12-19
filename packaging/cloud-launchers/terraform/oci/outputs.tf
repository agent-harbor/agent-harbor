# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

output "public_ip" {
  description = "Public address of the hub (assigned by OCI at launch). Point public_domain's DNS record here."
  value       = oci_core_instance.hub.public_ip
}

output "hub_url" {
  description = "URL to log in at: the name the hub's certificate covers, public_domain when set, the address otherwise."
  value       = var.public_domain != "" ? "https://${var.public_domain}" : "https://${oci_core_instance.hub.public_ip}"
}

output "data_volume" {
  value = oci_core_volume.data.id
}
