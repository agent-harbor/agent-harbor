# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
"""The reaper's decisions, as pure functions over plain data.

This module decides *which* resources the reaper deletes and *in what order*.
It performs no I/O, so every decision is unit-tested without an EC2 endpoint
(tests/test_decisions.py); `ah_reaper.ec2` turns EC2 describe responses into
`Resource` values and carries the plan out.

The rules implement layer L3 of the AWS account contract
(specs/Cloud-VM-AWS-Account-Contract.md, AWC-AREQ5, and "Reference module
decisions" there):

* Only a resource tagged `<prefix>managed=true` is ever a candidate. A
  resource in a region the reaper is not configured for is never touched.
* A resource is deleted when `now >= effective_deadline + grace`, where the
  effective deadline is the `<prefix>deadline` tag (UTC RFC 3339), capped at
  `created_at + max_deadline` when the resource kind reports a creation time.
  The cap makes the longest-deadline limit (L5) hold even for a resource
  whose tag asks for more: IAM cannot compare a tag value with the current
  time, so the reaper is where that limit is enforced in the account.
* A managed resource whose deadline tag is missing or unparsable falls back
  to `created_at + max_deadline`; when its kind reports no creation time it is
  reported as unreapable (a metric the module alarms on), never guessed at.
* Deletes run in dependency order (`DELETE_ORDER`): instances first (their
  termination releases volumes, interfaces, addresses and security-group
  references), images before the snapshots that back them, key pairs last.
"""

from __future__ import annotations

import dataclasses
import datetime as dt
import enum
import re
from typing import Iterable, Mapping, Optional, Sequence

# Every kind of resource the AWS adapter creates (AWC-AREQ5 L1), in the order
# the reaper deletes them. The order is a valid dependency order for EC2:
#   * instance        - terminating it detaches its volumes (DeleteOnTermination
#                       ones go with it), its interfaces and its addresses, and
#                       drops its security-group references;
#   * address         - an Elastic IP still associated after that is
#                       disassociated, then released;
#   * image           - deregistered before ...
#   * snapshot        - ... its backing snapshots, which EC2 refuses to delete
#                       while a registered image uses them
#                       (InvalidSnapshot.InUse);
#   * volume          - only `available` volumes can be deleted, so after
#                       instances;
#   * network-interface - only detached interfaces can be deleted;
#   * security-group  - refused (DependencyViolation) while an instance or
#                       interface references it, so after both;
#   * key-pair        - referenced by nothing EC2 tracks; last.
DELETE_ORDER: tuple[str, ...] = (
    "instance",
    "address",
    "image",
    "snapshot",
    "volume",
    "network-interface",
    "security-group",
    "key-pair",
)

# Kinds whose describe response carries a creation time, so the deadline cap
# and the missing-deadline fallback can apply to them.
KINDS_WITH_CREATION_TIME: frozenset[str] = frozenset(
    {"instance", "volume", "snapshot", "image", "key-pair"}
)


class Action(str, enum.Enum):
    """What the reaper does with one resource."""

    DELETE = "delete"
    KEEP = "keep"
    # Managed, but no usable deadline and no creation time to cap it with.
    UNREAPABLE = "unreapable"


@dataclasses.dataclass(frozen=True)
class Policy:
    """The reaper's parameters (the contract's `reaper.*`, `limits.max_deadline`
    and `tags.prefix`)."""

    regions: frozenset[str]
    tag_prefix: str = "ah:"
    grace: dt.timedelta = dt.timedelta(minutes=5)
    max_deadline: dt.timedelta = dt.timedelta(hours=4)

    def __post_init__(self) -> None:
        if not self.regions:
            raise ValueError("the reaper needs at least one region")
        if not self.tag_prefix:
            raise ValueError("the tag prefix must not be empty")
        if self.grace < dt.timedelta(0):
            raise ValueError("the grace period must not be negative")
        if self.max_deadline <= dt.timedelta(0):
            raise ValueError("the longest deadline must be positive")

    @property
    def managed_key(self) -> str:
        return f"{self.tag_prefix}managed"

    @property
    def deadline_key(self) -> str:
        return f"{self.tag_prefix}deadline"

    @property
    def run_key(self) -> str:
        return f"{self.tag_prefix}run"


