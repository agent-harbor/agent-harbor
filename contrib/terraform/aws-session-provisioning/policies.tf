# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# The reference policies of the roles of AWC-AREQ3, written by capability.
#
# * The provisioner's identity policy grants what ah needs, each create
#   conditioned on the contract's tags in the request (AWC-AREQ4) and each
#   change on <prefix>managed=true on the resource.
# * The provisioner's permission boundary caps it independently: it allows
#   only the actions the identity policy grants and denies, whatever other
#   policy is attached later, every region and instance type outside the
#   allowlists, larger volumes, images from other owners, untagged creates,
#   changes to resources that are not managed and changes to the contract's
#   own tags after creation.
# * The deny-create policy is what the budget action attaches (L4).
#
# Condition keys and how EC2 evaluates them:
#   https://docs.aws.amazon.com/service-authorization/latest/reference/list_amazonec2.html
#   https://docs.aws.amazon.com/AWSEC2/latest/UserGuide/supported-iam-actions-tagging.html
# Policy evaluation (identity policies, boundaries, explicit deny):
#   https://docs.aws.amazon.com/IAM/latest/UserGuide/reference_policies_evaluation-logic.html
#
# A cross product of actions and resources in one statement is used only
# where every pair that EC2 can actually authorize is meant: a RunInstances
# request is authorized once per resource it touches, the instance, its
# volumes and interfaces (created), and the image, snapshots, subnet,
# security groups and key pair it uses (existing).

locals {
  ec2_any = {
    for t in ["instance", "volume", "network-interface", "elastic-ip", "key-pair", "security-group", "snapshot", "image"] :
    t => "arn:${local.partition}:ec2:*:*:${t}/*"
  }

  # The two families of create requests, by the resource types they create.
  create_family = {
    launch = {
      actions   = ["ec2:RunInstances", "ec2:CreateVolume", "ec2:CreateNetworkInterface", "ec2:AllocateAddress"]
      resources = [local.ec2_any["instance"], local.ec2_any["volume"], local.ec2_any["network-interface"], local.ec2_any["elastic-ip"]]
    }
    other = {
      actions   = ["ec2:CreateKeyPair", "ec2:ImportKeyPair", "ec2:CreateSecurityGroup", "ec2:CreateSnapshot", "ec2:CreateImage"]
      resources = [local.ec2_any["key-pair"], local.ec2_any["security-group"], local.ec2_any["snapshot"], local.ec2_any["image"]]
    }
  }

  # Every action the provisioner may ever perform: the boundary's allow list.
  provisioner_actions = distinct(concat(
    ["ec2:Describe*", "ec2:GetConsoleOutput", "ec2:CreateTags", "ec2:DeleteTags"],
    local.create_actions,
    local.managed_mutations,
    local.read_actions,
  ))

  read_actions = [
    "pricing:GetProducts", "pricing:DescribeServices", "pricing:GetAttributeValues",
    "servicequotas:GetServiceQuota", "servicequotas:ListServiceQuotas", "servicequotas:GetAWSDefaultServiceQuota",
    "budgets:ViewBudget", "budgets:DescribeBudgetAction", "budgets:DescribeBudgetActionsForBudget",
    "budgets:DescribeBudgetActionHistories",
  ]
}

# ---------------------------------------------------------------------------
# Provisioner: identity policy
# ---------------------------------------------------------------------------

