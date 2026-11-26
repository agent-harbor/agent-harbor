# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# The budget guard (AWC-AREQ5 L4): a monthly budget at budget.cap, an alert at
# budget.alert_percent, and at budget.action_percent an automatic action that
# attaches the deny-create policy (policies.tf) to the provisioner.
# https://docs.aws.amazon.com/cost-management/latest/userguide/budgets-controls.html

resource "aws_budgets_budget" "sessions" {
  name         = local.names.budget
  account_id   = local.account_id
  budget_type  = "COST"
  limit_amount = tostring(var.budget.cap)
  limit_unit   = var.budget.currency
  time_unit    = "MONTHLY"

  dynamic "cost_filter" {
    # Cost allocation tags appear in billing with the "user:" prefix and
    # filter as key$value.
    for_each = var.budget.scope == "managed" ? [1] : []
    content {
      name   = "TagKeyValue"
      values = ["user:${local.tag_keys.managed}$true"]
    }
  }

  notification {
    comparison_operator        = "GREATER_THAN"
    threshold                  = var.budget.alert_percent
    threshold_type             = "PERCENTAGE"
    notification_type          = "ACTUAL"
    subscriber_email_addresses = var.budget.alert_emails
    subscriber_sns_topic_arns  = [aws_sns_topic.alarms.arn]
  }

  notification {
    comparison_operator        = "GREATER_THAN"
    threshold                  = var.budget.action_percent
    threshold_type             = "PERCENTAGE"
    notification_type          = "ACTUAL"
    subscriber_email_addresses = var.budget.alert_emails
    subscriber_sns_topic_arns  = [aws_sns_topic.alarms.arn]
  }

  tags       = local.module_tags
  depends_on = [aws_sns_topic_policy.alarms]
}

# Capped at its own policy, like the reaper role (reaper.tf).
resource "aws_iam_policy" "budget_action_boundary" {
  name        = local.names.budget_action_boundary
  path        = var.iam_path
  description = "Agent Harbor: caps the budget-action role at its own policy (AWC-AREQ3)."
  policy      = data.aws_iam_policy_document.budget_action.minified_json
  tags        = local.module_tags
}

resource "aws_iam_role" "budget_action" {
  name                 = local.names.budget_action
  path                 = var.iam_path
  description          = "Agent Harbor: lets the budget attach the deny-create policy to the provisioner (AWC-AREQ3)."
  assume_role_policy   = data.aws_iam_policy_document.budget_action_trust.minified_json
  permissions_boundary = aws_iam_policy.budget_action_boundary.arn
  tags                 = local.module_tags
}

resource "aws_iam_role_policy" "budget_action" {
  name   = "attach-deny-create"
  role   = aws_iam_role.budget_action.name
  policy = data.aws_iam_policy_document.budget_action.minified_json
}

resource "aws_budgets_budget_action" "deny_create" {
  budget_name        = aws_budgets_budget.sessions.name
  account_id         = local.account_id
  action_type        = "APPLY_IAM_POLICY"
  approval_model     = "AUTOMATIC"
  notification_type  = "ACTUAL"
  execution_role_arn = aws_iam_role.budget_action.arn

  action_threshold {
    action_threshold_type  = "PERCENTAGE"
    action_threshold_value = var.budget.action_percent
  }

  definition {
    iam_action_definition {
      policy_arn = aws_iam_policy.deny_create.arn
      roles      = [aws_iam_role.provisioner.name]
    }
  }

  subscriber {
    address           = aws_sns_topic.alarms.arn
    subscription_type = "SNS"
  }

  tags       = local.module_tags
  depends_on = [aws_iam_role_policy.budget_action]
}
