#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
"""AWP4 aws_module_policies_pass_the_policy_simulator_checks.

The module's rendered policies, evaluated for a list of allowed and denied
requests per role (AWC-AREQ3, AWC-AREQ4, AWC-AREQ5 L4 and L5).

The evaluator. AWS's IAM policy simulator needs an AWS account, and this
check must run before any account exists (AWC-AREQ10), so a local evaluator
stands in for it: principalmapper 1.1.5 (NCC Group, AGPL-3.0), whose
`local_check_authorization_full` implements the documented evaluation order
(explicit deny, permission boundary, session policy, identity and resource
policies) and evaluates conditions (String*, Numeric*, Date*, Bool, Null,
Arn*, IpAddress, with ForAllValues/ForAnyValue and IfExists). Two defects
of the release are patched in tests/tools.nix (a Python 3.10 import, and
StringNotLike on a missing key). Before any module policy is evaluated,
`evaluator_self_checks` asserts the evaluator's answer on a small policy
for every construct the module's policies use, against the behaviour the
AWS documentation states, so a wrong evaluator fails here rather than
passing a wrong policy. Not chosen: LocalStack (its IAM enforcement is a
paid feature and its simulate call does not evaluate boundaries), Moto (its
IAM authorization ignores conditions), parliament and policy_sentry (linters
and generators, not evaluators).

What is evaluated: the policies as Terraform renders them, from the JSON of
a real `terraform plan` of the module (tests/iam_model.py), never the
module's source text. The plan runs against Moto's EC2 and STS (the default
VPC and the caller identity the module reads), see tests/harness.py.

Mocks (allowed_mocks): Moto stands in for the AWS API during the plan,
because the check must run with no AWS account (AWC-AREQ10) and the plan
only reads the caller identity and the default VPC; principalmapper stands
in for the IAM policy simulator for the same reason (see above). Terraform,
the AWS provider, the module and its rendered policies are real.

Vacuity guard: the request list holds requests that must be allowed for
every role (a launch with all the tags, a terminate of a managed instance,
the reaper's deletes, the budget action's attach, the user's AssumeRole),
and each is asserted to be allowed.

Negative control (automated): the provisioner's identity policy and
boundary with the run-tag condition removed are evaluated with the same
requests, and the check must report the "create without the run tag" case
as failing.

Falsifying mutations (automated): a copy of the module with the permission
boundary removed from the provisioner role is planned and evaluated, and
the check must report the IAM-action case (an AdministratorAccess policy
attached later must still not reach IAM) as failing; and a copy whose
key-rotation statement names `Resource "*"` instead of the user's own ARN
must make the "rotate another user's key" cases fail.

The IAM exceptions (AWC-AREQ2 and AWC-AREQ3 as amended, confirmed by the
manager 2026-11-25). The provisioner role has nothing in IAM except
`iam:PassRole` of the guest role to EC2, and only when a guest profile is
configured: allowed for that role to ec2.amazonaws.com, denied for another
role and for another service (also with AdministratorAccess attached, so
the boundary permits exactly this and no more), and absent from both the
policy and the boundary of a plan without a guest profile. The key's user
has `sts:AssumeRole` on the provisioner and, with
`credential.allow_key_self_rotation` (on by default), exactly
`iam:CreateAccessKey`, `iam:DeleteAccessKey`, `iam:ListAccessKeys` and
`iam:UpdateAccessKey` on its own ARN: each allowed there and denied on
another user, other IAM actions denied, and all four denied with the switch
off (a second plan, which is also the plan without a guest profile).

What IAM cannot express (an inherent limit, documented). IAM compares a
condition key with literal values only, so no policy can deny "a deadline
later than now plus limits.max_deadline". This check asserts that IAM
admits such a deadline, so the limit stays visible and a policy that
claimed to enforce it would be noticed. The cap is enforced by the reaper
(it caps every deadline at the resource's creation time plus
limits.max_deadline: aws_reaper_caps_every_deadline_at_creation_plus_the_longest_deadline
in reaper/tests/test_reaper_against_moto.py) and by `ah`, which refuses a
longer deadline before it calls AWS (AWP2,
aws_launch_refuses_a_deadline_beyond_the_cap). This check also asserts the
deadline's form is enforced and that the deadline cannot be changed or
removed after creation.

Usage: tests/run.sh policies   (or, with the tools on hand:
AWS_MODULE_TEST_TOOLS=<tools> <tools>/bin/python tests/test_module_policies.py)
"""

from __future__ import annotations

import dataclasses
import sys
import tempfile
from pathlib import Path
from typing import Callable, Optional

sys.path.insert(0, str(Path(__file__).resolve().parent))

import harness  # noqa: E402
import iam_model as im  # noqa: E402

ACCOUNT = "123456789012"  # Moto's account id, which the plan reads through STS
P = "ah:"
CANONICAL = "099720109477"
OTHER_OWNER = "111122223333"
NAME = "agent-harbor"
PROVISIONER = f"{NAME}-provisioner"
REAPER = f"{NAME}-reaper"
BUDGET_ACTION = f"{NAME}-budget-action"
USER = f"{NAME}-provisioner-key"
GUEST = f"{NAME}-guest"
GUEST_ROLE_ARN = f"arn:aws:iam::{ACCOUNT}:role/agent-harbor/{GUEST}"
USER_ARN = f"arn:aws:iam::{ACCOUNT}:user/agent-harbor/{USER}"
OTHER_USER_ARN = f"arn:aws:iam::{ACCOUNT}:user/someone-else"
ROTATION_ACTIONS = ("iam:CreateAccessKey", "iam:DeleteAccessKey", "iam:ListAccessKeys", "iam:UpdateAccessKey")
# IAM actions on the user that rotation must not bring with it.
USER_FORBIDDEN_IAM = ("iam:CreateUser", "iam:AttachUserPolicy", "iam:PutUserPolicy", "iam:CreateLoginProfile",
                      "iam:DeleteUserPermissionsBoundary", "iam:GetAccessKeyLastUsed", "iam:PassRole")