data "aws_iam_policy_document" "provisioner" {
  statement {
    sid       = "Describe"
    actions   = ["ec2:Describe*", "ec2:GetConsoleOutput"]
    resources = ["*"]
    condition {
      test     = "StringEquals"
      variable = "aws:RequestedRegion"
      values   = var.regions
    }
  }

  statement {
    sid       = "ReadPricingAndQuotas"
    actions   = slice(local.read_actions, 0, 6)
    resources = ["*"]
  }

  statement {
    sid       = "ReadOwnBudget"
    actions   = slice(local.read_actions, 6, length(local.read_actions))
    resources = [local.arns.budget, "${local.arns.budget}/action/*"]
  }

  # Creates: every created resource carries the contract's tags in the
  # request, the deadline in its fixed form.
  dynamic "statement" {
    for_each = {
      CreateTaggedInstance = { actions = ["ec2:RunInstances"], resources = local.ec2_arn["instance"] }
      CreateTaggedVolume   = { actions = ["ec2:RunInstances", "ec2:CreateVolume"], resources = local.ec2_arn["volume"] }
      CreateTaggedInterface = {
        actions = ["ec2:RunInstances", "ec2:CreateNetworkInterface"], resources = local.ec2_arn["network-interface"]
      }
      CreateTaggedSecurityGroup = { actions = ["ec2:CreateSecurityGroup"], resources = local.ec2_arn["security-group"] }
      CreateTaggedOther = {
        actions   = ["ec2:CreateSnapshot", "ec2:CreateImage", "ec2:CreateKeyPair", "ec2:ImportKeyPair", "ec2:AllocateAddress"]
        resources = concat(local.ec2_arn["snapshot"], local.ec2_arn["image"], local.ec2_arn["key-pair"], local.ec2_arn["elastic-ip"])
      }
    }
    content {
      sid       = statement.key
      actions   = statement.value.actions
      resources = statement.value.resources
      condition {
        test     = "StringEquals"
        variable = "aws:RequestTag/${local.tag_keys.managed}"
        values   = ["true"]
      }
      condition {
        test     = "Null"
        variable = "aws:RequestTag/${local.tag_keys.run}"
        values   = ["false"]
      }
      condition {
        test     = "Null"
        variable = "aws:RequestTag/${local.tag_keys.session}"
        values   = ["false"]
      }
      condition {
        test     = "Null"
        variable = "aws:RequestTag/${local.tag_keys.owner}"
        values   = ["false"]
      }
      condition {
        test     = "StringLike"
        variable = "aws:RequestTag/${local.tag_keys.deadline}"
        values   = [local.deadline_pattern]
      }
      dynamic "condition" {
        for_each = statement.key == "CreateTaggedInstance" ? [1] : []
        content {
          test     = "StringEquals"
          variable = "ec2:InstanceType"
          values   = var.instance_types
        }
      }
      dynamic "condition" {
        for_each = statement.key == "CreateTaggedVolume" ? [1] : []
        content {
          test     = "NumericLessThanEquals"
          variable = "ec2:VolumeSize"
          values   = [tostring(var.limits.volume_gib)]
        }
      }
    }
  }

  statement {
    sid       = "LaunchAllowedImages"
    actions   = ["ec2:RunInstances"]
    resources = local.ec2_arn["image"]
    condition {
      test     = "StringEquals"
      variable = "ec2:Owner"
      values   = local.ami_owners
    }
  }

  statement {
    sid       = "LaunchImageSnapshots"
    actions   = ["ec2:RunInstances"]
    resources = local.ec2_arn["snapshot"]
  }

  statement {
    sid       = "UseSessionSubnets"
    actions   = ["ec2:RunInstances", "ec2:CreateNetworkInterface"]
    resources = local.network_subnet_arns
    dynamic "condition" {
      for_each = local.network_requires_tag ? [1] : []
      content {
        test     = "StringEquals"
        variable = "aws:ResourceTag/${local.tag_keys.network}"
        values   = [var.name_prefix]
      }
    }
  }

  statement {
    sid       = "UseSessionVpc"
    actions   = ["ec2:CreateSecurityGroup"]
    resources = local.network_vpc_arns
    dynamic "condition" {
      for_each = local.network_requires_tag ? [1] : []
      content {
        test     = "StringEquals"
        variable = "aws:ResourceTag/${local.tag_keys.network}"
        values   = [var.name_prefix]
      }
    }
  }

  # Existing resources a create uses: only managed ones (the run's own
  # security group and key pair, the volume a snapshot is taken of, the
  # instance an image is made from).
  statement {
    sid     = "UseManaged"
    actions = ["ec2:RunInstances", "ec2:CreateNetworkInterface", "ec2:CreateSnapshot", "ec2:CreateImage"]
    resources = concat(
      local.ec2_arn["security-group"], local.ec2_arn["key-pair"], local.ec2_arn["volume"], local.ec2_arn["instance"]
    )
    condition {
      test     = "StringEquals"
      variable = "aws:ResourceTag/${local.tag_keys.managed}"
      values   = ["true"]
    }
  }

  dynamic "statement" {
    for_each = length(local.given_security_group_arns) > 0 ? [1] : []
    content {
      sid       = "UseGivenSecurityGroups"
      actions   = ["ec2:RunInstances", "ec2:CreateNetworkInterface"]
      resources = local.given_security_group_arns
    }
  }

  # Tags are set in the create call only (TagSpecifications).
  statement {
    sid       = "TagOnCreate"
    actions   = ["ec2:CreateTags"]
    resources = ["*"]
    condition {
      test     = "StringEquals"
      variable = "ec2:CreateAction"
      values   = [for a in local.create_actions : trimprefix(a, "ec2:")]
    }
    condition {
      test     = "StringEquals"
      variable = "aws:RequestedRegion"
      values   = var.regions
    }
  }

  statement {
    sid       = "ChangeManaged"
    actions   = local.managed_mutations
    resources = ["*"]
    condition {
      test     = "StringEquals"
      variable = "aws:ResourceTag/${local.tag_keys.managed}"
      values   = ["true"]
    }
    condition {
      test     = "StringEquals"
      variable = "aws:RequestedRegion"
      values   = var.regions
    }
  }

  # A managed security group's rules (rule ARNs carry no tags of their own).
  statement {
    sid       = "ChangeManagedGroupRules"
    actions   = ["ec2:AuthorizeSecurityGroupIngress", "ec2:AuthorizeSecurityGroupEgress", "ec2:RevokeSecurityGroupIngress", "ec2:RevokeSecurityGroupEgress"]
    resources = local.ec2_arn["security-group-rule"]
  }

  # A team's own tags on managed resources, never the contract's.
  statement {
    sid       = "RetagManagedOwnKeys"
    actions   = ["ec2:CreateTags", "ec2:DeleteTags"]
    resources = ["*"]
    condition {
      test     = "StringEquals"
      variable = "aws:ResourceTag/${local.tag_keys.managed}"
      values   = ["true"]
    }
    condition {
      test     = "ForAllValues:StringNotLike"
      variable = "aws:TagKeys"
      values   = ["${local.prefix}*"]
    }
    condition {
      test     = "Null"
      variable = "aws:TagKeys"
      values   = ["false"]
    }
  }

  # Launching an instance with the guest instance profile needs iam:PassRole
  # of its role: the provisioner's only IAM action, absent without a guest
  # profile (AWC-AREQ3, confirmed by the manager 2026-11-25).
  dynamic "statement" {
    for_each = var.guest.enabled ? [1] : []
    content {
      sid       = "PassGuestRole"
      actions   = ["iam:PassRole"]
      resources = [local.arns.guest_role]
      condition {
        test     = "StringEquals"
        variable = "iam:PassedToService"
        values   = ["ec2.amazonaws.com"]
      }
    }
  }
}

