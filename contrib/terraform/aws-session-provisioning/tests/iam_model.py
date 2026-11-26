# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
"""The module's IAM principals and policies as Terraform renders them, read
from a plan's JSON, and evaluated with principalmapper's local policy
simulation.

Policies are taken from the plan (`resource_changes[].change.after`), never
from the module's source: what is evaluated is exactly what `terraform
apply` would send to IAM. Every policy the module renders is known at plan
time (locals.tf builds ARNs from names for that reason); an unknown policy
is an error here, not a skipped check.

Evaluation follows the AWS policy evaluation logic
(https://docs.aws.amazon.com/IAM/latest/UserGuide/reference_policies_evaluation-logic.html):
explicit deny in any policy, then the permission boundary and the session
policy must allow, then an identity (or, for AssumeRole, the trust) policy
must allow. principalmapper's `local_check_authorization_full` implements
that order (principalmapper/querying/query_interface.py).

A request is a list of (resource ARN, condition context) pairs, all of
which must be authorized, because that is how EC2 authorizes a request that
touches several resources (RunInstances authorizes the instance, its
volumes and interfaces, the image, the subnet, the security groups and the
key pair, each with the condition keys that apply to that resource type:
https://docs.aws.amazon.com/AWSEC2/latest/UserGuide/ExamplePolicies_EC2.html#iam-example-runinstances).
"""

from __future__ import annotations

import copy
import dataclasses
import json
from typing import Any, Optional, Sequence

from principalmapper.common.nodes import Node
from principalmapper.common.policies import Policy
from principalmapper.querying import local_policy_simulation as lps
from principalmapper.querying.query_interface import local_check_authorization_full

# AWS's AdministratorAccess managed policy document
# (arn:aws:iam::aws:policy/AdministratorAccess), used to stand for "any policy
# attached later".
ADMINISTRATOR_ACCESS = {"Version": "2012-10-17", "Statement": [{"Effect": "Allow", "Action": "*", "Resource": "*"}]}


class ModelError(AssertionError):
    pass


@dataclasses.dataclass
class Principal:
    arn: str
    kind: str  # "role" or "user"
    inline: list[dict]
    boundary_arn: Optional[str]
    trust: Optional[dict] = None


@dataclasses.dataclass
class IamModel:
    account_id: str
    principals: dict[str, Principal]  # by name
    managed: dict[str, dict]  # policy ARN -> document
    budget_actions: list[dict]

    def principal(self, name: str) -> Principal:
        if name not in self.principals:
            raise ModelError(f"the plan creates no IAM principal named {name!r} (has {sorted(self.principals)})")
        return self.principals[name]


def _doc(value: Any, where: str) -> dict:
    if value is None:
        raise ModelError(f"{where} is unknown at plan time; every policy must be known so it can be checked")
    return json.loads(value)


def from_plan(plan: dict, account_id: str, partition: str = "aws") -> IamModel:
    roles: dict[str, Principal] = {}
    users: dict[str, Principal] = {}
    managed: dict[str, dict] = {}
    inline_role: list[tuple[str, dict]] = []
    inline_user: list[tuple[str, dict]] = []
    budget_actions: list[dict] = []
    iam = f"arn:{partition}:iam::{account_id}:"

    for rc in plan.get("resource_changes", []):
        if rc.get("mode") != "managed" or "create" not in rc["change"]["actions"]:
            continue
        after = rc["change"]["after"] or {}
        where = rc["address"]
        t = rc["type"]
        if t == "aws_iam_role":
            roles[after["name"]] = Principal(
                f"{iam}role{after['path']}{after['name']}",
                "role",
                [],
                after.get("permissions_boundary"),
                _doc(after.get("assume_role_policy"), f"{where}.assume_role_policy"),
            )
        elif t == "aws_iam_user":
            users[after["name"]] = Principal(f"{iam}user{after['path']}{after['name']}", "user", [], after.get("permissions_boundary"))
        elif t == "aws_iam_policy":
            managed[f"{iam}policy{after['path']}{after['name']}"] = _doc(after.get("policy"), f"{where}.policy")
        elif t == "aws_iam_role_policy":
            if after.get("role") is None:
                raise ModelError(f"{where}.role is unknown at plan time")
            inline_role.append((after["role"], _doc(after.get("policy"), f"{where}.policy")))
        elif t == "aws_iam_user_policy":
            inline_user.append((after["user"], _doc(after.get("policy"), f"{where}.policy")))
        elif t == "aws_iam_role_policy_attachment":
            raise ModelError(f"{where}: the module attaches no managed policy with Terraform; update iam_model.py if it starts to")
        elif t == "aws_budgets_budget_action":
            budget_actions.append(after)

    for name, doc in inline_role:
        if name not in roles:
            raise ModelError(f"inline policy for unknown role {name}")
        roles[name].inline.append(doc)
    for name, doc in inline_user:
        if name not in users:
            raise ModelError(f"inline policy for unknown user {name}")
        users[name].inline.append(doc)
    principals = {**roles, **users}
    return IamModel(account_id, principals, managed, budget_actions)