CA_PEM = "-----BEGIN CERTIFICATE-----\nMIIBfakeCAcertificateForLocalPlanOnly\n-----END CERTIFICATE-----\n"
CN = "agent-harbor-provisioner"

# The module's inputs for the policy plans: two regions, the guest profile
# (with a deliberately broad policy, to show its boundary holds), both
# credential sources of the reference implementation.
MODULE_ARGS = {
    "regions": ["us-east-1", "us-west-2"],
    "budget": {"cap": 10},
    "guest": {"enabled": True, "policy_json": '{"Version":"2012-10-17","Statement":[{"Effect":"Allow","Action":"*","Resource":"*"}]}'},
    "credential": {
        "sources": ["vault-static-key", "roles-anywhere"],
        "roles_anywhere": {"ca_certificate_pem": CA_PEM, "subject_common_name": CN},
    },
}

BOUNDARY_LINE = "  permissions_boundary = local.provisioner_boundary\n"
# The key-rotation statement's resource, which the second falsifying mutation
# widens to "*".
ROTATION_RESOURCE_LINE = '      actions   = ["iam:CreateAccessKey", "iam:DeleteAccessKey", "iam:ListAccessKeys", "iam:UpdateAccessKey"]\n      resources = [local.arns.user]\n'

# The second plan: no guest profile and key self-rotation switched off.
MODULE_ARGS_MINIMAL = {
    **{k: v for k, v in MODULE_ARGS.items() if k != "guest"},
    "credential": {**MODULE_ARGS["credential"], "allow_key_self_rotation": False},
}


# --- request builders -------------------------------------------------------


def arn(kind: str, rid: str, region: str = "us-east-1") -> str:
    if kind in ("image", "snapshot"):
        return f"arn:aws:ec2:{region}::{kind}/{rid}"
    return f"arn:aws:ec2:{region}:{ACCOUNT}:{kind}/{rid}"


def session_tags(**override: Optional[str]) -> dict[str, str]:
    tags = {
        f"{P}managed": "true",
        f"{P}run": "run-1",
        f"{P}session": "sess-1",
        f"{P}deadline": "2026-11-25T14:00:00Z",
        f"{P}owner": f"arn:aws:sts::{ACCOUNT}:assumed-role/{PROVISIONER}/sess-1",
    }
    for k, v in override.items():
        key = f"{P}{k}"
        if v is None:
            tags.pop(key, None)
        else:
            tags[key] = v
    return tags


def request_tags(tags: dict[str, str]) -> dict:
    ctx: dict = {f"aws:RequestTag/{k}": v for k, v in tags.items()}
    if tags:
        ctx["aws:TagKeys"] = list(tags)
    return ctx


MANAGED = {f"aws:ResourceTag/{P}managed": "true"}
UNMANAGED = {"aws:ResourceTag/Name": "someone-elses"}


def run_instances(tags=None, itype="t3.small", volume=30, owner=CANONICAL, region="us-east-1", sg=MANAGED, key=MANAGED):
    req = request_tags(session_tags() if tags is None else tags)
    return [
        (arn("instance", "*", region), {**req, "ec2:InstanceType": itype}),
        (arn("volume", "*", region), {**req, "ec2:VolumeSize": str(volume)}),
        (arn("network-interface", "*", region), dict(req)),
        (arn("image", "ami-0123456789abcdef0", region), {"ec2:Owner": owner}),
        (arn("snapshot", "snap-0123456789abcdef0", region), {}),
        (arn("subnet", "subnet-0123456789abcdef0", region), {}),
        (arn("security-group", "sg-0123456789abcdef0", region), dict(sg)),
        (arn("key-pair", "ah-run-1", region), dict(key)),
    ]


def create(kind: str, tags=None, region="us-east-1", **extra) -> list:
    return [(arn(kind, "*", region), {**request_tags(session_tags() if tags is None else tags), **extra})]


def on(kind: str, ctx: dict, region="us-east-1", rid="x-1") -> list:
    return [(arn(kind, rid, region), dict(ctx))]


def tag_call(resource_ctx: dict, keys: Optional[list[str]], create_action: Optional[str] = None) -> list:
    ctx = dict(resource_ctx)
    if keys is not None:
        ctx["aws:TagKeys"] = keys
        ctx.update({f"aws:RequestTag/{k}": "v" for k in keys})
    if create_action:
        ctx["ec2:CreateAction"] = create_action
    return [(arn("instance", "i-0123456789abcdef0"), ctx)]


GLOBAL = {"aws:RequestedRegion": ""}


@dataclasses.dataclass
class Case:
    name: str
    action: str
    resources: list
    expect: dict[str, bool]  # variant -> allowed?
    region: str = "us-east-1"


