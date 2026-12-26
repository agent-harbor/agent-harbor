# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

output "elastic_ip" {
  description = "Public address of the hub. Point public_domain's DNS record here."
  value       = aws_eip.hub.public_ip
}

output "hub_url" {
  value = "https://${aws_eip.hub.public_ip}"
}

output "data_volume_id" {
  description = "The hub's data volume: the one created here, or existing_data_volume_id."
  value       = local.data_volume_id
}
