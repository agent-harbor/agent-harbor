# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

data "aws_caller_identity" "current" {}
data "aws_partition" "current" {}
data "aws_region" "current" {}

locals {
  account_id  = data.aws_caller_identity.current.account_id
  partition   = data.aws_partition.current.partition
  home_region = data.aws_region.current.region

  # Every ARN a policy names is built from names, not read from the created
  # resource, so the rendered policies are known at plan time: the policy
  # checks (tests/test_module_policies.py) evaluate them from the plan, and a
  # reviewer reads them in the plan output.
  iam_prefix = "arn:${local.partition}:iam::${local.account_id}:"

  names = {
    provisioner            = "${var.name_prefix}-provisioner"
    boundary               = "${var.name_prefix}-provisioner-boundary"
    deny_create            = "${var.name_prefix}-provisioner-deny-create"
    user                   = "${var.name_prefix}-provisioner-key"
    user_boundary          = "${var.name_prefix}-provisioner-key-boundary"
    reaper                 = "${var.name_prefix}-reaper"
    reaper_boundary        = "${var.name_prefix}-reaper-boundary"
    budget                 = "${var.name_prefix}-sessions"
    budget_action          = "${var.name_prefix}-budget-action"
    budget_action_boundary = "${var.name_prefix}-budget-action-boundary"
    guest                  = "${var.name_prefix}-guest"
    guest_boundary         = "${var.name_prefix}-guest-boundary"
    alarms                 = "${var.name_prefix}-alarms"
    roles_anywhere         = "${var.name_prefix}-provisioner"
    metric_namespace       = "AgentHarbor/Reaper/${var.name_prefix}"
  }

  arns = {
    provisioner_role   = "${local.iam_prefix}role${var.iam_path}${local.names.provisioner}"
    reaper_role        = "${local.iam_prefix}role${var.iam_path}${local.names.reaper}"
    budget_action_role = "${local.iam_prefix}role${var.iam_path}${local.names.budget_action}"
    guest_role         = "${local.iam_prefix}role${var.iam_path}${local.names.guest}"
    user               = "${local.iam_prefix}user${var.iam_path}${local.names.user}"
    module_boundary    = "${local.iam_prefix}policy${var.iam_path}${local.names.boundary}"
    deny_create        = "${local.iam_prefix}policy${var.iam_path}${local.names.deny_create}"
    user_boundary      = "${local.iam_prefix}policy${var.iam_path}${local.names.user_boundary}"
    guest_boundary     = "${local.iam_prefix}policy${var.iam_path}${local.names.guest_boundary}"
    reaper_function    = "arn:${local.partition}:lambda:${local.home_region}:${local.account_id}:function:${local.names.reaper}"
    reaper_rule        = "arn:${local.partition}:events:${local.home_region}:${local.account_id}:rule/${local.names.reaper}"
    reaper_log_group   = "arn:${local.partition}:logs:${local.home_region}:${local.account_id}:log-group:/aws/lambda/${local.names.reaper}"
    alarm_topic        = "arn:${local.partition}:sns:${local.home_region}:${local.account_id}:${local.names.alarms}"
    budget             = "arn:${local.partition}:budgets::${local.account_id}:budget/${local.names.budget}"
    alarms             = "arn:${local.partition}:cloudwatch:${local.home_region}:${local.account_id}:alarm:${var.name_prefix}-*"
  }

  create_boundary      = var.boundary.arn == null
  provisioner_boundary = local.create_boundary ? local.arns.module_boundary : var.boundary.arn

  # The contract's tag keys (AWC-AREQ4).
  prefix = var.tags.prefix
  tag_keys = {
    managed  = "${local.prefix}managed"
    run      = "${local.prefix}run"
    session  = "${local.prefix}session"
    deadline = "${local.prefix}deadline"
    owner    = "${local.prefix}owner"
    network  = "${local.prefix}network"
  }
  required_tag_keys = [local.tag_keys.run, local.tag_keys.session, local.tag_keys.deadline, local.tag_keys.owner]

  # The deadline tag's form: UTC RFC 3339 to the second, "2026-11-25T12:00:00Z"
  # (specs/Cloud-VM-AWS-Account-Contract.md, "Reference module decisions").
  deadline_pattern = "????-??-??T??:??:??Z"

  ami_owners = length(var.ami_owners) > 0 ? var.ami_owners : [local.account_id, "099720109477"]

  # ec2 ARNs in the allowed regions, by resource type.
  ec2_arn = { for t in [
    "instance", "volume", "network-interface", "snapshot", "image", "security-group", "security-group-rule",
    "key-pair", "elastic-ip", "subnet", "vpc", "launch-template", "placement-group",
    ] : t => [for r in var.regions : (
      contains(["image", "snapshot"], t)
      ? "arn:${local.partition}:ec2:${r}::${t}/*"
      : "arn:${local.partition}:ec2:${r}:${local.account_id}:${t}/*"
  )] }

  # The create actions and the resource types they create (tag-on-create).
  create_actions = [
    "ec2:RunInstances", "ec2:CreateVolume", "ec2:CreateSnapshot", "ec2:CreateImage", "ec2:CreateSecurityGroup",
    "ec2:CreateKeyPair", "ec2:ImportKeyPair", "ec2:AllocateAddress", "ec2:CreateNetworkInterface",
  ]

  # What the provisioner may change or delete, only on <prefix>managed=true.
  # Deliberately absent: ModifyInstanceAttribute and ModifyVolume, which
  # could change an instance's type or a volume's size past the allowlists.
  managed_mutations = [
    "ec2:TerminateInstances", "ec2:StopInstances", "ec2:StartInstances", "ec2:RebootInstances",
    "ec2:AttachVolume", "ec2:DetachVolume", "ec2:DeleteVolume",
    "ec2:DeleteSnapshot", "ec2:DeregisterImage", "ec2:DeleteSecurityGroup",
    "ec2:AuthorizeSecurityGroupIngress", "ec2:AuthorizeSecurityGroupEgress",
    "ec2:RevokeSecurityGroupIngress", "ec2:RevokeSecurityGroupEgress", "ec2:DeleteKeyPair",
    "ec2:AssociateAddress", "ec2:DisassociateAddress", "ec2:ReleaseAddress",
    "ec2:AttachNetworkInterface", "ec2:DetachNetworkInterface", "ec2:DeleteNetworkInterface",
  ]

  # Everything the reaper deletes (decisions.DELETE_ORDER in the reaper).
  reaper_deletes = [
    "ec2:TerminateInstances", "ec2:DisassociateAddress", "ec2:ReleaseAddress", "ec2:DeregisterImage",
    "ec2:DeleteSnapshot", "ec2:DeleteVolume", "ec2:DeleteNetworkInterface", "ec2:DeleteSecurityGroup",
    "ec2:DeleteKeyPair",
  ]

  sources            = toset(var.credential.sources)
  create_user        = contains(var.credential.sources, "vault-static-key")
  create_ra          = contains(var.credential.sources, "roles-anywhere")
  trust_principals   = contains(var.credential.sources, "profile") || contains(var.credential.sources, "ambient")
  trust_web_identity = contains(var.credential.sources, "web-identity")

  module_tags = merge(var.resource_tags, { "agent-harbor:module" = "aws-session-provisioning" })
}