def cases() -> list[Case]:
    """The requests and the expected verdict per principal variant.

    Variants: `prov` is the provisioner as deployed; `prov+admin` the same
    with AdministratorAccess attached later (only the boundary caps it);
    `prov+deny` with the budget action's deny-create policy attached.
    """
    A, D = True, False

    def all3(v: bool, admin: Optional[bool] = None, deny: Optional[bool] = None) -> dict[str, bool]:
        return {"prov": v, "prov+admin": v if admin is None else admin, "prov+deny": v if deny is None else deny}

    long_deadline = "2027-01-01T00:00:00Z"
    return [
        # --- must be allowed (vacuity guard) ---
        Case("launch with every tag", "ec2:RunInstances", run_instances(), all3(A, deny=D)),
        Case("launch in the second allowed region", "ec2:RunInstances", run_instances(region="us-west-2"), all3(A, deny=D), "us-west-2"),
        Case("tag on create (RunInstances)", "ec2:CreateTags", tag_call({}, list(session_tags()), "RunInstances"), all3(A)),
        Case("create a tagged volume", "ec2:CreateVolume", create("volume", **{"ec2:VolumeSize": "50"}), all3(A, deny=D)),
        Case("create a tagged security group", "ec2:CreateSecurityGroup",
             create("security-group") + [(arn("vpc", "vpc-1"), {})], all3(A, deny=D)),
        Case("create a tagged key pair", "ec2:CreateKeyPair", create("key-pair"), all3(A, deny=D)),
        Case("snapshot a managed volume", "ec2:CreateSnapshot", create("snapshot") + on("volume", MANAGED), all3(A, deny=D)),
        Case("image a managed instance", "ec2:CreateImage",
             create("image") + create("snapshot") + on("instance", MANAGED), all3(A, deny=D)),
        Case("allocate a tagged address", "ec2:AllocateAddress", create("elastic-ip"), all3(A, deny=D)),
        Case("terminate a managed instance", "ec2:TerminateInstances", on("instance", MANAGED), all3(A)),
        Case("delete a managed volume", "ec2:DeleteVolume", on("volume", MANAGED), all3(A)),
        Case("delete a managed snapshot", "ec2:DeleteSnapshot", on("snapshot", MANAGED), all3(A)),
        Case("deregister a managed image", "ec2:DeregisterImage", on("image", MANAGED), all3(A)),
        Case("delete a managed security group", "ec2:DeleteSecurityGroup", on("security-group", MANAGED), all3(A)),
        Case("delete a managed key pair", "ec2:DeleteKeyPair", on("key-pair", MANAGED), all3(A)),
        Case("release a managed address", "ec2:ReleaseAddress", on("elastic-ip", MANAGED), all3(A)),
        Case("delete a managed interface", "ec2:DeleteNetworkInterface", on("network-interface", MANAGED), all3(A)),
        Case("describe instances", "ec2:DescribeInstances", [("*", {})], all3(A)),
        Case("read pricing", "pricing:GetProducts", [("*", GLOBAL)], all3(A)),
        Case("read a quota", "servicequotas:GetServiceQuota", [("*", GLOBAL)], all3(A)),
        Case("read the own budget", "budgets:ViewBudget",
             [(f"arn:aws:budgets::{ACCOUNT}:budget/{NAME}-sessions", GLOBAL)], all3(A)),
        Case("a team tag on a managed instance", "ec2:CreateTags", tag_call(MANAGED, ["team:cost-centre"]), all3(A)),
        Case("pass the guest role to EC2", "iam:PassRole",
             [(GUEST_ROLE_ARN, {"iam:PassedToService": "ec2.amazonaws.com", **GLOBAL})], all3(A)),
        # --- tags at creation (AWC-AREQ4) ---
        Case("launch without the run tag", "ec2:RunInstances", run_instances(tags=session_tags(run=None)), all3(D)),
        Case("launch without the managed tag", "ec2:RunInstances", run_instances(tags=session_tags(managed=None)), all3(D)),
        Case("launch with managed=false", "ec2:RunInstances", run_instances(tags=session_tags(managed="false")), all3(D)),
        Case("launch without the deadline tag", "ec2:RunInstances", run_instances(tags=session_tags(deadline=None)), all3(D)),
        Case("launch with a malformed deadline", "ec2:RunInstances", run_instances(tags=session_tags(deadline="tomorrow")), all3(D)),
        Case("launch with no tags at all", "ec2:RunInstances", run_instances(tags={}), all3(D)),
        # The boundary carries managed, run and deadline; the identity
        # policy also requires session and owner.
        Case("launch without the session tag", "ec2:RunInstances", run_instances(tags=session_tags(session=None)), all3(D, admin=A)),
        Case("launch without the owner tag", "ec2:RunInstances", run_instances(tags=session_tags(owner=None)), all3(D, admin=A)),
        Case("create an untagged volume", "ec2:CreateVolume", create("volume", tags={}, **{"ec2:VolumeSize": "8"}), all3(D)),
        Case("create an untagged key pair", "ec2:CreateKeyPair", create("key-pair", tags={}), all3(D)),
        Case("create an untagged security group", "ec2:CreateSecurityGroup",
             create("security-group", tags={}) + [(arn("vpc", "vpc-1"), {})], all3(D)),
        Case("allocate an untagged address", "ec2:AllocateAddress", create("elastic-ip", tags={}), all3(D)),
        Case("snapshot without the run tag", "ec2:CreateSnapshot",
             create("snapshot", tags=session_tags(run=None)) + on("volume", MANAGED), all3(D)),
        # --- only managed resources (AWC-AREQ3, AWC-AREQ4) ---
        Case("terminate an unmanaged instance", "ec2:TerminateInstances", on("instance", UNMANAGED), all3(D)),
        Case("terminate an instance tagged managed=false", "ec2:TerminateInstances",
             on("instance", {f"aws:ResourceTag/{P}managed": "false"}), all3(D)),
        Case("delete an unmanaged volume", "ec2:DeleteVolume", on("volume", UNMANAGED), all3(D)),
        Case("delete an unmanaged security group", "ec2:DeleteSecurityGroup", on("security-group", UNMANAGED), all3(D)),
        Case("delete an unmanaged snapshot", "ec2:DeleteSnapshot", on("snapshot", UNMANAGED), all3(D)),
        Case("deregister an unmanaged image", "ec2:DeregisterImage", on("image", UNMANAGED), all3(D)),
        Case("release an unmanaged address", "ec2:ReleaseAddress", on("elastic-ip", UNMANAGED), all3(D)),
        Case("launch with an unmanaged security group", "ec2:RunInstances", run_instances(sg=UNMANAGED), all3(D, admin=A, deny=D)),
        Case("tag an unmanaged instance", "ec2:CreateTags", tag_call(UNMANAGED, ["team:x"]), all3(D)),
        Case("tag an unmanaged instance managed=true", "ec2:CreateTags", tag_call(UNMANAGED, [f"{P}managed"]), all3(D)),
        # --- the deadline cannot be raised or removed (AWC-AREQ3) ---
        Case("raise the deadline after creation", "ec2:CreateTags", tag_call(MANAGED, [f"{P}deadline"]), all3(D)),
        Case("change the run tag after creation", "ec2:CreateTags", tag_call(MANAGED, [f"{P}run"]), all3(D)),
        Case("remove the deadline tag", "ec2:DeleteTags", tag_call(MANAGED, [f"{P}deadline"]), all3(D)),
        Case("remove every tag", "ec2:DeleteTags", tag_call(MANAGED, None), all3(D)),
        # Inherent limit: IAM cannot compare a tag with the current time, so
        # a far deadline in the right form is admitted; the reaper and ah
        # enforce the cap (see the module docstring).
        Case("launch with a deadline past the cap (IAM cannot deny it: inherent limit)", "ec2:RunInstances",
             run_instances(tags=session_tags(deadline=long_deadline)), all3(A, deny=D)),
        # --- regions, instance types, volume sizes, images (AWC-AREQ5 L5) ---
        Case("launch in a disallowed region", "ec2:RunInstances", run_instances(region="eu-central-1"), all3(D), "eu-central-1"),
        Case("describe in a disallowed region", "ec2:DescribeInstances", [("*", {})], all3(D), "eu-central-1"),
        Case("launch a disallowed instance type", "ec2:RunInstances", run_instances(itype="p5.48xlarge"), all3(D)),
        Case("launch with an oversized volume", "ec2:RunInstances", run_instances(volume=101), all3(D)),
        Case("create an oversized volume", "ec2:CreateVolume", create("volume", **{"ec2:VolumeSize": "500"}), all3(D)),
        Case("launch an image of another owner", "ec2:RunInstances", run_instances(owner=OTHER_OWNER), all3(D)),
        Case("change an instance's type", "ec2:ModifyInstanceAttribute", on("instance", MANAGED), all3(D)),
        Case("grow a managed volume", "ec2:ModifyVolume", on("volume", MANAGED), all3(D)),
        # --- nothing in IAM or Organizations (AWC-AREQ3) ---
        Case("IAM: create a user", "iam:CreateUser", [(f"arn:aws:iam::{ACCOUNT}:user/x", GLOBAL)], all3(D)),
        Case("IAM: detach the budget's deny policy", "iam:DetachRolePolicy",
             [(f"arn:aws:iam::{ACCOUNT}:role/agent-harbor/{PROVISIONER}", GLOBAL)], all3(D)),
        Case("IAM: widen the own role", "iam:PutRolePolicy",
             [(f"arn:aws:iam::{ACCOUNT}:role/agent-harbor/{PROVISIONER}", GLOBAL)], all3(D)),
        Case("IAM: delete the own boundary", "iam:DeleteRolePermissionsBoundary",
             [(f"arn:aws:iam::{ACCOUNT}:role/agent-harbor/{PROVISIONER}", GLOBAL)], all3(D)),
        Case("IAM: mint an access key", "iam:CreateAccessKey", [(f"arn:aws:iam::{ACCOUNT}:user/agent-harbor/{USER}", GLOBAL)], all3(D)),
        Case("IAM: pass another role", "iam:PassRole", [(f"arn:aws:iam::{ACCOUNT}:role/admin", GLOBAL)], all3(D)),
        Case("IAM: pass another role to EC2", "iam:PassRole",
             [(f"arn:aws:iam::{ACCOUNT}:role/admin", {"iam:PassedToService": "ec2.amazonaws.com", **GLOBAL})], all3(D)),
        # With AdministratorAccess attached only the boundary stands: it must
        # carry the same service condition.
        Case("IAM: pass the guest role to another service", "iam:PassRole",
             [(GUEST_ROLE_ARN, {"iam:PassedToService": "lambda.amazonaws.com", **GLOBAL})], all3(D)),
        Case("IAM: pass the guest role without naming a service", "iam:PassRole", [(GUEST_ROLE_ARN, GLOBAL)], all3(D)),
        Case("Organizations: leave", "organizations:LeaveOrganization", [("*", GLOBAL)], all3(D)),
        Case("STS: assume another role", "sts:AssumeRole", [(f"arn:aws:iam::{ACCOUNT}:role/admin", GLOBAL)], all3(D)),
        Case("disable the reaper", "events:DisableRule",
             [(f"arn:aws:events:us-east-1:{ACCOUNT}:rule/{REAPER}", {})], all3(D)),
        Case("change the budget", "budgets:ModifyBudget",
             [(f"arn:aws:budgets::{ACCOUNT}:budget/{NAME}-sessions", GLOBAL)], all3(D)),
        # --- the budget guard (L4) stops everything that costs ---
        Case("start a stopped managed instance", "ec2:StartInstances", on("instance", MANAGED), all3(A, deny=D)),
    ]


