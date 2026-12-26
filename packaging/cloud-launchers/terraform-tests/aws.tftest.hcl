# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# Plans of terraform/aws with a mock provider (`tofu test`, run by
# ../validate-offline.sh): recovery onto a retained data volume
# (specs/One-Click-Cloud-Launchers.md, "Recovering a hub onto a retained data
# volume"; milestone M8). The provider is mocked because a real plan reads the
# SSM parameter, the subnet and the named volume from an AWS account; what is
# tested is the module's own logic (which resources are planned, which volume
# is attached, which preconditions refuse), with the data sources' answers
# given by the runs below.

mock_provider "aws" {
  mock_resource "aws_kms_key" { defaults = { arn = "arn:aws:kms:eu-west-1:111122223333:key/0000" } }
  mock_resource "aws_eip" { defaults = { public_ip = "198.51.100.7" } }
  mock_data "aws_ssm_parameter" { defaults = { value = "ami-0123456789abcdef0" } }
}

variables {
  vpc_id         = "vpc-1"
  subnet_id      = "subnet-1"
  ssh_cidr       = "203.0.113.0/24"
  ssh_public_key = "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIEXAMPLEKEY op@example"
}

# Without the input: the volume and its key are created, in the subnet's zone
# (known when the module plans, so an imported volume is not replaced).
run "fresh" {
  command = plan
  override_data {
    target = data.aws_subnet.hub
    values = { availability_zone = "eu-west-1a" }
  }
  assert {
    condition     = length(aws_ebs_volume.data) == 1 && length(aws_kms_key.data) == 1 && length(data.aws_ebs_volume.existing) == 0 && length(data.aws_ebs_volumes.existing_detached) == 0
    error_message = "without existing_data_volume_id the module creates the volume and its key, and reads no existing volume"
  }
  assert {
    condition     = aws_ebs_volume.data[0].availability_zone == "eu-west-1a"
    error_message = "the created volume is in the subnet's zone"
  }
}

# With the input: no volume, no key, the named volume attached.
run "recover" {
  command = plan
  variables { existing_data_volume_id = "vol-0123456789abcdef0" }
  override_data {
    target = data.aws_ebs_volume.existing
    values = { availability_zone = "eu-west-1a" }
  }
  override_data {
    target = data.aws_ebs_volumes.existing_detached
    values = { ids = ["vol-0123456789abcdef0"] }
  }
  override_data {
    target = data.aws_subnet.hub
    values = { availability_zone = "eu-west-1a" }
  }
  assert {
    condition     = length(aws_ebs_volume.data) == 0 && length(aws_kms_key.data) == 0 && aws_volume_attachment.data.volume_id == "vol-0123456789abcdef0"
    error_message = "with existing_data_volume_id the named volume is attached and nothing is created for it"
  }
}

# A volume outside the subnet's zone is refused before the instance.
run "wrong_zone" {
  command = plan
  variables { existing_data_volume_id = "vol-0123456789abcdef0" }
  override_data {
    target = data.aws_ebs_volume.existing
    values = { availability_zone = "eu-west-1b" }
  }
  override_data {
    target = data.aws_ebs_volumes.existing_detached
    values = { ids = ["vol-0123456789abcdef0"] }
  }
  override_data {
    target = data.aws_subnet.hub
    values = { availability_zone = "eu-west-1a" }
  }
  expect_failures = [aws_instance.hub]
}

# A volume that is not `available` (still attached) is refused before the
# instance.
run "attached" {
  command = plan
  variables { existing_data_volume_id = "vol-0123456789abcdef0" }
  override_data {
    target = data.aws_ebs_volume.existing
    values = { availability_zone = "eu-west-1a" }
  }
  override_data {
    target = data.aws_ebs_volumes.existing_detached
    values = { ids = [] }
  }
  override_data {
    target = data.aws_subnet.hub
    values = { availability_zone = "eu-west-1a" }
  }
  expect_failures = [aws_instance.hub]
}
