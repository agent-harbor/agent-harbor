# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
"""The reaper's EC2 side: collect managed resources and carry out a plan.

`collect` turns the EC2 describe responses of one region into
`ah_reaper.decisions.Resource` values; `execute` runs the deletions a plan
chose, in its order. Both take a boto3 EC2 client, so the same code runs in
the Lambda (the real endpoint) and in the tests (a local EC2 emulator).

API references (EC2 API, 2016-11-15):
  https://docs.aws.amazon.com/AWSEC2/latest/APIReference/API_DescribeInstances.html
  https://docs.aws.amazon.com/AWSEC2/latest/APIReference/API_TerminateInstances.html
  https://docs.aws.amazon.com/AWSEC2/latest/APIReference/errors-overview.html
"""

from __future__ import annotations

import dataclasses
import datetime as dt
import time
from typing import Any, Callable, Iterable, Optional, Sequence

from .decisions import Action, Decision, Resource

# Error codes that mean "the resource is already gone": counted as done.
_GONE_CODES = frozenset(
    {
        "InvalidInstanceID.NotFound",
        "InvalidVolume.NotFound",
        "InvalidSnapshot.NotFound",
        "InvalidAMIID.NotFound",
        "InvalidAMIID.Unavailable",
        "InvalidGroup.NotFound",
        "InvalidKeyPair.NotFound",
        "InvalidNetworkInterfaceID.NotFound",
        "InvalidAllocationID.NotFound",
        "InvalidAssociationID.NotFound",
    }
)

# Error codes that mean "not yet": a dependency still holds the resource (an
# instance still shutting down, an image still registered). The next run
# retries; this run reports it as deferred, not failed.
_DEFERRED_CODES = frozenset(
    {
        "DependencyViolation",
        "VolumeInUse",
        "InvalidSnapshot.InUse",
        "InvalidNetworkInterface.InUse",
        "IncorrectState",
        "IncorrectInstanceState",
        "InvalidIPAddress.InUse",
    }
)


@dataclasses.dataclass(frozen=True)
class Outcome:
    """What happened to one resource the plan chose to delete."""

    kind: str
    resource_id: str
    region: str
    # "deleted", "gone" (already absent), "deferred" (retry next run),
    # "failed", or "dry-run".
    result: str
    run: Optional[str] = None
    detail: str = ""

    def as_dict(self) -> dict[str, Any]:
        return dataclasses.asdict(self)


def _tags(raw: Optional[Sequence[dict]]) -> dict[str, str]:
    return {t["Key"]: t.get("Value", "") for t in (raw or [])}


def _aware(value: Any) -> Optional[dt.datetime]:
    """EC2 returns datetimes (botocore parses timestamps) except for
    `Image.CreationDate`, which is an ISO 8601 string."""
    if value is None:
        return None
    if isinstance(value, str):
        text = value[:-1] + "+00:00" if value.endswith("Z") else value
        parsed = dt.datetime.fromisoformat(text)
    else:
        parsed = value
    if parsed.tzinfo is None:
        parsed = parsed.replace(tzinfo=dt.timezone.utc)
    return parsed.astimezone(dt.timezone.utc)


def instance_created_at(inst: dict) -> Optional[dt.datetime]:
    """When an instance was first launched, from its DescribeInstances entry.

    `LaunchTime` is the time of the *most recent* start, so a stop and a
    start would move it forward and, with it, the deadline cap
    (`created_at + max_deadline`). The attachments of the primary network
    interface and of the EBS volumes keep their original `AttachTime`
    across a stop and start; every one of those times is at or after the
    first launch, so the earliest of them and `LaunchTime` is the first
    launch or later, never earlier. Using it can only bring the cap closer
    to where it belongs.
    https://docs.aws.amazon.com/AWSEC2/latest/APIReference/API_Instance.html
    """
    times = [_aware(inst.get("LaunchTime"))]
    for eni in inst.get("NetworkInterfaces") or []:
        times.append(_aware((eni.get("Attachment") or {}).get("AttachTime")))
    for mapping in inst.get("BlockDeviceMappings") or []:
        times.append(_aware((mapping.get("Ebs") or {}).get("AttachTime")))
    known = [t for t in times if t is not None]
    return min(known) if known else None