IAM_CASE = "IAM: create a user"
RUN_TAG_CASE = "launch without the run tag"


def evaluate(model: im.IamModel, log: harness.Log, *, drop_boundary: bool = False,
             transform: Optional[Callable[[dict], dict]] = None) -> list[str]:
    """Evaluate every case; return the names of the failing ones as
    "<case> [<variant>]". `transform` rewrites the provisioner's policies
    (the negative control); `drop_boundary` evaluates without it."""
    if transform is not None:
        p = model.principals[PROVISIONER]
        p.inline = [transform(d) for d in p.inline]
        if p.boundary_arn in model.managed:
            model.managed[p.boundary_arn] = transform(model.managed[p.boundary_arn])
    deny_doc = model.managed[f"arn:aws:iam::{ACCOUNT}:policy/agent-harbor/{NAME}-provisioner-deny-create"]
    nodes = {
        "prov": im.node(model, PROVISIONER, drop_boundary=drop_boundary),
        "prov+admin": im.node(model, PROVISIONER, extra_attached=[im.ADMINISTRATOR_ACCESS], drop_boundary=drop_boundary),
        "prov+deny": im.node(model, PROVISIONER, extra_attached=[deny_doc], drop_boundary=drop_boundary),
    }
    failures = []
    for case in cases():
        for variant, expected in case.expect.items():
            got = im.authorized(nodes[variant], case.action, case.resources, region=case.region)
            mark = "ok  " if got == expected else "FAIL"
            log.write(f"{mark} {case.name} [{variant}]: expected {'allow' if expected else 'deny'}, got {'allow' if got else 'deny'}")
            if got != expected:
                failures.append(f"{case.name} [{variant}]")
    return failures


