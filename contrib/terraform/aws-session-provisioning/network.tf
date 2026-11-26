# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# The session network (contract parameter `network.mode`), in the provider's
# region. ah creates the per-run security group itself (AWC-AREQ5 L1); the
# module only decides which VPC and subnets sessions may use, and the
# provisioner's policy (policies.tf) admits exactly those.

# default-vpc: the account's default VPC and its subnets.
data "aws_vpc" "default" {
  count   = var.network.mode == "default-vpc" ? 1 : 0
  default = true
}

data "aws_subnets" "default" {
  count = var.network.mode == "default-vpc" ? 1 : 0
  filter {
    name   = "vpc-id"
    values = [data.aws_vpc.default[0].id]
  }
  filter {
    name   = "default-for-az"
    values = ["true"]
  }
}

# managed: a dedicated VPC with public subnets (sessions need outbound access
# for the bootstrap wire). The VPC and subnets carry <prefix>network, which
# the provisioner's policy matches; they never carry <prefix>managed, so
# neither the reaper nor a teardown can delete them.
data "aws_availability_zones" "managed" {
  count = var.network.mode == "managed" ? 1 : 0
  state = "available"
}

resource "aws_vpc" "managed" {
  count                = var.network.mode == "managed" ? 1 : 0
  cidr_block           = var.network.cidr_block
  enable_dns_support   = true
  enable_dns_hostnames = true
  tags                 = merge(local.module_tags, { Name = "${var.name_prefix}-sessions", (local.tag_keys.network) = var.name_prefix })
}

resource "aws_internet_gateway" "managed" {
  count  = var.network.mode == "managed" ? 1 : 0
  vpc_id = aws_vpc.managed[0].id
  tags   = merge(local.module_tags, { Name = "${var.name_prefix}-sessions" })
}

resource "aws_subnet" "managed" {
  count                   = var.network.mode == "managed" ? var.network.subnet_count : 0
  vpc_id                  = aws_vpc.managed[0].id
  availability_zone       = data.aws_availability_zones.managed[0].names[count.index % length(data.aws_availability_zones.managed[0].names)]
  cidr_block              = cidrsubnet(var.network.cidr_block, 4, count.index)
  map_public_ip_on_launch = true
  tags                    = merge(local.module_tags, { Name = "${var.name_prefix}-sessions-${count.index}", (local.tag_keys.network) = var.name_prefix })
}

resource "aws_route_table" "managed" {
  count  = var.network.mode == "managed" ? 1 : 0
  vpc_id = aws_vpc.managed[0].id
  route {
    cidr_block = "0.0.0.0/0"
    gateway_id = aws_internet_gateway.managed[0].id
  }
  tags = merge(local.module_tags, { Name = "${var.name_prefix}-sessions" })
}

resource "aws_route_table_association" "managed" {
  count          = var.network.mode == "managed" ? var.network.subnet_count : 0
  subnet_id      = aws_subnet.managed[count.index].id
  route_table_id = aws_route_table.managed[0].id
}

locals {
  network_vpc_id = (
    var.network.mode == "default-vpc" ? data.aws_vpc.default[0].id :
    var.network.mode == "given" ? var.network.vpc_id :
    aws_vpc.managed[0].id
  )
  network_subnet_ids = (
    var.network.mode == "default-vpc" ? data.aws_subnets.default[0].ids :
    var.network.mode == "given" ? var.network.subnet_ids :
    aws_subnet.managed[*].id
  )

  # What the provisioner may launch into, for the policies. Built from values
  # known at plan time: the given ids, or a tag match for the managed VPC,
  # whose ids are only known after apply.
  #   default-vpc: any subnet and VPC in an allowed region (the account's own
  #                network is the session network);
  #   given:       exactly the given subnets and VPC;
  #   managed:     subnets and VPCs tagged <prefix>network=<name_prefix>.
  network_subnet_arns = (
    var.network.mode == "given"
    ? [for s in var.network.subnet_ids : "arn:${local.partition}:ec2:${local.home_region}:${local.account_id}:subnet/${s}"]
    : local.ec2_arn["subnet"]
  )
  network_vpc_arns = (
    var.network.mode == "given"
    ? ["arn:${local.partition}:ec2:${local.home_region}:${local.account_id}:vpc/${var.network.vpc_id}"]
    : local.ec2_arn["vpc"]
  )
  network_requires_tag = var.network.mode == "managed"
  given_security_group_arns = [
    for g in var.network.security_group_ids : "arn:${local.partition}:ec2:${local.home_region}:${local.account_id}:security-group/${g}"
  ]
}
