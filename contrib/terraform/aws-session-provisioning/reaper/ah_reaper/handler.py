# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
"""AWS Lambda entry point of the reaper (`ah_reaper.handler.lambda_handler`).

The module (../../reaper.tf) configures it through the environment:

  AH_REAPER_REGIONS              comma-separated regions to reap (required)
  AH_REAPER_TAG_PREFIX           the contract's tags.prefix (default "ah:")
  AH_REAPER_GRACE_SECONDS        reaper.grace (default 300)
  AH_REAPER_MAX_DEADLINE_SECONDS limits.max_deadline (default 14400)
  AH_REAPER_MAX_WAIT_SECONDS     how long to wait for terminations (default 300)
  AH_REAPER_METRIC_NAMESPACE     CloudWatch namespace for the counts, or empty
                                 to publish none (default "AgentHarbor/Reaper")
  AH_REAPER_DRY_RUN              "true" to report without deleting

The handler logs the report as one JSON line (CloudWatch Logs keeps it),
publishes the counts as metrics the module's alarms watch, and returns the
report. Lambda Python runtime reference:
https://docs.aws.amazon.com/lambda/latest/dg/python-handler.html
"""

from __future__ import annotations

import datetime as dt
import json
import os
from typing import Any, Mapping, Optional

from . import decisions as dec
from .reaper import Report, reap


class ConfigError(ValueError):
    """The environment does not describe a valid reaper configuration."""


def _int(env: Mapping[str, str], key: str, default: int, minimum: int) -> int:
    raw = env.get(key, "")
    if raw == "":
        return default
    try:
        value = int(raw)
    except ValueError as exc:
        raise ConfigError(f"{key} must be an integer, got {raw!r}") from exc
    if value < minimum:
        raise ConfigError(f"{key} must be at least {minimum}, got {value}")
    return value


def policy_from_env(env: Mapping[str, str]) -> dec.Policy:
    regions = frozenset(r.strip() for r in env.get("AH_REAPER_REGIONS", "").split(",") if r.strip())
    if not regions:
        raise ConfigError("AH_REAPER_REGIONS names no region")
    return dec.Policy(
        regions=regions,
        tag_prefix=env.get("AH_REAPER_TAG_PREFIX", "ah:") or "ah:",
        grace=dt.timedelta(seconds=_int(env, "AH_REAPER_GRACE_SECONDS", 300, 0)),
        max_deadline=dt.timedelta(seconds=_int(env, "AH_REAPER_MAX_DEADLINE_SECONDS", 14400, 1)),
    )


def publish_metrics(cloudwatch: Any, namespace: str, report: Report) -> None:
    cloudwatch.put_metric_data(
        Namespace=namespace,
        MetricData=[{"MetricName": name, "Value": float(value), "Unit": "Count"} for name, value in report.metrics().items()],
    )


def lambda_handler(event: Optional[Mapping[str, Any]], context: Any, *, env: Optional[Mapping[str, str]] = None, now: Optional[dt.datetime] = None) -> dict[str, Any]:
    import boto3  # the Lambda runtime provides it

    env = os.environ if env is None else env
    policy = policy_from_env(env)
    dry_run = env.get("AH_REAPER_DRY_RUN", "").lower() == "true"
    max_wait = _int(env, "AH_REAPER_MAX_WAIT_SECONDS", 300, 0)
    report = reap(
        policy,
        lambda region: boto3.client("ec2", region_name=region),
        now or dt.datetime.now(dt.timezone.utc),
        dry_run=dry_run,
        max_wait_seconds=max_wait,
    )
    result = report.as_dict()
    print(json.dumps({"ah_reaper_report": result}, sort_keys=True, default=str))
    namespace = env.get("AH_REAPER_METRIC_NAMESPACE", "AgentHarbor/Reaper")
    if namespace:
        publish_metrics(boto3.client("cloudwatch"), namespace, report)
    return result
