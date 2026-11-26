#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
"""AWP4 aws_module_validates_and_plans_clean.

`terraform validate` (and `terraform fmt -check`) and `terraform plan` succeed against a fake provider
configuration for the default variables and for each network mode and each
credential source, and no planned resource, attribute or output holds a
secret (AWC-AREQ9), checked by a scan of the plan JSON.

The fake provider configuration: the AWS provider with fake access keys in
the environment, `skip_credentials_validation`, `skip_requesting_account_id`
and `skip_metadata_api_check`, and every service endpoint pointed at Moto on
loopback, which answers the plan's only reads (the caller identity, the
default VPC and its subnets, the availability zones). No shared config or
credentials file and no instance metadata are reachable (harness.py
isolated_env), so the plan cannot reach a real account.

The secret scan (`scan_plan`) walks the whole plan JSON and reports:
  * a resource of a type that holds a credential (an access key, a signing
    certificate, a service-specific credential, a login profile, a TLS
    private key);
  * an attribute or output whose name is a credential field (secret,
    private key, password, session token, SMTP password, ...), set, unknown
    or marked sensitive;
  * any sensitive output or attribute value;
  * a value that looks like an AWS access key id (AKIA/ASIA), a PEM private
    key, or one of the markers planted by the vacuity guard.

The limit alarms (AWC-AREQ5 L5 as amended): every plan has the vCPU alarm
on EC2's usage metric and the instance-count alarm on its Metrics Insights
query, with thresholds equal to `limits.vcpus` and `limits.instances` (the
defaults, 8 and 4, and the `limits-custom` configuration's 6 and 3, so a
threshold that ignored the variable would be caught).

Every role and user each plan creates must have a permissions boundary
(`boundary_findings`), so a team that lets a deployment role create only
bounded principals can apply the module.

Each planned policy is also checked against IAM's size limits (6144
characters for a managed policy, 10240 for a role's inline policies, 2048
for a user's and for a trust policy, whitespace excluded:
https://docs.aws.amazon.com/IAM/latest/UserGuide/reference_iam-quotas.html),
because a policy over them plans clean and fails at apply.

Mocks (allowed_mocks): Moto stands in for the AWS endpoints, because the
check must run before any account exists (AWC-AREQ10) and the plan only
reads; Terraform, both providers and the module are real.

Vacuity guard (automated): a plan with a fake access key id planted in
`tags.extra` and a fake PEM private key planted in `resource_tags` must be
reported by the scan, with both markers found.

Negative control (automated): `budget.cap` of -5 and of 0 must fail the plan
with the module's budget.cap validation message.

Falsifying mutation (automated): a copy of the module with an
`aws_iam_access_key` resource added must be reported by the scan.

Usage: tests/run.sh plans
"""

from __future__ import annotations

import re
import sys
import tempfile
from pathlib import Path
from typing import Any, Iterator

sys.path.insert(0, str(Path(__file__).resolve().parent))

import harness  # noqa: E402

CA_PEM = "-----BEGIN CERTIFICATE-----\nMIIBfakeCAcertificateForLocalPlanOnly\n-----END CERTIFICATE-----\n"
PLANTED_KEY_ID = "AKIAPLANTEDFAKE00001"
PLANTED_PEM = "-----BEGIN PRIVATE KEY-----\nMIIEplantedFakePrivateKeyForTheVacuityGuard\n-----END PRIVATE KEY-----"

BASE = {"budget": {"cap": 25}}
ACCOUNT = "123456789012"