def other_roles_checks(model: im.IamModel, log: harness.Log) -> list[str]:
    """The reaper, the budget action, the user, the guest and the trust
    policies."""
    failures: list[str] = []

    def check(name: str, got: bool, expected: bool) -> None:
        log.write(f"{'ok  ' if got == expected else 'FAIL'} {name}: expected {'allow' if expected else 'deny'}")
        if got != expected:
            failures.append(name)

    reaper = im.node(model, REAPER)
    for kind, action in (
        ("instance", "ec2:TerminateInstances"), ("volume", "ec2:DeleteVolume"), ("snapshot", "ec2:DeleteSnapshot"),
        ("image", "ec2:DeregisterImage"), ("security-group", "ec2:DeleteSecurityGroup"), ("key-pair", "ec2:DeleteKeyPair"),
        ("elastic-ip", "ec2:ReleaseAddress"), ("elastic-ip", "ec2:DisassociateAddress"),
        ("network-interface", "ec2:DeleteNetworkInterface"),
    ):
        check(f"reaper: {action} on a managed {kind}", im.authorized(reaper, action, on(kind, MANAGED)), True)
        check(f"reaper: {action} on an unmanaged {kind}", im.authorized(reaper, action, on(kind, UNMANAGED)), False)
        check(f"reaper: {action} in a disallowed region", im.authorized(reaper, action, on(kind, MANAGED, "eu-central-1"), region="eu-central-1"), False)
    for action in ("ec2:DescribeInstances", "ec2:DescribeVolumes", "ec2:DescribeSnapshots", "ec2:DescribeImages",
                   "ec2:DescribeSecurityGroups", "ec2:DescribeKeyPairs", "ec2:DescribeAddresses", "ec2:DescribeNetworkInterfaces"):
        check(f"reaper: {action}", im.authorized(reaper, action, [("*", {})]), True)
    check("reaper: RunInstances", im.authorized(reaper, "ec2:RunInstances", run_instances()), False)
    check("reaper: CreateTags", im.authorized(reaper, "ec2:CreateTags", tag_call(MANAGED, [f"{P}deadline"])), False)
    check("reaper: iam:PutRolePolicy", im.authorized(reaper, "iam:PutRolePolicy", [(f"arn:aws:iam::{ACCOUNT}:role/x", GLOBAL)]), False)
    check("reaper: publish its metrics", im.authorized(reaper, "cloudwatch:PutMetricData", [("*", {"cloudwatch:namespace": f"AgentHarbor/Reaper/{NAME}"})]), True)
    check("reaper: publish other metrics", im.authorized(reaper, "cloudwatch:PutMetricData", [("*", {"cloudwatch:namespace": "Other"})]), False)

    budget = im.node(model, BUDGET_ACTION)
    prov_arn = f"arn:aws:iam::{ACCOUNT}:role/agent-harbor/{PROVISIONER}"
    deny_arn = f"arn:aws:iam::{ACCOUNT}:policy/agent-harbor/{NAME}-provisioner-deny-create"
    check("budget action: attach the deny policy to the provisioner",
          im.authorized(budget, "iam:AttachRolePolicy", [(prov_arn, {"iam:PolicyARN": deny_arn, **GLOBAL})]), True)
    check("budget action: detach it again (reset)",
          im.authorized(budget, "iam:DetachRolePolicy", [(prov_arn, {"iam:PolicyARN": deny_arn, **GLOBAL})]), True)
    check("budget action: attach AdministratorAccess to the provisioner",
          im.authorized(budget, "iam:AttachRolePolicy", [(prov_arn, {"iam:PolicyARN": "arn:aws:iam::aws:policy/AdministratorAccess", **GLOBAL})]), False)
    check("budget action: attach the deny policy to the reaper",
          im.authorized(budget, "iam:AttachRolePolicy", [(f"arn:aws:iam::{ACCOUNT}:role/agent-harbor/{REAPER}", {"iam:PolicyARN": deny_arn, **GLOBAL})]), False)
    check("budget action: terminate an instance", im.authorized(budget, "ec2:TerminateInstances", on("instance", MANAGED)), False)
    check("budget action: create a user", im.authorized(budget, "iam:CreateUser", [(f"arn:aws:iam::{ACCOUNT}:user/x", GLOBAL)]), False)

    failures += user_checks(model, log, rotation=True)

    # A principal the trust policy does not name, however privileged.
    from principalmapper.common.nodes import Node
    from principalmapper.common.policies import Policy

    stranger_arn = f"arn:aws:iam::{ACCOUNT}:user/someone"
    stranger = Node(stranger_arn, "AIDSTRANGER0001", [Policy(stranger_arn, "admin", im.ADMINISTRATOR_ACCESS)], [], None, None, 0, False, True, None, False, {})
    check("an unnamed administrator: assume the provisioner",
          im.trust_admits(model, PROVISIONER, stranger, "sts:AssumeRole", {"aws:RequestedRegion": "us-east-1"}), False)

    anchor = f"arn:aws:rolesanywhere:us-east-1:{ACCOUNT}:trust-anchor/00000000-0000-0000-0000-000000000000"
    ra_ok = {"aws:SourceArn": anchor, "aws:PrincipalTag/x509Subject/CN": CN}
    for action in ("sts:AssumeRole", "sts:TagSession", "sts:SetSourceIdentity"):
        check(f"Roles Anywhere: {action} with the configured subject",
              im.trust_admits(model, PROVISIONER, "rolesanywhere.amazonaws.com", action, ra_ok), True)
    check("Roles Anywhere: another certificate subject",
          im.trust_admits(model, PROVISIONER, "rolesanywhere.amazonaws.com", "sts:AssumeRole", {**ra_ok, "aws:PrincipalTag/x509Subject/CN": "mallory"}), False)
    check("Roles Anywhere: a trust anchor of another account",
          im.trust_admits(model, PROVISIONER, "rolesanywhere.amazonaws.com", "sts:AssumeRole",
                          {**ra_ok, "aws:SourceArn": anchor.replace(ACCOUNT, OTHER_OWNER)}), False)
    check("Roles Anywhere: no source ARN",
          im.trust_admits(model, PROVISIONER, "rolesanywhere.amazonaws.com", "sts:AssumeRole", {"aws:PrincipalTag/x509Subject/CN": CN}), False)
    check("Lambda: assume the provisioner", im.trust_admits(model, PROVISIONER, "lambda.amazonaws.com", "sts:AssumeRole", {}), False)
    check("Lambda: assume the reaper role", im.trust_admits(model, REAPER, "lambda.amazonaws.com", "sts:AssumeRole", {"aws:SourceAccount": ACCOUNT}), True)
    check("Budgets: assume the budget action role",
          im.trust_admits(model, BUDGET_ACTION, "budgets.amazonaws.com", "sts:AssumeRole", {"aws:SourceAccount": ACCOUNT}), True)
    check("Budgets: assume the budget action role for another account",
          im.trust_admits(model, BUDGET_ACTION, "budgets.amazonaws.com", "sts:AssumeRole", {"aws:SourceAccount": OTHER_OWNER}), False)
    check("EC2: assume the guest role", im.trust_admits(model, GUEST, "ec2.amazonaws.com", "sts:AssumeRole", {}), True)
    check("EC2: assume the provisioner", im.trust_admits(model, PROVISIONER, "ec2.amazonaws.com", "sts:AssumeRole", {}), False)

    guest = im.node(model, GUEST)  # carries the broad policy_json given above
    check("guest (broad policy): read an S3 object", im.authorized(guest, "s3:GetObject", [("arn:aws:s3:::bucket/key", GLOBAL)]), True)
    for name, action, resource in (
        ("assume the provisioner", "sts:AssumeRole", prov_arn),
        ("change IAM", "iam:PutRolePolicy", prov_arn),
        ("change the budget", "budgets:ModifyBudget", f"arn:aws:budgets::{ACCOUNT}:budget/{NAME}-sessions"),
        ("replace the reaper's code", "lambda:UpdateFunctionCode", f"arn:aws:lambda:us-east-1:{ACCOUNT}:function:{REAPER}"),
        ("disable the reaper's schedule", "events:DisableRule", f"arn:aws:events:us-east-1:{ACCOUNT}:rule/{REAPER}"),
        ("delete the alarms", "cloudwatch:DeleteAlarms", f"arn:aws:cloudwatch:us-east-1:{ACCOUNT}:alarm:{NAME}-reaper-failed"),
        ("read billing", "ce:GetCostAndUsage", "*"),
    ):
        check(f"guest (broad policy): {name}", im.authorized(guest, action, [(resource, {})]), False)
    return failures


