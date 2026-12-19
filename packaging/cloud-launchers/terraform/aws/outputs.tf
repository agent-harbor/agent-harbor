# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

output "elastic_ip" {
  description = "Public address of the hub. Point public_domain's DNS record here."
  value       = aws_eip.hub.public_ip
}

output "hub_url" {
  description = "URL to log in at: the name the hub's certificate covers, public_domain when set, the address otherwise."
  value       = var.public_domain != "" ? "https://${var.public_domain}" : "https://${aws_eip.hub.public_ip}"
}

output "data_volume_id" {
  value = aws_ebs_volume.data.id
}