# name -> module arguments. "default" sets only the required variable.
CONFIGS: dict[str, dict] = {
    "default": BASE,
    "network-given": {**BASE, "network": {"mode": "given", "vpc_id": "vpc-0a1b2c3d", "subnet_ids": ["subnet-0a1b2c3d", "subnet-1a1b2c3d"],
                                          "security_group_ids": ["sg-0a1b2c3d"], "ingress_cidrs": ["203.0.113.7/32"]}},
    "network-managed": {**BASE, "network": {"mode": "managed", "cidr_block": "10.90.0.0/16", "subnet_count": 3}},
    "source-roles-anywhere-bundle": {**BASE, "credential": {"sources": ["roles-anywhere"],
                                                            "roles_anywhere": {"ca_certificate_pem": CA_PEM, "subject_common_name": "ah"}}},
    "source-roles-anywhere-pca": {**BASE, "credential": {"sources": ["roles-anywhere"], "roles_anywhere": {
        "acm_pca_arn": f"arn:aws:acm-pca:us-east-1:{ACCOUNT}:certificate-authority/11111111-2222-3333-4444-555555555555",
        "subject_common_name": "ah"}}},
    "source-profile": {**BASE, "credential": {"sources": ["profile"], "trusted_principal_arns": [
        f"arn:aws:iam::{ACCOUNT}:role/aws-reserved/sso.amazonaws.com/AWSReservedSSO_Admin_0123456789abcdef"]}},
    "source-web-identity": {**BASE, "credential": {"sources": ["web-identity"], "web_identity": {
        "provider_arn": f"arn:aws:iam::{ACCOUNT}:oidc-provider/token.actions.githubusercontent.com",
        "audiences": ["sts.amazonaws.com"], "subjects": ["repo:example/agent-harbor:ref:refs/heads/main"]}}},
    "source-ambient": {**BASE, "credential": {"sources": ["ambient"], "trusted_principal_arns": [f"arn:aws:iam::{ACCOUNT}:role/ci-runner"]}},
    # Non-default counts, so the alarm thresholds are seen to follow them.
    "limits-custom": {**BASE, "limits": {"instances": 3, "vcpus": 6}},
    # Everything at once, at the sizes that stress the policy limits.
    "everything-large": {
        "budget": {"cap": 500, "alert_emails": ["ops@example.com"], "scope": "managed"},
        "regions": ["us-east-1", "us-east-2", "us-west-2", "eu-west-1"],
        "instance_types": ["t3.small", "t3.medium", "t3.large", "m7i.large", "m7i.xlarge", "c7i.large"],
        "tags": {"prefix": "agentharbor:", "extra": {"team": "platform"}},
        "guest": {"enabled": True, "policy_json": '{"Version":"2012-10-17","Statement":[{"Effect":"Allow","Action":"s3:GetObject","Resource":"*"}]}'},
        "alarm_emails": ["ops@example.com"],
        "network": {"mode": "given", "vpc_id": "vpc-0a1b2c3d", "subnet_ids": ["subnet-0a1b2c3d", "subnet-1a1b2c3d", "subnet-2a1b2c3d"],
                    "security_group_ids": ["sg-0a1b2c3d", "sg-1a1b2c3d"]},
        "credential": {
            "sources": ["vault-static-key", "roles-anywhere", "profile", "web-identity", "ambient"],
            "allow_key_self_rotation": True,
            "trusted_principal_arns": [f"arn:aws:iam::{ACCOUNT}:role/ci-runner", f"arn:aws:iam::{ACCOUNT}:role/aws-reserved/sso.amazonaws.com/AWSReservedSSO_Admin_0123456789abcdef"],
            "roles_anywhere": {"ca_certificate_pem": CA_PEM, "subject_common_name": "agent-harbor-provisioner"},
            "web_identity": {"provider_arn": f"arn:aws:iam::{ACCOUNT}:oidc-provider/token.actions.githubusercontent.com",
                             "audiences": ["sts.amazonaws.com"], "subjects": ["repo:example/agent-harbor:*"]},
        },
    },
}

# The module's resources in the default configuration (the documented list,
# README.md "What it creates"); a plan creating anything else is reported.
DEFAULT_RESOURCES = {
    "aws_budgets_budget.sessions", "aws_budgets_budget_action.deny_create", "aws_cloudwatch_event_rule.reaper",
    "aws_cloudwatch_event_target.reaper", "aws_cloudwatch_log_group.reaper", "aws_cloudwatch_metric_alarm.reaper_errors",
    'aws_cloudwatch_metric_alarm.reaper_metric["deleted"]', 'aws_cloudwatch_metric_alarm.reaper_metric["failed"]',
    'aws_cloudwatch_metric_alarm.reaper_metric["unreapable"]', "aws_cloudwatch_metric_alarm.reaper_not_running",
    "aws_cloudwatch_metric_alarm.vcpus", "aws_cloudwatch_metric_alarm.instances", "aws_iam_policy.boundary[0]", "aws_iam_policy.deny_create",
    "aws_iam_policy.reaper_boundary", "aws_iam_policy.budget_action_boundary",
    "aws_iam_policy.user_boundary[0]", "aws_iam_role.budget_action", "aws_iam_role.provisioner", "aws_iam_role.reaper",
    "aws_iam_role_policy.budget_action", "aws_iam_role_policy.provisioner", "aws_iam_role_policy.reaper",
    "aws_iam_user.provisioner[0]", "aws_iam_user_policy.provisioner[0]", "aws_lambda_function.reaper",
    "aws_lambda_permission.reaper", "aws_sns_topic.alarms", "aws_sns_topic_policy.alarms",
}