def node(model: IamModel, name: str, *, extra_attached: Sequence[dict] = (), drop_boundary: bool = False) -> Node:
    """A principalmapper Node for one of the module's principals, optionally
    with further policies attached (as an operator might later attach
    them) and optionally without its boundary."""
    p = model.principal(name)
    policies = [Policy(p.arn, f"inline-{i}", copy.deepcopy(d)) for i, d in enumerate(p.inline)]
    policies += [Policy(p.arn, f"attached-{i}", copy.deepcopy(d)) for i, d in enumerate(extra_attached)]
    boundary = None
    if p.boundary_arn and not drop_boundary:
        if p.boundary_arn not in model.managed:
            raise ModelError(f"{name}'s boundary {p.boundary_arn} is not a policy this plan creates")
        boundary = Policy(p.boundary_arn, "boundary", copy.deepcopy(model.managed[p.boundary_arn]))
    return Node(
        p.arn,
        f"AID{abs(hash(p.arn)) % 10**12:012d}",
        policies,
        [],
        copy.deepcopy(p.trust) if p.kind == "role" else None,
        None,
        0,
        False,
        False,
        boundary,
        False,
        {},
    )


def authorized(principal: Node, action: str, resources: Sequence[tuple[str, dict]], *, region: str = "us-east-1") -> bool:
    """True when every (resource, context) of the request is authorized.
    `aws:RequestedRegion` is set for every resource unless the context sets
    it (an empty string removes it, for a global service)."""
    if not resources:
        raise ValueError("a request needs at least one resource")
    for arn, context in resources:
        ctx = {"aws:RequestedRegion": region, **context}
        ctx = {k: v for k, v in ctx.items() if v != ""}
        if not local_check_authorization_full(principal, action, arn, ctx):
            return False
    return True


def trust_admits(model: IamModel, role: str, caller: Any, action: str, context: dict) -> bool:
    """Whether the role's trust policy admits `caller` (a Node, or a service
    principal name) for `action`. For a Node, the caller's own policies and
    boundary count too (AssumeRole is authorized by both sides)."""
    p = model.principal(role)
    if isinstance(caller, Node):
        return local_check_authorization_full(caller, action, p.arn, context, p.trust, model.account_id)
    result = lps.resource_policy_authorization(caller, model.account_id, p.trust, action, p.arn, context)
    return result == lps.ResourcePolicyEvalResult.SERVICE_MATCH


def strip_condition(doc: dict, key_suffix: str) -> dict:
    """A copy of `doc` without the requirement a condition on a key ending
    with `key_suffix` expresses. In an Allow statement the condition is
    removed (the grant no longer requires it); a Deny statement holding such
    a condition is removed whole (it existed only to deny requests lacking
    it, and without its condition it would deny everything instead). Used
    by the negative control: the same check against a policy without the
    tag condition."""
    out = copy.deepcopy(doc)
    statements = out["Statement"] if isinstance(out["Statement"], list) else [out["Statement"]]
    kept = []
    for st in statements:
        cond = st.get("Condition") or {}
        touched = any(key.endswith(key_suffix) for op in cond for key in cond[op])
        if touched and st.get("Effect") == "Deny":
            continue
        for op in list(cond):
            for key in list(cond[op]):
                if key.endswith(key_suffix):
                    del cond[op][key]
            if not cond[op]:
                del cond[op]
        if "Condition" in st and not st["Condition"]:
            del st["Condition"]
        kept.append(st)
    out["Statement"] = kept
    return out
