# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# Alarms on the reaper and the limits, and the topic they and the budget
# report to. A reaper that deletes anything means teardown by ah (L1) and the
# guest's dead-man (L2) both missed it, so a deletion alarms too.

resource "aws_sns_topic" "alarms" {
  name = local.names.alarms
  tags = local.module_tags
}

data "aws_iam_policy_document" "alarm_topic" {
  statement {
    sid       = "BudgetsAndAlarmsPublish"
    actions   = ["sns:Publish"]
    resources = [local.arns.alarm_topic]
    principals {
      type        = "Service"
      identifiers = ["budgets.amazonaws.com", "cloudwatch.amazonaws.com"]
    }
    condition {
      test     = "StringEquals"
      variable = "aws:SourceAccount"
      values   = [local.account_id]
    }
  }
}

resource "aws_sns_topic_policy" "alarms" {
  arn    = aws_sns_topic.alarms.arn
  policy = data.aws_iam_policy_document.alarm_topic.minified_json
}

resource "aws_sns_topic_subscription" "alarms" {
  for_each  = toset(var.alarm_emails)
  topic_arn = aws_sns_topic.alarms.arn
  protocol  = "email"
  endpoint  = each.value
}

locals {
  reaper_period_seconds = var.reaper.period_minutes * 60

  reaper_metric_alarms = {
    failed = {
      metric      = "Failed"
      description = "The reaper failed to delete an expired resource or to list a region."
    }
    unreapable = {
      metric      = "Unreapable"
      description = "A managed resource has no usable deadline and no creation time; the reaper cannot decide when it expires."
    }
    deleted = {
      metric      = "Deleted"
      description = "The reaper deleted expired resources: teardown by ah and the guest dead-man both missed them."
    }
  }
}

resource "aws_cloudwatch_metric_alarm" "reaper_metric" {
  for_each            = local.reaper_metric_alarms
  alarm_name          = "${var.name_prefix}-reaper-${each.key}"
  alarm_description   = each.value.description
  namespace           = local.names.metric_namespace
  metric_name         = each.value.metric
  statistic           = "Sum"
  period              = local.reaper_period_seconds
  evaluation_periods  = 1
  threshold           = 0
  comparison_operator = "GreaterThanThreshold"
  treat_missing_data  = "notBreaching"
  alarm_actions       = [aws_sns_topic.alarms.arn]
  tags                = local.module_tags
}

resource "aws_cloudwatch_metric_alarm" "reaper_errors" {
  alarm_name          = "${var.name_prefix}-reaper-errors"
  alarm_description   = "The reaper's Lambda failed."
  namespace           = "AWS/Lambda"
  metric_name         = "Errors"
  dimensions          = { FunctionName = local.names.reaper }
  statistic           = "Sum"
  period              = local.reaper_period_seconds
  evaluation_periods  = 1
  threshold           = 0
  comparison_operator = "GreaterThanThreshold"
  treat_missing_data  = "notBreaching"
  alarm_actions       = [aws_sns_topic.alarms.arn]
  tags                = local.module_tags
}

# The reaper has not run for three periods (a deleted schedule, a disabled
# rule, a throttled function).
resource "aws_cloudwatch_metric_alarm" "reaper_not_running" {
  alarm_name          = "${var.name_prefix}-reaper-not-running"
  alarm_description   = "The reaper has not been invoked for three of its periods."
  namespace           = "AWS/Lambda"
  metric_name         = "Invocations"
  dimensions          = { FunctionName = local.names.reaper }
  statistic           = "Sum"
  period              = local.reaper_period_seconds
  evaluation_periods  = 3
  threshold           = 1
  comparison_operator = "LessThanThreshold"
  treat_missing_data  = "breaching"
  alarm_actions       = [aws_sns_topic.alarms.arn]
  tags                = local.module_tags
}

# L5, the counts (AWC-AREQ5 L5 as amended, confirmed by the manager
# 2026-11-25): AWS does not lower a service quota below its default, so
# limits.vcpus and limits.instances are enforced by ah (and reported by the
# doctor) and watched here by two alarms, in the home region. The
# instance-type allowlist in the boundary bounds the vCPUs of each instance.
#
# Running on-demand standard vCPUs above limits.vcpus: EC2's usage metric
# (AWS/Usage ResourceCount, Resource=vCPU, the only resource EC2 publishes).
# https://docs.aws.amazon.com/AWSEC2/latest/UserGuide/viewing_metrics_with_cloudwatch.html#service-quota-metrics
resource "aws_cloudwatch_metric_alarm" "vcpus" {
  alarm_name          = "${var.name_prefix}-vcpus-over-limit"
  alarm_description   = "Running on-demand standard vCPUs exceed limits.vcpus."
  namespace           = "AWS/Usage"
  metric_name         = "ResourceCount"
  dimensions          = { Service = "EC2", Type = "Resource", Resource = "vCPU", Class = "Standard/OnDemand" }
  statistic           = "Maximum"
  period              = 300
  evaluation_periods  = 1
  threshold           = var.limits.vcpus
  comparison_operator = "GreaterThanThreshold"
  treat_missing_data  = "notBreaching"
  alarm_actions       = [aws_sns_topic.alarms.arn]
  tags                = local.module_tags
}

# Running instances above limits.instances. EC2 publishes no usage metric
# that counts instances (see the vCPU alarm above), so the count comes from
# a CloudWatch Metrics Insights query over StatusCheckFailed: EC2 reports it
# for every running instance once a minute at no charge, so the number of
# observations per InstanceId-only series in a one-minute period is the
# number of running instances (a fresh instance is counted once its first
# status check has run, within a few minutes).
#   https://docs.aws.amazon.com/AWSEC2/latest/UserGuide/viewing_metrics_with_cloudwatch.html#status-check-metrics
#   https://docs.aws.amazon.com/AmazonCloudWatch/latest/monitoring/cloudwatch-metrics-insights-querylanguage.html (COUNT, SCHEMA)
#   https://docs.aws.amazon.com/AmazonCloudWatch/latest/monitoring/cloudwatch-metrics-insights-alarm-create.html
# What it counts: every instance in the home region that is running and has
# finished initialising, managed by ah or not (on a shared account the alarm
# can only fire earlier). Stopped and terminated instances report no status
# checks and are not counted, matching limits.instances, which bounds running
# instances. Instances in the other allowed regions are not counted, like the
# vCPU alarm above: both are per-region alarms on the home region, and ah
# enforces the limits across regions.
resource "aws_cloudwatch_metric_alarm" "instances" {
  alarm_name          = "${var.name_prefix}-instances-over-limit"
  alarm_description   = "Running instances exceed limits.instances."
  evaluation_periods  = 1
  threshold           = var.limits.instances
  comparison_operator = "GreaterThanThreshold"
  treat_missing_data  = "notBreaching"
  alarm_actions       = [aws_sns_topic.alarms.arn]
  tags                = local.module_tags

  metric_query {
    id          = "running_instances"
    expression  = "SELECT COUNT(StatusCheckFailed) FROM SCHEMA(\"AWS/EC2\", InstanceId)"
    period      = 60
    label       = "Running instances"
    return_data = true
  }
}