def _paginate(client: Any, operation: str, key: str, **kwargs: Any) -> Iterable[dict]:
    paginator = client.get_paginator(operation)
    for page in paginator.paginate(**kwargs):
        yield from page.get(key, [])


def collect(client: Any, region: str, tag_prefix: str) -> list[Resource]:
    """Every resource of every kind in `region` tagged `<prefix>managed=true`.

    The tag filter is applied by EC2 (`tag:<key>` filters), and the decisions
    check the tag again, so an endpoint that ignored the filter could not
    make the reaper touch an unmanaged resource.
    """
    managed = [{"Name": f"tag:{tag_prefix}managed", "Values": ["true"]}]
    found: list[Resource] = []

    for reservation in _paginate(client, "describe_instances", "Reservations", Filters=managed):
        for inst in reservation.get("Instances", []):
            state = inst.get("State", {}).get("Name", "")
            if state == "terminated":
                continue
            found.append(
                Resource(
                    "instance",
                    inst["InstanceId"],
                    region,
                    _tags(inst.get("Tags")),
                    instance_created_at(inst),
                    terminating=state == "shutting-down",
                )
            )

    for addr in client.describe_addresses(Filters=managed).get("Addresses", []):
        found.append(
            Resource(
                "address",
                addr["AllocationId"],
                region,
                _tags(addr.get("Tags")),
                None,
                attributes={"association_id": addr.get("AssociationId")},
            )
        )

    for image in client.describe_images(Owners=["self"], Filters=managed).get("Images", []):
        found.append(
            Resource(
                "image",
                image["ImageId"],
                region,
                _tags(image.get("Tags")),
                _aware(image.get("CreationDate")),
            )
        )

    for snap in _paginate(client, "describe_snapshots", "Snapshots", OwnerIds=["self"], Filters=managed):
        found.append(
            Resource(
                "snapshot",
                snap["SnapshotId"],
                region,
                _tags(snap.get("Tags")),
                _aware(snap.get("StartTime")),
            )
        )

    for vol in _paginate(client, "describe_volumes", "Volumes", Filters=managed):
        found.append(
            Resource("volume", vol["VolumeId"], region, _tags(vol.get("Tags")), _aware(vol.get("CreateTime")))
        )

    for eni in _paginate(client, "describe_network_interfaces", "NetworkInterfaces", Filters=managed):
        found.append(
            Resource(
                "network-interface",
                eni["NetworkInterfaceId"],
                region,
                # DescribeNetworkInterfaces names the list TagSet.
                _tags(eni.get("TagSet") or eni.get("Tags")),
                None,
            )
        )

    for group in _paginate(client, "describe_security_groups", "SecurityGroups", Filters=managed):
        found.append(Resource("security-group", group["GroupId"], region, _tags(group.get("Tags")), None))

    for key in client.describe_key_pairs(Filters=managed).get("KeyPairs", []):
        found.append(
            Resource(
                "key-pair",
                key["KeyPairId"],
                region,
                _tags(key.get("Tags")),
                _aware(key.get("CreateTime")),
                attributes={"key_name": key.get("KeyName")},
            )
        )

    return found


def _error_code(exc: Exception) -> Optional[str]:
    response = getattr(exc, "response", None)
    if isinstance(response, dict):
        return response.get("Error", {}).get("Code")
    return None


def _wait_terminated(
    client: Any,
    instance_ids: Sequence[str],
    max_wait: float,
    sleep: Callable[[float], None],
    clock: Callable[[], float],
) -> None:
    """Wait (bounded) until the instances report `terminated`, so their
    volumes, interfaces and security groups can go in this run. A timeout is
    not an error: their dependents are deferred to the next run."""
    if not instance_ids:
        return
    deadline = clock() + max_wait
    pending = set(instance_ids)
    while pending:
        try:
            reservations = client.describe_instances(InstanceIds=sorted(pending))["Reservations"]
        except Exception as exc:  # noqa: BLE001 - classified below
            if _error_code(exc) == "InvalidInstanceID.NotFound":
                return
            raise
        for reservation in reservations:
            for inst in reservation.get("Instances", []):
                if inst.get("State", {}).get("Name") == "terminated":
                    pending.discard(inst["InstanceId"])
        if not pending or clock() >= deadline:
            return
        sleep(min(5.0, max(0.0, deadline - clock())))