SECRET_RESOURCE_TYPES = {
    "aws_iam_access_key", "aws_iam_signing_certificate", "aws_iam_service_specific_credential",
    "aws_iam_user_login_profile", "aws_iam_server_certificate", "tls_private_key", "aws_secretsmanager_secret_version",
}
SECRET_FIELD = re.compile(
    r"(^|_)(secret|secrets|private_key|private_key_pem|password|passphrase|session_token|ses_smtp_password(_v4)?|"
    r"encrypted_secret|encrypted_ses_smtp_password_v4|key_fingerprint|certificate_body|secret_access_key)$"
)
SECRET_VALUE = re.compile(r"\b(AKIA|ASIA)[A-Z0-9]{16}\b|-----BEGIN [A-Z ]*PRIVATE KEY-----")

POLICY_LIMITS = {"managed": 6144, "role-inline": 10240, "user-inline": 2048, "trust": 2048}


def _walk(value: Any, path: str) -> Iterator[tuple[str, Any]]:
    yield path, value
    if isinstance(value, dict):
        for k, v in value.items():
            yield from _walk(v, f"{path}.{k}")
    elif isinstance(value, list):
        for i, v in enumerate(value):
            yield from _walk(v, f"{path}[{i}]")


def _any_true(value: Any) -> bool:
    return any(v is True for _, v in _walk(value, ""))


# Moto answers GetCallerIdentity for an unknown key with the example access
# key id of the AWS documentation as UserId (real STS returns the principal's
# unique id, AIDA... or AROA...). It is public and never valid; only that
# value, only in the caller identity data source, is not reported.
MOTO_CALLER_USER_ID = "AKIAIOSFODNN7EXAMPLE"


def _without_moto_caller_id(plan: dict) -> dict:
    import copy

    plan = copy.deepcopy(plan)
    for _, v in _walk(plan.get("prior_state") or {}, ""):
        if isinstance(v, dict) and v.get("type") == "aws_caller_identity" and v.get("mode") == "data":
            values = v.get("values") or {}
            if values.get("user_id") == MOTO_CALLER_USER_ID:
                values["user_id"] = "<moto example id>"
    return plan


def scan_plan(plan: dict, markers: tuple[str, ...] = ()) -> list[str]:
    """Everything in the plan that is or may hold a secret."""
    plan = _without_moto_caller_id(plan)
    findings = []
    for rc in plan.get("resource_changes", []):
        addr = rc["address"]
        if rc["type"] in SECRET_RESOURCE_TYPES:
            findings.append(f"{addr}: resource type {rc['type']} holds a credential")
        change = rc.get("change", {})
        for part in ("after", "after_unknown", "after_sensitive"):
            for path, v in _walk(change.get(part) or {}, f"{addr}.{part}"):
                leaf = path.rsplit(".", 1)[-1].split("[", 1)[0]
                if SECRET_FIELD.search(leaf) and v not in (None, False, {}, [], ""):
                    findings.append(f"{path}: credential field")
        if _any_true(change.get("after_sensitive")):
            findings.append(f"{addr}: has sensitive attributes")
    for name, oc in (plan.get("output_changes") or {}).items():
        if SECRET_FIELD.search(name):
            findings.append(f"output {name}: credential field name")
        if oc.get("after_sensitive") is True or _any_true(oc.get("after_sensitive")):
            findings.append(f"output {name}: sensitive")
    # Values anywhere in the plan, the configuration and the variables included.
    for path, v in _walk(plan, "plan"):
        if isinstance(v, str):
            if SECRET_VALUE.search(v):
                findings.append(f"{path}: value looks like a key or private key")
            for m in markers:
                if m in v:
                    findings.append(f"{path}: planted marker {m[:24]}")
    return findings


