# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# Every output is safe to print (AWC-AREQ9): ARNs, names, tag keys and
# parameters. None is sensitive, and tests/test_module_plans.py fails if one
# ever holds a key or certificate field.

output "provisioner_role_arn" {
  description = "The role ah assumes (the contract's provisioner)."
  value       = aws_iam_role.provisioner.arn
}

output "provisioner_boundary_arn" {
  description = "The permission boundary capping the provisioner."
  value       = local.provisioner_boundary
}

output "deny_create_policy_arn" {
  description = "The policy the budget action attaches at the cap."
  value       = aws_iam_policy.deny_create.arn
}

output "provisioner_user_name" {
  description = "The IAM user (AssumeRole, and rotation of its own key) whose access key scripts/mint-credential.sh mints into the vault (null unless credential.sources has vault-static-key)."
  value       = local.create_user ? aws_iam_user.provisioner[0].name : null
}

output "roles_anywhere" {
  description = "The Roles Anywhere trust anchor and profile ARNs (null unless credential.sources has roles-anywhere)."
  value = local.create_ra ? {
    trust_anchor_arn = aws_rolesanywhere_trust_anchor.provisioner[0].arn
    profile_arn      = aws_rolesanywhere_profile.provisioner[0].arn
    subject_cn       = var.credential.roles_anywhere.subject_common_name
  } : null
}

output "guest_instance_profile" {
  description = "The guest instance profile name (null unless guest.enabled)."
  value       = var.guest.enabled ? aws_iam_instance_profile.guest[0].name : null
}

output "reaper" {
  description = "The reaper's function, schedule and log group."
  value = {
    function_name = aws_lambda_function.reaper.function_name
    rule_name     = aws_cloudwatch_event_rule.reaper.name
    log_group     = aws_cloudwatch_log_group.reaper.name
    period        = var.reaper.period_minutes
    grace         = var.reaper.grace_minutes
  }
}

output "budget_name" {
  description = "The monthly budget's name."
  value       = aws_budgets_budget.sessions.name
}

output "alarm_topic_arn" {
  description = "The SNS topic alarms and budget notifications go to."
  value       = aws_sns_topic.alarms.arn
}

output "tag_keys" {
  description = "The contract's tag keys with this module's prefix."
  value       = local.tag_keys
}

output "network" {
  description = "The session network ah launches into."
  value = {
    mode               = var.network.mode
    vpc_id             = local.network_vpc_id
    subnet_ids         = local.network_subnet_ids
    security_group_ids = var.network.security_group_ids
    ingress_cidrs      = var.network.ingress_cidrs
  }
}

output "bound_minutes" {
  description = "The bound of AWC-AREQ5 beyond a resource's deadline: reaper period plus grace (minutes)."
  value       = var.reaper.period_minutes + var.reaper.grace_minutes
}

output "ah_config" {
  description = "The contract parameters as ah reads them (the doctor checks the account against these)."
  value = {
    account_id     = local.account_id
    regions        = var.regions
    network        = { mode = var.network.mode, ingress = var.network.ingress_cidrs }
    instance_types = var.instance_types
    limits = {
      instances            = var.limits.instances
      vcpus                = var.limits.vcpus
      max_deadline_minutes = var.limits.max_deadline_minutes
      volume_gib           = var.limits.volume_gib
    }
    ami_owners = local.ami_owners
    tags       = { prefix = local.prefix, extra = var.tags.extra }
    credential = {
      sources              = var.credential.sources
      session_seconds      = var.credential.session_seconds
      provisioner_role_arn = aws_iam_role.provisioner.arn
      user_name            = local.create_user ? local.names.user : null
    }
    reaper   = { period_minutes = var.reaper.period_minutes, grace_minutes = var.reaper.grace_minutes, function_name = local.names.reaper }
    budget   = { name = local.names.budget, cap = var.budget.cap, currency = var.budget.currency }
    boundary = { arn = local.provisioner_boundary }
    doctor   = { max_age_days = var.doctor_max_age_days }
  }
}
