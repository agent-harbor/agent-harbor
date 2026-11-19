# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

output "public_ip" {
  description = "Public address of the hub. Point public_domain's DNS record here."
  value       = azurerm_public_ip.hub.ip_address
}

output "hub_url" {
  value = "https://${azurerm_public_ip.hub.ip_address}"
}

output "fqdn" {
  value = azurerm_public_ip.hub.fqdn
}

output "data_disk" {
  value = azurerm_managed_disk.data.id
}