# ---------------------------------------------------------------------------
# Provisioner: permission boundary
# ---------------------------------------------------------------------------

data "aws_iam_policy_document" "boundary" {
  statement {
    sid       = "Cap"
    actions   = local.provisioner_actions
    resources = ["*"]
  }

  # The one IAM action the provisioner has, and only with a guest profile:
  # passing the guest role, to EC2 only, exactly as the identity policy
  # grants it (AWC-AREQ3). The condition is repeated here so that a policy
  # attached later cannot widen the pass to another service.
  # https://docs.aws.amazon.com/IAM/latest/UserGuide/id_roles_use_passrole.html
  dynamic "statement" {
    for_each = var.guest.enabled ? [1] : []
    content {
      sid       = "CapPassGuestRole"
      actions   = ["iam:PassRole"]
      resources = [local.arns.guest_role]
      condition {
        test     = "StringEquals"
        variable = "iam:PassedToService"
        values   = ["ec2.amazonaws.com"]
      }
    }
  }

  statement {
    sid       = "DenyOtherRegions"
    effect    = "Deny"
    actions   = ["ec2:*"]
    resources = ["*"]
    condition {
      test     = "StringNotEquals"
      variable = "aws:RequestedRegion"
      values   = var.regions
    }
  }

  statement {
    sid       = "DenyOtherInstanceTypes"
    effect    = "Deny"
    actions   = ["ec2:RunInstances"]
    resources = [local.ec2_any["instance"]]
    condition {
      test     = "StringNotEquals"
      variable = "ec2:InstanceType"
      values   = var.instance_types
    }
  }

  statement {
    sid       = "DenyLargeVolumes"
    effect    = "Deny"
    actions   = ["ec2:RunInstances", "ec2:CreateVolume"]
    resources = [local.ec2_any["volume"]]
    condition {
      test     = "NumericGreaterThan"
      variable = "ec2:VolumeSize"
      values   = [tostring(var.limits.volume_gib)]
    }
  }

  statement {
    sid       = "DenyOtherImageOwners"
    effect    = "Deny"
    actions   = ["ec2:RunInstances"]
    resources = [local.ec2_any["image"]]
    condition {
      test     = "StringNotEquals"
      variable = "ec2:Owner"
      values   = local.ami_owners
    }
  }

  # Untagged creates: one statement per family and missing tag, because the
  # conditions of one statement are ANDed and each missing tag must deny.
  # The boundary enforces the three tags every cleanup layer depends on
  # (managed, run, deadline); session and owner are required by the identity
  # policy. All five would not fit IAM's 6144-character limit for a managed
  # policy, which tests/test_module_plans.py checks.
  dynamic "statement" {
    for_each = merge([
      for fam, f in local.create_family : {
        for check in [
          { id = "Managed", test = "StringNotEquals", key = local.tag_keys.managed, values = ["true"] },
          { id = "Run", test = "Null", key = local.tag_keys.run, values = ["true"] },
          { id = "Deadline", test = "StringNotLike", key = local.tag_keys.deadline, values = [local.deadline_pattern] },
        ] : "DenyUntagged${title(fam)}${check.id}" => merge(f, check)
      }
    ]...)
    content {
      sid       = statement.key
      effect    = "Deny"
      actions   = statement.value.actions
      resources = statement.value.resources
      condition {
        test     = statement.value.test
        variable = "aws:RequestTag/${statement.value.key}"
        values   = statement.value.values
      }
    }
  }

  statement {
    sid       = "DenyChangingUnmanaged"
    effect    = "Deny"
    actions   = local.managed_mutations
    resources = values(local.ec2_any)
    condition {
      test     = "StringNotEquals"
      variable = "aws:ResourceTag/${local.tag_keys.managed}"
      values   = ["true"]
    }
  }

  statement {
    sid       = "DenyTaggingUnmanaged"
    effect    = "Deny"
    actions   = ["ec2:CreateTags", "ec2:DeleteTags"]
    resources = ["*"]
    condition {
      test     = "StringNotEquals"
      variable = "aws:ResourceTag/${local.tag_keys.managed}"
      values   = ["true"]
    }
    condition {
      test     = "Null"
      variable = "ec2:CreateAction"
      values   = ["true"]
    }
  }

  # The contract's tags (the deadline among them) cannot be set or changed
  # after creation, nor removed.
  statement {
    sid       = "DenyRetaggingContractKeys"
    effect    = "Deny"
    actions   = ["ec2:CreateTags"]
    resources = ["*"]
    condition {
      test     = "ForAnyValue:StringLike"
      variable = "aws:TagKeys"
      values   = ["${local.prefix}*"]
    }
    condition {
      test     = "Null"
      variable = "ec2:CreateAction"
      values   = ["true"]
    }
  }

  statement {
    sid       = "DenyUntaggingContractKeys"
    effect    = "Deny"
    actions   = ["ec2:DeleteTags"]
    resources = ["*"]
    condition {
      test     = "ForAnyValue:StringLike"
      variable = "aws:TagKeys"
      values   = ["${local.prefix}*"]
    }
  }

  # DeleteTags without tag keys deletes every tag.
  statement {
    sid       = "DenyUntaggingEverything"
    effect    = "Deny"
    actions   = ["ec2:DeleteTags"]
    resources = ["*"]
    condition {
      test     = "Null"
      variable = "aws:TagKeys"
      values   = ["true"]
    }
  }
}