def policy_sizes(plan: dict) -> list[str]:
    findings = []
    role_inline: dict[str, int] = {}
    user_inline: dict[str, int] = {}
    for rc in plan.get("resource_changes", []):
        after = rc["change"].get("after") or {}

        def size(field: str) -> int:
            return len(re.sub(r"\s", "", after.get(field) or ""))

        if rc["type"] == "aws_iam_policy" and size("policy") > POLICY_LIMITS["managed"]:
            findings.append(f"{rc['address']}: managed policy of {size('policy')} characters")
        if rc["type"] == "aws_iam_role" and size("assume_role_policy") > POLICY_LIMITS["trust"]:
            findings.append(f"{rc['address']}: trust policy of {size('assume_role_policy')} characters")
        if rc["type"] == "aws_iam_role_policy":
            role_inline[after["role"]] = role_inline.get(after["role"], 0) + size("policy")
        if rc["type"] == "aws_iam_user_policy":
            user_inline[after["user"]] = user_inline.get(after["user"], 0) + size("policy")
        for f in ("policy", "assume_role_policy"):
            if f in (rc["change"].get("after_unknown") or {}) and rc["type"].startswith("aws_iam_"):
                findings.append(f"{rc['address']}.{f}: unknown at plan time")
    findings += [f"role {r}: inline policies of {n} characters" for r, n in role_inline.items() if n > POLICY_LIMITS["role-inline"]]
    findings += [f"user {u}: inline policies of {n} characters" for u, n in user_inline.items() if n > POLICY_LIMITS["user-inline"]]
    return findings


DEFAULT_LIMITS = {"instances": 4, "vcpus": 8}
INSTANCE_QUERY = 'SELECT COUNT(StatusCheckFailed) FROM SCHEMA("AWS/EC2", InstanceId)'


def limit_alarm_findings(plan: dict, limits: dict) -> list[str]:
    """The vCPU and instance-count alarms exist, watch the metrics named in
    alarms.tf, and fire above `limits.vcpus` and `limits.instances`."""
    alarms = {rc["address"].removeprefix("module.ah."): rc["change"].get("after") or {}
              for rc in plan.get("resource_changes", []) if rc["type"] == "aws_cloudwatch_metric_alarm"}
    findings = []
    vcpus = alarms.get("aws_cloudwatch_metric_alarm.vcpus")
    if vcpus is None:
        findings.append("no vCPU alarm")
    else:
        if vcpus.get("threshold") != limits["vcpus"] or vcpus.get("comparison_operator") != "GreaterThanThreshold":
            findings.append(f"vCPU alarm: threshold {vcpus.get('threshold')} {vcpus.get('comparison_operator')}, expected > {limits['vcpus']}")
        if (vcpus.get("namespace"), vcpus.get("metric_name")) != ("AWS/Usage", "ResourceCount") or \
                (vcpus.get("dimensions") or {}).get("Resource") != "vCPU":
            findings.append(f"vCPU alarm watches {vcpus.get('namespace')} {vcpus.get('metric_name')} {vcpus.get('dimensions')}")
    inst = alarms.get("aws_cloudwatch_metric_alarm.instances")
    if inst is None:
        findings.append("no instance-count alarm")
    else:
        if inst.get("threshold") != limits["instances"] or inst.get("comparison_operator") != "GreaterThanThreshold":
            findings.append(f"instance alarm: threshold {inst.get('threshold')} {inst.get('comparison_operator')}, expected > {limits['instances']}")
        queries = inst.get("metric_query") or []
        if len(queries) != 1 or queries[0].get("expression") != INSTANCE_QUERY or queries[0].get("period") != 60 \
                or not queries[0].get("return_data"):
            findings.append(f"instance alarm query: {queries}")
    return findings


def boundary_findings(plan: dict) -> list[str]:
    """Every role and user the plan creates has a permissions boundary (set,
    or an ARN known only after apply), so a deployment role that may create
    only bounded principals (`iam:PermissionsBoundary`) can apply the module."""
    findings = []
    for rc in plan.get("resource_changes", []):
        if rc["type"] not in ("aws_iam_role", "aws_iam_user") or "create" not in rc["change"]["actions"]:
            continue
        after = rc["change"].get("after") or {}
        unknown = rc["change"].get("after_unknown") or {}
        if not after.get("permissions_boundary") and unknown.get("permissions_boundary") is not True:
            findings.append(f"{rc['address']}: no permissions boundary")
    return findings


def run_config(tools, log, parent, endpoint, args, mutate=None) -> tuple[int, dict | None, str, harness.Workspace]:
    ws = harness.Workspace(tools, log, parent)
    if mutate:
        mutate(ws)
    ws.write_root(endpoint, args)
    proc, plan = ws.plan(check=False)
    return proc.returncode, plan, proc.stdout + proc.stderr, ws