@dataclasses.dataclass(frozen=True)
class Resource:
    """One EC2 resource, reduced to what the decisions need.

    `created_at` is None for kinds EC2 reports no creation time for
    (addresses, network interfaces, security groups). `depends_on` names the
    ids of other resources this one must be deleted after, beyond the kind
    order (an image's backing snapshots: the snapshot lists the image).
    `terminating` marks an instance already `shutting-down`: nothing to call,
    but its dependents still wait for it.
    """

    kind: str
    resource_id: str
    region: str
    tags: Mapping[str, str]
    created_at: Optional[dt.datetime] = None
    terminating: bool = False
    # Extra facts the executor needs (an address's association id, a
    # snapshot's backing image ids); decisions only read `blocked_by`.
    attributes: Mapping[str, object] = dataclasses.field(default_factory=dict)

    def __post_init__(self) -> None:
        if self.kind not in DELETE_ORDER:
            raise ValueError(f"unknown resource kind {self.kind!r}")
        if self.created_at is not None and self.created_at.tzinfo is None:
            raise ValueError("created_at must be timezone-aware")


@dataclasses.dataclass(frozen=True)
class Decision:
    resource: Resource
    action: Action
    reason: str
    effective_deadline: Optional[dt.datetime] = None


# RFC 3339 date-time (https://www.rfc-editor.org/rfc/rfc3339#section-5.6):
# full-date "T" full-time, with an optional fraction and a "Z" or numeric
# offset. Lower-case "t"/"z" are allowed by the RFC; accept them too.
_RFC3339 = re.compile(
    r"^(\d{4})-(\d{2})-(\d{2})[Tt](\d{2}):(\d{2}):(\d{2})(\.\d+)?([Zz]|[+-]\d{2}:\d{2})$"
)


def parse_deadline(value: Optional[str]) -> Optional[dt.datetime]:
    """Parse a deadline tag (RFC 3339) into an aware UTC datetime, or None
    when it is missing or not a valid RFC 3339 date-time."""
    if value is None:
        return None
    match = _RFC3339.match(value.strip())
    if not match:
        return None
    text = value.strip().replace("t", "T").replace("z", "Z")
    if text.endswith("Z"):
        text = text[:-1] + "+00:00"
    try:
        parsed = dt.datetime.fromisoformat(text)
    except ValueError:
        return None
    if parsed.tzinfo is None:  # pragma: no cover - the regex requires an offset
        return None
    return parsed.astimezone(dt.timezone.utc)


def effective_deadline(resource: Resource, policy: Policy) -> Optional[dt.datetime]:
    """The deadline the reaper enforces: the tag, capped at creation plus the
    longest allowed deadline; the cap alone when the tag is unusable; None
    when neither is known."""
    tagged = parse_deadline(resource.tags.get(policy.deadline_key))
    cap = (
        resource.created_at.astimezone(dt.timezone.utc) + policy.max_deadline
        if resource.created_at is not None
        else None
    )
    if tagged is None:
        return cap
    if cap is None:
        return tagged
    return min(tagged, cap)


def classify(resource: Resource, policy: Policy, now: dt.datetime) -> Decision:
    """Decide what to do with one resource at time `now` (aware)."""
    if now.tzinfo is None:
        raise ValueError("now must be timezone-aware")
    if resource.tags.get(policy.managed_key) != "true":
        return Decision(resource, Action.KEEP, f"not tagged {policy.managed_key}=true")
    if resource.region not in policy.regions:
        return Decision(resource, Action.KEEP, f"region {resource.region} is not reaped")
    deadline = effective_deadline(resource, policy)
    if deadline is None:
        return Decision(
            resource,
            Action.UNREAPABLE,
            f"no valid {policy.deadline_key} tag and no creation time to cap it",
        )
    if now >= deadline + policy.grace:
        return Decision(resource, Action.DELETE, "expired", deadline)
    if now >= deadline:
        return Decision(resource, Action.KEEP, "within grace", deadline)
    return Decision(resource, Action.KEEP, "before deadline", deadline)


def plan(resources: Iterable[Resource], policy: Policy, now: dt.datetime) -> list[Decision]:
    """Classify every resource and order them for execution: deletions in
    `DELETE_ORDER` (stable within a kind, by region then id), then the rest.

    The order of the returned list is the order the executor acts in.
    """
    decisions = [classify(r, policy, now) for r in resources]
    rank = {kind: i for i, kind in enumerate(DELETE_ORDER)}

    def key(d: Decision) -> tuple[int, int, str, str]:
        return (
            0 if d.action is Action.DELETE else 1,
            rank[d.resource.kind],
            d.resource.region,
            d.resource.resource_id,
        )

    return sorted(decisions, key=key)


def deletions(decisions: Sequence[Decision]) -> list[Decision]:
    return [d for d in decisions if d.action is Action.DELETE]