# ---------------------------------------------------------------------------
# Budget guard (L4): what the budget action attaches to the provisioner
# ---------------------------------------------------------------------------

data "aws_iam_policy_document" "deny_create" {
  statement {
    sid    = "DenyEverythingThatCosts"
    effect = "Deny"
    actions = concat(local.create_actions, [
      "ec2:StartInstances", "ec2:CreateSnapshots", "ec2:CopyImage", "ec2:CopySnapshot", "ec2:RegisterImage",
      "ec2:ImportImage", "ec2:ImportSnapshot", "ec2:CreateFleet", "ec2:RequestSpotInstances", "ec2:ModifyVolume",
    ])
    resources = ["*"]
  }
}

data "aws_iam_policy_document" "budget_action_trust" {
  statement {
    actions = ["sts:AssumeRole"]
    principals {
      type        = "Service"
      identifiers = ["budgets.amazonaws.com"]
    }
    condition {
      test     = "StringEquals"
      variable = "aws:SourceAccount"
      values   = [local.account_id]
    }
  }
}

data "aws_iam_policy_document" "budget_action" {
  statement {
    sid       = "AttachTheDenyPolicyToTheProvisioner"
    actions   = ["iam:AttachRolePolicy", "iam:DetachRolePolicy"]
    resources = [local.arns.provisioner_role]
    condition {
      test     = "ArnEquals"
      variable = "iam:PolicyARN"
      values   = [local.arns.deny_create]
    }
  }
}