def _delete_one(client: Any, resource: Resource) -> None:
    kind, rid = resource.kind, resource.resource_id
    if kind == "address":
        association = resource.attributes.get("association_id")
        if association:
            try:
                client.disassociate_address(AssociationId=association)
            except Exception as exc:  # noqa: BLE001 - classified by the caller
                if _error_code(exc) not in _GONE_CODES:
                    raise
        client.release_address(AllocationId=rid)
    elif kind == "image":
        client.deregister_image(ImageId=rid)
    elif kind == "snapshot":
        client.delete_snapshot(SnapshotId=rid)
    elif kind == "volume":
        client.delete_volume(VolumeId=rid)
    elif kind == "network-interface":
        client.delete_network_interface(NetworkInterfaceId=rid)
    elif kind == "security-group":
        client.delete_security_group(GroupId=rid)
    elif kind == "key-pair":
        # By name: DeleteKeyPair takes either, the key pair's IAM ARN is
        # key-pair/<name>, and Moto 5.1 ignores a delete by KeyPairId.
        name = resource.attributes.get("key_name")
        if name:
            client.delete_key_pair(KeyName=name)
        else:
            client.delete_key_pair(KeyPairId=rid)
    else:  # pragma: no cover - instances are terminated in a batch
        raise ValueError(f"no delete for kind {kind!r}")


def execute(
    client: Any,
    decisions: Sequence[Decision],
    *,
    run_key: str,
    dry_run: bool = False,
    max_wait_seconds: float = 300.0,
    sleep: Callable[[float], None] = time.sleep,
    clock: Callable[[], float] = time.monotonic,
) -> list[Outcome]:
    """Carry out the deletions of a plan for one region's client, in order.

    `decisions` must come from `ah_reaper.decisions.plan` (already ordered);
    entries that are not `Action.DELETE` are ignored. Instances are
    terminated in one call, then waited for (at most `max_wait_seconds`)
    before any dependent kind is deleted.
    """
    outcomes: list[Outcome] = []
    chosen = [d for d in decisions if d.action is Action.DELETE]

    def record(resource: Resource, result: str, detail: str = "") -> None:
        outcomes.append(
            Outcome(
                resource.kind,
                resource.resource_id,
                resource.region,
                result,
                resource.tags.get(run_key),
                detail,
            )
        )

    instances = [d.resource for d in chosen if d.resource.kind == "instance"]
    to_terminate = [r for r in instances if not r.terminating]
    if dry_run:
        for d in chosen:
            record(d.resource, "dry-run")
        return outcomes

    if to_terminate:
        try:
            client.terminate_instances(InstanceIds=[r.resource_id for r in to_terminate])
            for r in to_terminate:
                record(r, "deleted")
        except Exception as exc:  # noqa: BLE001 - one bad id must not stop the rest
            code = _error_code(exc)
            if code in _GONE_CODES:
                # Retry one by one so a single vanished id does not hide
                # the others.
                for r in to_terminate:
                    try:
                        client.terminate_instances(InstanceIds=[r.resource_id])
                        record(r, "deleted")
                    except Exception as inner:  # noqa: BLE001
                        inner_code = _error_code(inner)
                        record(r, "gone" if inner_code in _GONE_CODES else "failed", inner_code or str(inner))
            else:
                for r in to_terminate:
                    record(r, "failed", code or str(exc))
    for r in instances:
        if r.terminating:
            record(r, "deferred", "already shutting down")
    _wait_terminated(client, [r.resource_id for r in instances], max_wait_seconds, sleep, clock)

    for d in chosen:
        resource = d.resource
        if resource.kind == "instance":
            continue
        try:
            _delete_one(client, resource)
            record(resource, "deleted")
        except Exception as exc:  # noqa: BLE001 - classified, and the run goes on
            code = _error_code(exc)
            if code in _GONE_CODES:
                record(resource, "gone", code)
            elif code in _DEFERRED_CODES:
                record(resource, "deferred", code)
            else:
                record(resource, "failed", code or repr(exc))
    return outcomes