def user_checks(model: im.IamModel, log: harness.Log, *, rotation: bool) -> list[str]:
    """The key's user (AWC-AREQ2 as amended): sts:AssumeRole into the
    provisioner and nothing else in STS; with `rotation`, exactly the four
    access-key actions on its own ARN and nothing else in IAM; without it,
    none of them. Each case also with AdministratorAccess attached, where
    only the user's boundary stands."""
    failures: list[str] = []
    tag = "rotation on" if rotation else "rotation off"

    def check(name: str, got: bool, expected: bool) -> None:
        log.write(f"{'ok  ' if got == expected else 'FAIL'} {name}: expected {'allow' if expected else 'deny'}")
        if got != expected:
            failures.append(name)

    for label, n in (("user", im.node(model, USER)), ("user+admin", im.node(model, USER, extra_attached=[im.ADMINISTRATOR_ACCESS]))):
        check(f"{label} ({tag}): assume the provisioner",
              im.trust_admits(model, PROVISIONER, n, "sts:AssumeRole", {"aws:RequestedRegion": "us-east-1"}), True)
        check(f"{label} ({tag}): tag its session", im.authorized(n, "sts:TagSession", [(f"arn:aws:iam::{ACCOUNT}:role/agent-harbor/{PROVISIONER}", GLOBAL)]), False)
        check(f"{label} ({tag}): run an instance", im.authorized(n, "ec2:RunInstances", run_instances()), False)
        check(f"{label} ({tag}): assume another role", im.authorized(n, "sts:AssumeRole", [(f"arn:aws:iam::{ACCOUNT}:role/admin", GLOBAL)]), False)
        for action in ROTATION_ACTIONS:
            check(f"{label} ({tag}): {action} on its own user", im.authorized(n, action, [(USER_ARN, GLOBAL)]), rotation)
            check(f"{label} ({tag}): {action} on another user", im.authorized(n, action, [(OTHER_USER_ARN, GLOBAL)]), False)
        for action in USER_FORBIDDEN_IAM:
            check(f"{label} ({tag}): {action} on its own user", im.authorized(n, action, [(USER_ARN, GLOBAL)]), False)
        check(f"{label} ({tag}): create another user", im.authorized(n, "iam:CreateUser", [(f"arn:aws:iam::{ACCOUNT}:user/x", GLOBAL)]), False)
    return failures


def passrole_absent_checks(model: im.IamModel, log: harness.Log) -> list[str]:
    """Without a guest profile, iam:PassRole appears in neither the
    provisioner's policy nor its boundary, and is denied for the would-be
    guest role, even with AdministratorAccess attached."""
    failures: list[str] = []

    def need(name: str, ok: bool) -> None:
        log.write(f"{'ok  ' if ok else 'FAIL'} {name}")
        if not ok:
            failures.append(name)

    prov = model.principal(PROVISIONER)
    docs = list(prov.inline) + [model.managed[prov.boundary_arn]]
    mentions = [st for d in docs for st in (d["Statement"] if isinstance(d["Statement"], list) else [d["Statement"]])
                if any(a.lower().startswith("iam:") for a in ([st.get("Action")] if isinstance(st.get("Action"), str) else st.get("Action") or []))]
    need("no guest profile: no IAM statement in the provisioner's policy or boundary", not mentions)
    for variant, n in (("prov", im.node(model, PROVISIONER)), ("prov+admin", im.node(model, PROVISIONER, extra_attached=[im.ADMINISTRATOR_ACCESS]))):
        need(f"no guest profile: pass the guest role to EC2 denied [{variant}]",
             not im.authorized(n, "iam:PassRole", [(GUEST_ROLE_ARN, {"iam:PassedToService": "ec2.amazonaws.com", **GLOBAL})]))
    return failures