# ---------------------------------------------------------------------------
# Reaper (L3)
# ---------------------------------------------------------------------------

data "aws_iam_policy_document" "lambda_trust" {
  statement {
    actions = ["sts:AssumeRole"]
    principals {
      type        = "Service"
      identifiers = ["lambda.amazonaws.com"]
    }
    condition {
      test     = "StringEquals"
      variable = "aws:SourceAccount"
      values   = [local.account_id]
    }
  }
}

data "aws_iam_policy_document" "reaper" {
  statement {
    sid = "Describe"
    actions = [
      "ec2:DescribeInstances", "ec2:DescribeAddresses", "ec2:DescribeImages", "ec2:DescribeSnapshots",
      "ec2:DescribeVolumes", "ec2:DescribeNetworkInterfaces", "ec2:DescribeSecurityGroups", "ec2:DescribeKeyPairs",
    ]
    resources = ["*"]
    condition {
      test     = "StringEquals"
      variable = "aws:RequestedRegion"
      values   = var.regions
    }
  }

  statement {
    sid       = "DeleteManaged"
    actions   = local.reaper_deletes
    resources = ["*"]
    condition {
      test     = "StringEquals"
      variable = "aws:ResourceTag/${local.tag_keys.managed}"
      values   = ["true"]
    }
    condition {
      test     = "StringEquals"
      variable = "aws:RequestedRegion"
      values   = var.regions
    }
  }

  statement {
    sid       = "OwnLogs"
    actions   = ["logs:CreateLogStream", "logs:PutLogEvents"]
    resources = ["${local.arns.reaper_log_group}:*"]
  }

  statement {
    sid       = "OwnMetrics"
    actions   = ["cloudwatch:PutMetricData"]
    resources = ["*"]
    condition {
      test     = "StringEquals"
      variable = "cloudwatch:namespace"
      values   = [local.names.metric_namespace]
    }
  }
}

# ---------------------------------------------------------------------------
# The key's IAM user (credential source vault-static-key)
# ---------------------------------------------------------------------------
#
# This document is both the user's inline policy and its permission boundary
# (AWC-AREQ2). The user assumes the provisioner and nothing else; `ah`
# narrows each session with a session policy, not with session tags, so the
# user has no sts:TagSession. With credential.allow_key_self_rotation (on by
# default) it may also manage the access keys of its own user, so that `ah`
# can rotate the key with the key; nothing else in IAM, and on no other user
# (confirmed by the manager 2026-11-25).
# https://docs.aws.amazon.com/IAM/latest/UserGuide/reference_policies_examples_aws_my-sec-creds-self-manage-no-mfa.html

data "aws_iam_policy_document" "user" {
  statement {
    sid       = "AssumeTheProvisioner"
    actions   = ["sts:AssumeRole"]
    resources = [local.arns.provisioner_role]
  }

  dynamic "statement" {
    for_each = var.credential.allow_key_self_rotation ? [1] : []
    content {
      sid       = "RotateOwnKey"
      actions   = ["iam:CreateAccessKey", "iam:DeleteAccessKey", "iam:ListAccessKeys", "iam:UpdateAccessKey"]
      resources = [local.arns.user]
    }
  }
}

