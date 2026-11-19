# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

output "public_ip" {
  description = "Reserved IPv4 address of the hub. Point public_domain's DNS record here."
  value       = digitalocean_reserved_ip.hub.ip_address
}

output "hub_url" {
  value = "https://${digitalocean_reserved_ip.hub.ip_address}"
}

output "data_volume" {
  value = digitalocean_volume.data.id
}