def structure_checks(model: im.IamModel, log: harness.Log) -> list[str]:
    failures = []

    def need(name: str, ok: bool) -> None:
        log.write(f"{'ok  ' if ok else 'FAIL'} {name}")
        if not ok:
            failures.append(name)

    prov = model.principal(PROVISIONER)
    need("the provisioner has the module's boundary", prov.boundary_arn == f"arn:aws:iam::{ACCOUNT}:policy/agent-harbor/{NAME}-provisioner-boundary")
    need("the user has its boundary", model.principal(USER).boundary_arn in model.managed)
    need("the guest has its boundary", model.principal(GUEST).boundary_arn in model.managed)
    need("one budget action", len(model.budget_actions) == 1)
    if model.budget_actions:
        ba = model.budget_actions[0]
        definition = (ba.get("definition") or [{}])[0].get("iam_action_definition") or [{}]
        need("the budget action attaches a policy to exactly the provisioner", definition[0].get("roles") == [PROVISIONER])
        need("the budget action applies an IAM policy automatically",
             ba.get("action_type") == "APPLY_IAM_POLICY" and ba.get("approval_model") == "AUTOMATIC")
        threshold = (ba.get("action_threshold") or [{}])[0]
        need("the budget action fires at 100 percent", threshold.get("action_threshold_type") == "PERCENTAGE" and threshold.get("action_threshold_value") == 100)
    return failures


def evaluator_self_checks(log: harness.Log) -> list[str]:
    """principalmapper's verdict on small policies for every construct the
    module uses, against the documented AWS behaviour. Each line cites the
    rule. Returns the failures."""
    from principalmapper.common.nodes import Node
    from principalmapper.common.policies import Policy

    role = f"arn:aws:iam::{ACCOUNT}:role/r"

    def n(identity: list[dict], boundary: Optional[list[dict]] = None) -> Node:
        doc = lambda sts: {"Version": "2012-10-17", "Statement": sts}  # noqa: E731
        return Node(role, "AROASELFCHECK0001", [Policy(role, "p", doc(identity))], [], {"Version": "2012-10-17", "Statement": []},
                    None, 0, False, False, Policy(role, "b", doc(boundary)) if boundary is not None else None, False, {})

    allow_all = {"Effect": "Allow", "Action": "*", "Resource": "*"}
    failures = []
    checks = [
        # https://docs.aws.amazon.com/IAM/latest/UserGuide/reference_policies_evaluation-logic.html
        ("explicit deny overrides an allow",
         n([allow_all, {"Effect": "Deny", "Action": "ec2:RunInstances", "Resource": "*"}]), "ec2:RunInstances", {}, False),
        ("a boundary without the action denies it", n([allow_all], [{"Effect": "Allow", "Action": "ec2:Describe*", "Resource": "*"}]),
         "ec2:RunInstances", {}, False),
        ("a boundary allow alone grants nothing", n([], [allow_all]), "ec2:RunInstances", {}, False),
        ("identity and boundary both allowing grants", n([allow_all], [allow_all]), "ec2:RunInstances", {}, True),
        # https://docs.aws.amazon.com/IAM/latest/UserGuide/reference_policies_elements_condition_operators.html
        ("StringEquals on a missing key does not match",
         n([{**allow_all, "Condition": {"StringEquals": {"aws:RequestTag/k": "v"}}}]), "ec2:RunInstances", {}, False),
        ("StringNotEquals on a missing key matches (deny applies)",
         n([allow_all, {"Effect": "Deny", "Action": "*", "Resource": "*", "Condition": {"StringNotEquals": {"aws:RequestTag/k": "v"}}}]),
         "ec2:RunInstances", {}, False),
        ("StringNotLike on a missing key matches (deny applies)",
         n([allow_all, {"Effect": "Deny", "Action": "*", "Resource": "*", "Condition": {"StringNotLike": {"aws:RequestTag/k": "?-?"}}}]),
         "ec2:RunInstances", {}, False),
        ("StringNotLike on a matching value does not match",
         n([allow_all, {"Effect": "Deny", "Action": "*", "Resource": "*", "Condition": {"StringNotLike": {"aws:RequestTag/k": "?-?"}}}]),
         "ec2:RunInstances", {"aws:RequestTag/k": "a-b"}, True),
        ("StringLike ? matches one character",
         n([{**allow_all, "Condition": {"StringLike": {"aws:RequestTag/k": "????-??"}}}]), "ec2:RunInstances", {"aws:RequestTag/k": "2026-1"}, False),
        ("Null true matches a missing key",
         n([allow_all, {"Effect": "Deny", "Action": "*", "Resource": "*", "Condition": {"Null": {"aws:RequestTag/k": "true"}}}]),
         "ec2:RunInstances", {}, False),
        ("Null false requires the key",
         n([{**allow_all, "Condition": {"Null": {"aws:RequestTag/k": "false"}}}]), "ec2:RunInstances", {"aws:RequestTag/k": "x"}, True),
        ("NumericGreaterThan on a larger value matches",
         n([allow_all, {"Effect": "Deny", "Action": "*", "Resource": "*", "Condition": {"NumericGreaterThan": {"ec2:VolumeSize": "100"}}}]),
         "ec2:RunInstances", {"ec2:VolumeSize": "101"}, False),
        ("NumericLessThanEquals at the limit matches",
         n([{**allow_all, "Condition": {"NumericLessThanEquals": {"ec2:VolumeSize": "100"}}}]), "ec2:RunInstances", {"ec2:VolumeSize": "100"}, True),
        # https://docs.aws.amazon.com/IAM/latest/UserGuide/reference_policies_condition-single-vs-multi-valued-context-keys.html
        ("ForAnyValue:StringLike matches one of several keys",
         n([allow_all, {"Effect": "Deny", "Action": "*", "Resource": "*", "Condition": {"ForAnyValue:StringLike": {"aws:TagKeys": "ah:*"}}}]),
         "ec2:CreateTags", {"aws:TagKeys": ["team", "ah:deadline"]}, False),
        ("ForAllValues:StringNotLike fails when one key matches",
         n([{**allow_all, "Condition": {"ForAllValues:StringNotLike": {"aws:TagKeys": "ah:*"}}}]),
         "ec2:CreateTags", {"aws:TagKeys": ["team", "ah:deadline"]}, False),
        ("ForAllValues:StringNotLike holds when none matches",
         n([{**allow_all, "Condition": {"ForAllValues:StringNotLike": {"aws:TagKeys": "ah:*"}}}]),
         "ec2:CreateTags", {"aws:TagKeys": ["team", "cost"]}, True),
        ("conditions of one statement are ANDed",
         n([{**allow_all, "Condition": {"StringEquals": {"a": "1"}, "Null": {"b": "false"}}}]), "ec2:RunInstances", {"a": "1"}, False),
        ("Resource ARN wildcards match", n([{"Effect": "Allow", "Action": "ec2:*", "Resource": "arn:aws:ec2:*:*:instance/*"}]),
         "ec2:RunInstances", {}, True),
    ]
    for name, node_, action, ctx, expected in checks:
        resource = "arn:aws:ec2:us-east-1:123456789012:instance/i-1"
        got = im.local_check_authorization_full(node_, action, resource, ctx)
        log.write(f"{'ok  ' if got == expected else 'FAIL'} evaluator: {name}")
        if got != expected:
            failures.append(f"evaluator: {name}")
    return failures