# ---------------------------------------------------------------------------
# Provisioner trust: one statement per credential source (AWC-AREQ2)
# ---------------------------------------------------------------------------

data "aws_iam_policy_document" "provisioner_trust" {
  dynamic "statement" {
    for_each = local.create_user ? [1] : []
    content {
      sid     = "VaultStaticKey"
      actions = ["sts:AssumeRole"]
      principals {
        type        = "AWS"
        identifiers = [local.arns.user]
      }
    }
  }

  # IAM Roles Anywhere. The trust anchor's ARN is only known after apply, so
  # the condition admits this account's trust anchors in the home region
  # (creating one is an administrator's act) and the certificate subject the
  # module was given; that keeps the rendered trust policy checkable at plan.
  # https://docs.aws.amazon.com/rolesanywhere/latest/userguide/trust-model.html
  dynamic "statement" {
    for_each = local.create_ra ? [1] : []
    content {
      sid     = "RolesAnywhere"
      actions = ["sts:AssumeRole", "sts:TagSession", "sts:SetSourceIdentity"]
      principals {
        type        = "Service"
        identifiers = ["rolesanywhere.amazonaws.com"]
      }
      condition {
        test     = "ArnLike"
        variable = "aws:SourceArn"
        values   = ["arn:${local.partition}:rolesanywhere:${local.home_region}:${local.account_id}:trust-anchor/*"]
      }
      condition {
        test     = "StringEquals"
        variable = "aws:PrincipalTag/x509Subject/CN"
        values   = [var.credential.roles_anywhere.subject_common_name]
      }
    }
  }

  dynamic "statement" {
    for_each = local.trust_principals ? [1] : []
    content {
      sid     = "ProfileOrAmbient"
      actions = ["sts:AssumeRole", "sts:TagSession"]
      principals {
        type        = "AWS"
        identifiers = var.credential.trusted_principal_arns
      }
    }
  }

  dynamic "statement" {
    for_each = local.trust_web_identity ? [1] : []
    content {
      sid     = "WebIdentity"
      actions = ["sts:AssumeRoleWithWebIdentity"]
      principals {
        type        = "Federated"
        identifiers = [var.credential.web_identity.provider_arn]
      }
      condition {
        test     = "StringEquals"
        variable = "${local.oidc_host}:aud"
        values   = var.credential.web_identity.audiences
      }
      condition {
        test     = "StringLike"
        variable = "${local.oidc_host}:sub"
        values   = var.credential.web_identity.subjects
      }
    }
  }
}

locals {
  oidc_host = local.trust_web_identity ? regex("oidc-provider/(.+)$", var.credential.web_identity.provider_arn)[0] : ""
}

# ---------------------------------------------------------------------------
# Guest instance profile (optional)
# ---------------------------------------------------------------------------

data "aws_iam_policy_document" "guest_trust" {
  statement {
    actions = ["sts:AssumeRole"]
    principals {
      type        = "Service"
      identifiers = ["ec2.amazonaws.com"]
    }
  }
}

data "aws_iam_policy_document" "guest_boundary" {
  statement {
    sid       = "Cap"
    actions   = ["*"]
    resources = ["*"]
  }

  statement {
    sid    = "DenyIdentityAndBilling"
    effect = "Deny"
    actions = [
      "iam:*", "sts:AssumeRole", "sts:AssumeRoleWithWebIdentity", "sts:AssumeRoleWithSAML", "organizations:*",
      "account:*", "rolesanywhere:*", "budgets:*", "ce:*", "cur:*", "aws-portal:*", "billing:*", "payments:*",
      "freetier:*",
    ]
    resources = ["*"]
  }

  statement {
    sid     = "DenyTheReaperAndAlarms"
    effect  = "Deny"
    actions = ["lambda:*", "events:*", "logs:*", "sns:*", "cloudwatch:*"]
    resources = [
      local.arns.reaper_function, local.arns.reaper_rule, local.arns.reaper_log_group, "${local.arns.reaper_log_group}:*",
      local.arns.alarm_topic, local.arns.alarms,
    ]
  }
}
