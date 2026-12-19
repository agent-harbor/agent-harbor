# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

output "external_ip" {
  description = "Public address of the hub. Point public_domain's DNS record here."
  value       = google_compute_address.hub.address
}

output "hub_url" {
  description = "URL to log in at: the name the hub's certificate covers, public_domain when set, the address otherwise."
  value       = var.public_domain != "" ? "https://${var.public_domain}" : "https://${google_compute_address.hub.address}"
}

output "data_disk" {
  value = google_compute_disk.data.id
}