def main() -> int:
    tools = harness.Tools(sys.argv[1] if len(sys.argv) > 1 else None)
    parent = Path(tempfile.mkdtemp(prefix="aws-module-plans-"))
    log = harness.Log(parent / "test_module_plans.log")
    problems: list[str] = []
    planned = 0
    try:
        with harness.moto_server() as endpoint:
            # validate once on a pristine copy.
            ws = harness.Workspace(tools, log, parent)
            ws.write_root(endpoint, BASE)
            v = ws.validate()
            if v.returncode != 0 or "The configuration is valid" not in v.stdout:
                problems.append(f"terraform validate failed (exit {v.returncode})")
            fmt = ws.terraform("fmt", "-check", "-recursive", str(ws.module), check=False)
            if fmt.returncode != 0:
                problems.append(f"terraform fmt -check: not formatted: {fmt.stdout.split()}")
            ws.cleanup()

            for name, args in CONFIGS.items():
                code, plan, out, ws = run_config(tools, log, parent, endpoint, args)
                if code != 0 or plan is None:
                    problems.append(f"{name}: plan failed (exit {code})")
                    ws.cleanup()
                    continue
                planned += 1
                limits = {**DEFAULT_LIMITS, **(args.get("limits") or {})}
                for f in scan_plan(plan) + policy_sizes(plan) + limit_alarm_findings(plan, limits) + boundary_findings(plan):
                    problems.append(f"{name}: {f}")
                created = {rc["address"].removeprefix("module.ah.") for rc in plan["resource_changes"] if "create" in rc["change"]["actions"]}
                if name == "default" and created != DEFAULT_RESOURCES:
                    problems.append(f"default: resources differ from the documented list: extra {sorted(created - DEFAULT_RESOURCES)}, "
                                    f"missing {sorted(DEFAULT_RESOURCES - created)}")
                log.write(f"{name}: planned {len(created)} resources, scan clean")
                ws.cleanup()

            # Vacuity guard: planted fakes must be found.
            planted = {**BASE, "tags": {"extra": {"note": PLANTED_KEY_ID}}, "resource_tags": {"note": PLANTED_PEM}}
            code, plan, out, ws = run_config(tools, log, parent, endpoint, planted)
            findings = scan_plan(plan, (PLANTED_KEY_ID, PLANTED_PEM)) if plan else []
            log.write(f"vacuity guard findings: {findings}")
            if code != 0 or not any(PLANTED_KEY_ID[:24] in f for f in findings) or not any(PLANTED_PEM[:24] in f for f in findings) \
                    or not any("looks like a key" in f for f in findings):
                problems.append(f"vacuity guard: the planted fake secrets were not all found (exit {code}, {len(findings)} findings)")
            ws.cleanup()

            # Negative control: an invalid budget cap fails validation.
            for cap in (-5, 0):
                code, plan, out, ws = run_config(tools, log, parent, endpoint, {"budget": {"cap": cap}})
                if code == 0 or "budget.cap must be a positive amount" not in out:
                    problems.append(f"negative control: budget.cap {cap} was not refused by the module's validation (exit {code})")
                ws.cleanup()

            # Falsifying mutation: an access key resource turns the scan red.
            def add_key(w: harness.Workspace) -> None:
                w.add_module_file("leak.tf", 'resource "aws_iam_access_key" "leak" {\n  user = aws_iam_user.provisioner[0].name\n}\n')

            code, plan, out, ws = run_config(tools, log, parent, endpoint, BASE, mutate=add_key)
            findings = scan_plan(plan) if plan else []
            log.write(f"falsifying mutation findings: {findings}")
            if code != 0 or not any("aws_iam_access_key" in f for f in findings) or not any("credential field" in f for f in findings):
                problems.append(f"falsifying mutation: the access key resource was not reported (exit {code})")
            ws.cleanup()
    except Exception as exc:  # noqa: BLE001
        import traceback

        problems.append(f"error: {exc!r}")
        log.write(traceback.format_exc())

    if problems:
        print(f"aws_module_validates_and_plans_clean: FAILED ({len(problems)})")
        for p in problems[:40]:
            print(f"  - {p}")
        print(f"  log: {log.describe()}")
        return 1
    print(f"aws_module_validates_and_plans_clean: passed (validate, {planned} configurations planned and scanned clean, "
          f"vacuity guard, negative control and falsifying mutation detected; log: {log.path})")
    return 0


if __name__ == "__main__":
    sys.exit(main())
