# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# The reaper (AWC-AREQ5 L3): a Lambda on an EventBridge schedule that deletes
# <prefix>managed resources past their deadline in every allowed region. It
# needs no ah, vault or person. Its code is reaper/ah_reaper (tested in
# reaper/tests).

data "archive_file" "reaper" {
  type        = "zip"
  output_path = "${path.root}/.terraform/agent-harbor/${local.names.reaper}.zip"

  dynamic "source" {
    for_each = fileset("${path.module}/reaper/ah_reaper", "*.py")
    content {
      filename = "ah_reaper/${source.value}"
      content  = file("${path.module}/reaper/ah_reaper/${source.value}")
    }
  }
}

# The reaper role's boundary is its own policy, as for the key's user: a
# policy attached to the role later cannot widen what it does. It also lets
# a team that delegates IAM to a deployment role require a boundary on every
# role that role creates (iam:PermissionsBoundary), which every role of this
# module then meets.
resource "aws_iam_policy" "reaper_boundary" {
  name        = local.names.reaper_boundary
  path        = var.iam_path
  description = "Agent Harbor: caps the reaper role at its own policy (AWC-AREQ3)."
  policy      = data.aws_iam_policy_document.reaper.minified_json
  tags        = local.module_tags
}

resource "aws_iam_role" "reaper" {
  name                 = local.names.reaper
  path                 = var.iam_path
  description          = "Agent Harbor: the reaper deletes expired ah-managed resources (AWC-AREQ5 L3)."
  assume_role_policy   = data.aws_iam_policy_document.lambda_trust.minified_json
  permissions_boundary = aws_iam_policy.reaper_boundary.arn
  tags                 = local.module_tags
}

resource "aws_iam_role_policy" "reaper" {
  name   = "reap"
  role   = aws_iam_role.reaper.name
  policy = data.aws_iam_policy_document.reaper.minified_json
}

resource "aws_cloudwatch_log_group" "reaper" {
  name              = "/aws/lambda/${local.names.reaper}"
  retention_in_days = var.reaper.log_retention_days
  tags              = local.module_tags
}

resource "aws_lambda_function" "reaper" {
  function_name    = local.names.reaper
  description      = "Agent Harbor: deletes ah-managed resources past their deadline (AWC-AREQ5 L3)."
  role             = aws_iam_role.reaper.arn
  runtime          = "python3.13"
  handler          = "ah_reaper.handler.lambda_handler"
  filename         = data.archive_file.reaper.output_path
  source_code_hash = data.archive_file.reaper.output_base64sha256
  # Waiting for terminations is bounded by max_wait_seconds; the rest is
  # describe and delete calls.
  timeout     = var.reaper.max_wait_seconds + 240
  memory_size = 256

  environment {
    variables = {
      AH_REAPER_REGIONS              = join(",", var.regions)
      AH_REAPER_TAG_PREFIX           = local.prefix
      AH_REAPER_GRACE_SECONDS        = tostring(var.reaper.grace_minutes * 60)
      AH_REAPER_MAX_DEADLINE_SECONDS = tostring(var.limits.max_deadline_minutes * 60)
      AH_REAPER_MAX_WAIT_SECONDS     = tostring(var.reaper.max_wait_seconds)
      AH_REAPER_METRIC_NAMESPACE     = local.names.metric_namespace
      AH_REAPER_DRY_RUN              = tostring(var.reaper.dry_run)
    }
  }

  tags       = local.module_tags
  depends_on = [aws_cloudwatch_log_group.reaper, aws_iam_role_policy.reaper]
}

resource "aws_cloudwatch_event_rule" "reaper" {
  name                = local.names.reaper
  description         = "Agent Harbor: runs the reaper every reaper.period."
  schedule_expression = var.reaper.period_minutes == 1 ? "rate(1 minute)" : "rate(${var.reaper.period_minutes} minutes)"
  tags                = local.module_tags
}

resource "aws_cloudwatch_event_target" "reaper" {
  rule = aws_cloudwatch_event_rule.reaper.name
  arn  = aws_lambda_function.reaper.arn
}

resource "aws_lambda_permission" "reaper" {
  statement_id  = "AllowEventBridgeSchedule"
  action        = "lambda:InvokeFunction"
  function_name = aws_lambda_function.reaper.function_name
  principal     = "events.amazonaws.com"
  source_arn    = aws_cloudwatch_event_rule.reaper.arn
}
