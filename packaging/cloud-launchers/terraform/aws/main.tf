# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

# Agent Harbor OSS fleet hub on AWS (specs/One-Click-Cloud-Launchers.md,
# "Provider-Specific 1-Click Launchers", section 1).

data "aws_ssm_parameter" "image" {
  name = var.image_ssm_parameter
}

resource "aws_kms_key" "data" {
  description         = "Agent Harbor hub data volume"
  enable_key_rotation = true
  lifecycle {
    prevent_destroy = true
  }
}

resource "aws_security_group" "hub" {
  name        = var.name
  description = "Agent Harbor hub"
  vpc_id      = var.vpc_id

  ingress {
    description = "SSH"
    protocol    = "tcp"
    from_port   = 22
    to_port     = 22
    cidr_blocks = [var.ssh_cidr]
  }
  ingress {
    description = "ACME HTTP-01 and redirect to HTTPS"
    protocol    = "tcp"
    from_port   = 80
    to_port     = 80
    cidr_blocks = ["0.0.0.0/0"]
  }
  ingress {
    description = "HTTPS REST and WebUI"
    protocol    = "tcp"
    from_port   = 443
    to_port     = 443
    cidr_blocks = ["0.0.0.0/0"]
  }
  ingress {
    description = "QUIC fleet gateway"
    protocol    = "udp"
    from_port   = 9443
    to_port     = 9443
    cidr_blocks = ["0.0.0.0/0"]
  }
  egress {
    protocol    = "-1"
    from_port   = 0
    to_port     = 0
    cidr_blocks = ["0.0.0.0/0"]
  }
}

resource "aws_eip" "hub" {
  domain = "vpc"
}

locals {
  tls_sans = join(",", concat([aws_eip.hub.public_ip], var.tls_extra_sans))
}

resource "aws_instance" "hub" {
  ami                    = nonsensitive(data.aws_ssm_parameter.image.value)
  instance_type          = var.instance_type
  subnet_id              = var.subnet_id
  vpc_security_group_ids = [aws_security_group.hub.id]

  metadata_options {
    http_endpoint               = "enabled"
    http_tokens                 = "required"
    http_put_response_hop_limit = 1
  }

  root_block_device {
    volume_type = "gp3"
    volume_size = 30
    encrypted   = true
  }

  # The first-boot BootstrapPayload (Cloud-VM-Bootstrap-Wire.md). Kept in step
  # with render_launcher_cloud_config() in crates/ah-cloud-bootstrap; the
  # validation test compares the two.
  user_data = templatefile("${path.module}/user-data.yaml.tftpl", {
    vm_id                   = var.name
    ssh_public_key          = var.ssh_public_key
    ssh_cidr                = var.ssh_cidr
    tls_sans                = local.tls_sans
    tls_mode                = var.tls_mode
    public_domain           = var.public_domain
    acme_email              = var.acme_email
    custom_certificate_file = var.custom_certificate_file
    custom_key_file         = var.custom_key_file
    database_backend        = var.database_backend
  })
  user_data_replace_on_change = true

  lifecycle {
    precondition {
      condition     = var.public_domain == "" || var.acme_email != "" || contains(["custom", "internal-ca"], var.tls_mode)
      error_message = "public_domain needs acme_email (NixOS's ACME module refuses to register without one)."
    }
    precondition {
      condition     = (var.custom_certificate_file == "") == (var.custom_key_file == "")
      error_message = "custom_certificate_file and custom_key_file are given together or not at all."
    }
  }

  tags = { Name = var.name }
}

resource "aws_eip_association" "hub" {
  allocation_id = aws_eip.hub.id
  instance_id   = aws_instance.hub.id
}

# The state of the hub. It outlives the instance and the Terraform state:
# prevent_destroy makes `terraform destroy` refuse, and detaching is the
# operator's decision.
resource "aws_ebs_volume" "data" {
  availability_zone = aws_instance.hub.availability_zone
  size              = var.data_volume_size_gib
  type              = "gp3"
  encrypted         = true
  kms_key_id        = aws_kms_key.data.arn
  tags              = { Name = "${var.name}-ah-data" }

  lifecycle {
    prevent_destroy = true
  }
}

resource "aws_volume_attachment" "data" {
  device_name = "/dev/sdf"
  volume_id   = aws_ebs_volume.data.id
  instance_id = aws_instance.hub.id
}