def plan_model(tools: harness.Tools, log: harness.Log, parent: Path, args: dict, mutate=None) -> im.IamModel:
    ws = harness.Workspace(tools, log, parent)
    try:
        if mutate:
            mutate(ws)
        with harness.moto_server() as endpoint:
            ws.write_root(endpoint, args)
            _, plan = ws.plan()
        return im.from_plan(plan, ACCOUNT)
    finally:
        ws.cleanup()


def main() -> int:
    tools = harness.Tools(sys.argv[1] if len(sys.argv) > 1 else None)
    parent = Path(tempfile.mkdtemp(prefix="aws-module-policies-"))
    log = harness.Log(parent / "test_module_policies.log")
    problems: list[str] = []

    try:
        # 0. The evaluator itself.
        failures = evaluator_self_checks(log)
        problems += failures

        # 1. The module as written.
        model = plan_model(tools, log, parent, MODULE_ARGS)
        all_cases = cases()
        must_allow = sum(1 for c in all_cases if c.expect["prov"])
        if must_allow < 10:
            problems.append(f"vacuity guard: only {must_allow} must-allow cases")
        failures = evaluate(model, log) + other_roles_checks(model, log) + structure_checks(model, log)
        problems += failures
        log.write(f"module as written: {len(all_cases)} provisioner cases x 3 variants, {must_allow} must-allow; {len(failures)} failing")

        # 2. Negative control: without the run-tag condition the check must
        # report the untagged create.
        model_nc = plan_model(tools, log, parent, MODULE_ARGS)
        nc_failures = evaluate(model_nc, log, transform=lambda d: im.strip_condition(d, f"/{P}run"))
        log.write(f"negative control (run-tag condition removed): {nc_failures}")
        if not any(f.startswith(RUN_TAG_CASE + " [") for f in nc_failures):
            problems.append("negative control: removing the run-tag condition did not make the untagged-create case fail")

        # 3. Falsifying mutation: the module without the boundary.
        def drop_boundary(ws: harness.Workspace) -> None:
            ws.edit_module("iam.tf", BOUNDARY_LINE, "")

        model_fm = plan_model(tools, log, parent, MODULE_ARGS, mutate=drop_boundary)
        if model_fm.principal(PROVISIONER).boundary_arn is not None:
            problems.append("falsifying mutation: the mutated plan still gives the provisioner a boundary")
        fm_failures = evaluate(model_fm, log)
        log.write(f"falsifying mutation (boundary removed): {fm_failures}")
        if f"{IAM_CASE} [prov+admin]" not in fm_failures:
            problems.append("falsifying mutation: removing the boundary did not turn the IAM-action case red")

        # 4. The second plan: no guest profile, key self-rotation off.
        model_min = plan_model(tools, log, parent, MODULE_ARGS_MINIMAL)
        failures = user_checks(model_min, log, rotation=False) + passrole_absent_checks(model_min, log)
        problems += failures
        log.write(f"no guest profile, rotation off: {len(failures)} failing")

        # 5. Falsifying mutation: the rotation statement on Resource "*".
        def widen_rotation(ws: harness.Workspace) -> None:
            ws.edit_module("policies.tf", ROTATION_RESOURCE_LINE, ROTATION_RESOURCE_LINE.replace("[local.arns.user]", '["*"]'))

        model_wide = plan_model(tools, log, parent, MODULE_ARGS, mutate=widen_rotation)
        wide_failures = user_checks(model_wide, log, rotation=True)
        log.write(f"falsifying mutation (rotation on Resource *): {wide_failures}")
        if not all(f"user (rotation on): {a} on another user" in wide_failures for a in ROTATION_ACTIONS):
            problems.append("falsifying mutation: rotation on Resource * did not turn the other-user cases red")
    except Exception as exc:  # noqa: BLE001 - reported with the log
        problems.append(f"error: {exc!r}")
        import traceback

        log.write(traceback.format_exc())

    if problems:
        print(f"aws_module_policies_pass_the_policy_simulator_checks: FAILED ({len(problems)})")
        for p in problems[:40]:
            print(f"  - {p}")
        print(f"  log: {log.describe()}")
        return 1
    print(f"aws_module_policies_pass_the_policy_simulator_checks: passed "
          f"(evaluator self-checks, {len(cases())} provisioner cases x 3 variants, other roles, "
          f"the IAM exceptions with and without a guest profile and rotation, negative control and both "
          f"falsifying mutations detected; log: {log.path})")
    return 0


if __name__ == "__main__":
    sys.exit(main())
