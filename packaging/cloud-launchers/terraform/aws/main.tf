# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

# Agent Harbor OSS fleet hub on AWS (specs/One-Click-Cloud-Launchers.md,
# "Provider-Specific 1-Click Launchers", section 1).

data "aws_ssm_parameter" "image" {
  name = var.image_ssm_parameter
}

# Recovery onto a retained volume (specs/One-Click-Cloud-Launchers.md,
# "Recovering a hub onto a retained data volume"): with existing_data_volume_id
# set the module creates neither the volume nor its key, attaches the named
# volume, and reads it when it plans, so that the instance's preconditions can
# refuse, before anything is created, a volume outside subnet_id's
# availability zone and a volume that is not detached. A volume in another
# region is not found by the lookup, which fails the plan.
# local.create_data_volume is defined in the locals block before the instance.

data "aws_ebs_volume" "existing" {
  count = local.create_data_volume ? 0 : 1
  filter {
    name   = "volume-id"
    values = [var.existing_data_volume_id]
  }
}

# The named volume again, matched only while it is detached: EC2's `status`
# filter of DescribeVolumes is `available` for a volume attached to no
# instance and `in-use` while it is attached
# (https://docs.aws.amazon.com/AWSEC2/latest/APIReference/API_DescribeVolumes.html).
# The plural data source answers an empty list instead of failing, so the
# precondition below can name the reason.
data "aws_ebs_volumes" "existing_detached" {
  count = local.create_data_volume ? 0 : 1
  filter {
    name   = "volume-id"
    values = [var.existing_data_volume_id]
  }
  filter {
    name   = "status"
    values = ["available"]
  }
}

# The subnet's zone is the instance's. It is read when the module plans, so the
# data volume's availability_zone is known before the instance exists: an
# unknown value there would make a plan that adopts an imported volume replace
# it (availability_zone forces a new volume), which prevent_destroy refuses.
data "aws_subnet" "hub" {
  id = var.subnet_id
}

# Adding count moved the key and the volume to index 0. These blocks record the
# move, so a state written before the input existed keeps both (prevent_destroy
# would otherwise refuse the plan that replaces them).
moved {
  from = aws_kms_key.data
  to   = aws_kms_key.data[0]
}

moved {
  from = aws_ebs_volume.data
  to   = aws_ebs_volume.data[0]
}

resource "aws_kms_key" "data" {
  count               = local.create_data_volume ? 1 : 0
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
  # Whether this module creates the data volume (no existing_data_volume_id).
  create_data_volume = var.existing_data_volume_id == ""
  tls_sans           = join(",", concat([aws_eip.hub.public_ip], var.tls_extra_sans))
  # The volume the instance gets: the one created here, or the named one.
  data_volume_id = local.create_data_volume ? aws_ebs_volume.data[0].id : var.existing_data_volume_id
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
    precondition {
      condition     = local.create_data_volume ? true : data.aws_ebs_volume.existing[0].availability_zone == data.aws_subnet.hub.availability_zone
      error_message = "existing_data_volume_id is not in subnet_id's availability zone: choose a subnet in the volume's zone."
    }
    precondition {
      condition     = local.create_data_volume ? true : length(data.aws_ebs_volumes.existing_detached[0].ids) == 1
      error_message = "existing_data_volume_id is attached to an instance (its state is not available): stop or terminate the former instance and detach the volume first; the module never force-detaches."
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
  count             = local.create_data_volume ? 1 : 0
  availability_zone = data.aws_subnet.hub.availability_zone
  size              = var.data_volume_size_gib
  type              = "gp3"
  encrypted         = true
  kms_key_id        = aws_kms_key.data[0].arn
  tags              = { Name = "${var.name}-ah-data" }

  lifecycle {
    prevent_destroy = true
  }
}

# force_detach stays false: a volume still attached to the former instance
# fails this attachment with EC2's error instead of being taken from it.
resource "aws_volume_attachment" "data" {
  device_name = "/dev/sdf"
  volume_id   = local.data_volume_id
  instance_id = aws_instance.hub.id
}
