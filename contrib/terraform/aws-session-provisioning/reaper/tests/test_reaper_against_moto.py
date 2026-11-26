#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
"""AWP4 aws_reaper_deletes_exactly_the_expired_managed_resources and
aws_reaper_caps_every_deadline_at_creation_plus_the_longest_deadline.

The reaper's code (ah_reaper, the package the module deploys as the Lambda)
runs against a local EC2 API holding one resource of every kind (instance,
address, image, snapshot, volume, network interface, security group, key
pair) in every class:

  expired        managed, deadline an hour ago              -> deleted
  within-grace   managed, deadline two minutes ago (grace 5) -> kept
  unexpired      managed, deadline in an hour                -> kept
  unmanaged      <prefix>managed=false, deadline long gone    -> kept
  over-cap       managed, deadline in 30 days                 -> kept now;
                 deleted once creation + limits.max_deadline + grace passes,
                 for the kinds EC2 reports a creation time for
  other-region   managed and expired, in a region the reaper is not
                 configured for                               -> kept

The expired class's resources depend on each other the way a session's do
(the instance uses the run's security group and key pair, the address is
associated with the instance, the image is registered from the snapshot,
the interface is in the security group), so the delete order matters, and
the order of the calls the reaper made is asserted: every termination
before any volume, interface, security group or address delete; an image
deregistered before its snapshot is deleted; an address disassociated
before it is released.

Mocks (allowed_mocks): the EC2 API is Moto's server (moto 5), an AWS API
emulator, on loopback in this process. A real account cannot be used before
the contract's local checks pass (AWC-AREQ10) and would cost money.
LocalStack was considered: its EC2 emulation is Moto's, and it needs a
container runtime this check should not depend on. The boto3 clients, the
HTTP and the reaper code are real; the calls are observed through botocore's
own event hooks (`before-parameter-build.ec2.*`), not by replacing anything.
Three gaps of Moto 5.1 are known and covered otherwise: it ignores a
DeleteKeyPair by KeyPairId (the reaper deletes by KeyName, which EC2 also
accepts), it ignores RegisterImage's
TagSpecifications (the setup tags the image with CreateTags), and it lets a
snapshot that backs a registered image be deleted, where EC2 refuses with
InvalidSnapshot.InUse, so the image-before-snapshot order is proven by the
recorded call order rather than by the emulator refusing. The clock
is passed in as `now` (the reaper takes it as a parameter), because the
system clock is non-deterministic and the cap phase needs a time hours
ahead; Moto stamps creation times with the real clock.

Vacuity guard (automated): before the first run the emulator's state is
asserted to hold one resource of every kind in every class.
Negative control (automated): a second run at the same time deletes nothing
and makes no mutating call.
Falsifying mutation (automated): a copy of ah_reaper whose decision ignores
the grace period is run through the same scenario in a child process, and
the scenario must report the within-grace resources as deleted.

The deadline cap (aws_reaper_caps_every_deadline_at_creation_plus_the_longest_deadline).
IAM cannot deny a deadline later than now plus limits.max_deadline (an
inherent limit, asserted in tests/test_module_policies.py), so the reaper
enforces it: a resource expires at the earlier of its deadline tag and its
creation time plus limits.max_deadline (specs/Cloud-VM-AWS-Account-Contract.md,
"Reference module decisions", confirmed by the manager 2026-11-25). The
over-cap class carries a deadline tag 30 days ahead. Its instance is stopped
and started before the reaper runs, and its LaunchTime is moved two hours
past its first launch, as EC2 does on a start
(https://docs.aws.amazon.com/AWSEC2/latest/APIReference/API_Instance.html:
LaunchTime is when the instance was last launched): Moto 5.1 leaves
LaunchTime unchanged on a start, so the test sets it in Moto's in-process
backend, the one place it writes to the emulator other than through the
EC2 API. The creation time of each over-cap resource is read from the
emulator independently of the reaper (an instance's first launch is its
primary interface's AttachTime, which a start does not move).
  Vacuity guard: the over-cap resources of every kind are present, their
    deadline tag lies beyond creation plus the cap, and the instance's
    LaunchTime reads two hours after its first launch.
  Negative control: a reaper run one second before the earliest of their
    creation times plus limits.max_deadline plus the grace keeps every one
    of them (and so does every earlier time: creation + cap - e among them).
  Then the handler, at exactly the latest of their creation times plus
    limits.max_deadline plus the grace, deletes every over-cap resource of a
    kind that reports a creation time, the instance included, and keeps the
    kinds that report none (they wait for their own tag).
  Falsifying mutations: a copy of ah_reaper that ignores the cap (uses the
    tag alone), and one that takes an instance's creation time from
    LaunchTime alone, each run through the same scenario in a child process,
    must report over-cap resources (the instance, for the second) surviving.
    The grace mutation above must also trip the cap's negative control,
    which shows that control can fail.

Also covered: the Lambda handler (lambda_handler) with its environment, its
JSON report and its CloudWatch metrics, against the same emulator, and its
dry-run mode.

Usage: reaper/tests/run (through contrib/terraform/aws-session-provisioning/tests/run.sh reaper)
"""

from __future__ import annotations

import datetime as dt
import importlib
import json
import os
import shutil
import subprocess
import sys
import tempfile
from pathlib import Path

HERE = Path(__file__).resolve().parent
REAPER_ROOT = HERE.parent

KINDS = ("instance", "address", "image", "snapshot", "volume", "network-interface", "security-group", "key-pair")
CLASSES = ("expired", "within-grace", "unexpired", "unmanaged", "over-cap", "other-region")
HOME = "us-east-1"
OTHER = "eu-west-1"
REAPED_REGIONS = frozenset({HOME, "us-west-2"})
P = "ah:"
GRACE = dt.timedelta(minutes=5)
MAX_DEADLINE = dt.timedelta(hours=4)
MUTATING = {
    "TerminateInstances", "DisassociateAddress", "ReleaseAddress", "DeregisterImage", "DeleteSnapshot", "DeleteVolume",
    "DeleteNetworkInterface", "DeleteSecurityGroup", "DeleteKeyPair", "CreateTags", "DeleteTags",
}


def iso(t: dt.datetime) -> str:
    return t.astimezone(dt.timezone.utc).strftime("%Y-%m-%dT%H:%M:%SZ")


def class_tags(cls: str, now: dt.datetime) -> dict[str, str]:
    deadline = {
        "expired": now - dt.timedelta(hours=1),
        "within-grace": now - dt.timedelta(minutes=2),
        "unexpired": now + dt.timedelta(hours=1),
        "unmanaged": now - dt.timedelta(days=3),
        "over-cap": now + dt.timedelta(days=30),
        "other-region": now - dt.timedelta(hours=1),
    }[cls]
    return {
        f"{P}managed": "false" if cls == "unmanaged" else "true",
        f"{P}run": f"run-{cls}",
        f"{P}session": f"sess-{cls}",
        f"{P}deadline": iso(deadline),
        f"{P}owner": "arn:aws:sts::123456789012:assumed-role/agent-harbor-provisioner/test",
        "test:class": cls,
    }


def spec(resource_type: str, tags: dict[str, str]) -> list[dict]:
    return [{"ResourceType": resource_type, "Tags": [{"Key": k, "Value": v} for k, v in tags.items()]}]


def populate(clients: dict, now: dt.datetime) -> dict[str, dict[str, str]]:
    """Create one resource of every kind per class; return class -> kind -> id."""
    ids: dict[str, dict[str, str]] = {}
    for cls in CLASSES:
        ec2 = clients[OTHER if cls == "other-region" else HOME]
        tags = class_tags(cls, now)
        vpc = ec2.describe_vpcs(Filters=[{"Name": "is-default", "Values": ["true"]}])["Vpcs"][0]["VpcId"]
        subnet = ec2.describe_subnets(Filters=[{"Name": "vpc-id", "Values": [vpc]}])["Subnets"][0]
        ami = ec2.describe_images(Owners=["amazon"])["Images"][0]["ImageId"]
        r: dict[str, str] = {}
        r["security-group"] = ec2.create_security_group(
            GroupName=f"ah-{cls}", Description="test", VpcId=vpc, TagSpecifications=spec("security-group", tags))["GroupId"]
        r["key-pair"] = ec2.create_key_pair(KeyName=f"ah-{cls}", TagSpecifications=spec("key-pair", tags))["KeyPairId"]
        r["instance"] = ec2.run_instances(
            ImageId=ami, InstanceType="t3.small", MinCount=1, MaxCount=1, SubnetId=subnet["SubnetId"],
            SecurityGroupIds=[r["security-group"]], KeyName=f"ah-{cls}", InstanceInitiatedShutdownBehavior="terminate",
            TagSpecifications=spec("instance", tags))["Instances"][0]["InstanceId"]
        r["volume"] = ec2.create_volume(AvailabilityZone=subnet["AvailabilityZone"], Size=8, TagSpecifications=spec("volume", tags))["VolumeId"]
        r["snapshot"] = ec2.create_snapshot(VolumeId=r["volume"], TagSpecifications=spec("snapshot", tags))["SnapshotId"]
        r["image"] = ec2.register_image(
            Name=f"ah-{cls}", RootDeviceName="/dev/sda1",
            BlockDeviceMappings=[{"DeviceName": "/dev/sda1", "Ebs": {"SnapshotId": r["snapshot"]}}],
            TagSpecifications=spec("image", tags))["ImageId"]
        # Moto 5.1 ignores RegisterImage's TagSpecifications (EC2 honours
        # them), so the setup tags the image itself.
        ec2.create_tags(Resources=[r["image"]], Tags=spec("image", tags)[0]["Tags"])
        r["network-interface"] = ec2.create_network_interface(
            SubnetId=subnet["SubnetId"], Groups=[r["security-group"]], TagSpecifications=spec("network-interface", tags))["NetworkInterface"]["NetworkInterfaceId"]
        r["address"] = ec2.allocate_address(Domain="vpc", TagSpecifications=spec("elastic-ip", tags))["AllocationId"]
        ec2.associate_address(AllocationId=r["address"], InstanceId=r["instance"])
        ids[cls] = r
    return ids


MOTO_ACCOUNT = "123456789012"  # Moto's default account
RESTART_AFTER = dt.timedelta(hours=2)
WITH_CREATION_TIME = ("instance", "volume", "snapshot", "image", "key-pair")


def _utc(value) -> dt.datetime:
    if isinstance(value, str):
        value = dt.datetime.fromisoformat(value.replace("Z", "+00:00"))
    return value if value.tzinfo else value.replace(tzinfo=dt.timezone.utc)


def over_cap_creation_times(ec2, ids: dict[str, str]) -> dict[str, dt.datetime]:
    """The creation time of each over-cap resource of a kind EC2 reports one
    for, read straight from the emulator (not through ah_reaper): an
    instance's first launch is its primary interface's AttachTime."""
    inst = ec2.describe_instances(InstanceIds=[ids["instance"]])["Reservations"][0]["Instances"][0]
    primary = [n for n in inst["NetworkInterfaces"] if n["Attachment"]["DeviceIndex"] == 0][0]
    return {
        "instance": _utc(primary["Attachment"]["AttachTime"]),
        "volume": _utc(ec2.describe_volumes(VolumeIds=[ids["volume"]])["Volumes"][0]["CreateTime"]),
        "snapshot": _utc(ec2.describe_snapshots(SnapshotIds=[ids["snapshot"]])["Snapshots"][0]["StartTime"]),
        "image": _utc(ec2.describe_images(ImageIds=[ids["image"]])["Images"][0]["CreationDate"]),
        "key-pair": _utc(ec2.describe_key_pairs(KeyPairIds=[ids["key-pair"]])["KeyPairs"][0]["CreateTime"]),
    }


def cap_vacuity_failures(ec2, ids: dict[str, str], created: dict[str, dt.datetime]) -> list[str]:
    failures = []
    if set(created) != set(WITH_CREATION_TIME):
        failures.append(f"cap vacuity guard: creation times for {sorted(created)}")
    inst = ec2.describe_instances(InstanceIds=[ids["instance"]])["Reservations"][0]["Instances"][0]
    if _utc(inst["LaunchTime"]) - created["instance"] < RESTART_AFTER:
        failures.append(f"cap vacuity guard: the restarted instance's LaunchTime {inst['LaunchTime']} is not after its first launch {created['instance']}")
    if inst["State"]["Name"] != "running":
        failures.append(f"cap vacuity guard: the restarted instance is {inst['State']['Name']}")
    tag = {t["Key"]: t["Value"] for t in inst.get("Tags", [])}.get(f"{P}deadline", "")
    if not tag or _utc(tag) <= max(created.values()) + MAX_DEADLINE + GRACE:
        failures.append(f"cap vacuity guard: the over-cap deadline tag {tag!r} is not beyond the cap")
    return failures


def present(clients: dict, cls: str) -> dict[str, list[str]]:
    """What the emulator holds for one class, by kind (instances that are
    not terminated), read independently of the reaper's code."""
    ec2 = clients[OTHER if cls == "other-region" else HOME]
    f = [{"Name": "tag:test:class", "Values": [cls]}]
    out = {k: [] for k in KINDS}
    for res in ec2.describe_instances(Filters=f)["Reservations"]:
        out["instance"] += [i["InstanceId"] for i in res["Instances"] if i["State"]["Name"] != "terminated"]
    out["address"] = [a["AllocationId"] for a in ec2.describe_addresses(Filters=f)["Addresses"]]
    out["image"] = [i["ImageId"] for i in ec2.describe_images(Owners=["self"], Filters=f)["Images"]]
    out["snapshot"] = [s["SnapshotId"] for s in ec2.describe_snapshots(OwnerIds=["self"], Filters=f)["Snapshots"]]
    out["volume"] = [v["VolumeId"] for v in ec2.describe_volumes(Filters=f)["Volumes"]]
    out["network-interface"] = [n["NetworkInterfaceId"] for n in ec2.describe_network_interfaces(Filters=f)["NetworkInterfaces"]]
    out["security-group"] = [g["GroupId"] for g in ec2.describe_security_groups(Filters=f)["SecurityGroups"]]
    out["key-pair"] = [k["KeyPairId"] for k in ec2.describe_key_pairs(Filters=f)["KeyPairs"]]
    return out


class Recorder:
    """Records each EC2 operation a client makes, with its API parameters,
    from botocore's before-parameter-build event
    (https://boto3.amazonaws.com/v1/documentation/api/latest/guide/events.html)."""

    def __init__(self) -> None:
        self.calls: list[tuple[str, dict]] = []

    def attach(self, client) -> None:
        client.meta.events.register("before-parameter-build.ec2.*", self._record)

    def _record(self, params, model, **_kwargs) -> None:
        self.calls.append((model.name, dict(params)))

    def mutating(self) -> list[tuple[str, dict]]:
        return [c for c in self.calls if c[0] in MUTATING]


def order_failures(calls: list[tuple[str, dict]], ids: dict[str, str]) -> list[str]:
    names = [c[0] for c in calls]
    failures = []
    if "TerminateInstances" not in names:
        return ["no TerminateInstances call"]
    t = names.index("TerminateInstances")
    for op in ("DeleteVolume", "DeleteNetworkInterface", "DeleteSecurityGroup", "ReleaseAddress", "DisassociateAddress"):
        for i, n in enumerate(names):
            if n == op and i < t:
                failures.append(f"{op} before TerminateInstances")
    def first(op: str, key: str, value: str) -> int:
        for i, (n, p) in enumerate(calls):
            if n == op and p.get(key) == value:
                return i
        return -1
    dereg, delsnap = first("DeregisterImage", "ImageId", ids["image"]), first("DeleteSnapshot", "SnapshotId", ids["snapshot"])
    if dereg < 0 or delsnap < 0 or dereg > delsnap:
        failures.append(f"image {ids['image']} not deregistered before its snapshot was deleted ({dereg}, {delsnap})")
    if "DisassociateAddress" not in names or names.index("DisassociateAddress") > first("ReleaseAddress", "AllocationId", ids["address"]):
        failures.append("address not disassociated before release")
    return failures


def scenario(reaper_root: Path) -> list[str]:
    """The whole scenario with the reaper package found under `reaper_root`.
    Returns the failures (empty when every assertion holds)."""
    sys.path.insert(0, str(reaper_root))
    for name in [m for m in sys.modules if m == "ah_reaper" or m.startswith("ah_reaper.")]:
        del sys.modules[name]
    dec = importlib.import_module("ah_reaper.decisions")
    reaper = importlib.import_module("ah_reaper.reaper")
    handler = importlib.import_module("ah_reaper.handler")

    import logging

    import boto3
    from moto.server import ThreadedMotoServer

    logging.getLogger("werkzeug").setLevel(logging.ERROR)
    server = ThreadedMotoServer(ip_address="127.0.0.1", port=0, verbose=False)
    server.start()
    host, port = server.get_host_and_port()
    endpoint = f"http://{host}:{port}"
    failures: list[str] = []
    try:
        def client(region: str):
            return boto3.client("ec2", region_name=region, endpoint_url=endpoint)

        clients = {r: client(r) for r in (HOME, OTHER, "us-west-2")}
        now = dt.datetime.now(dt.timezone.utc).replace(microsecond=0)
        ids = populate(clients, now)

        # Vacuity guard.
        for cls in CLASSES:
            got = present(clients, cls)
            for kind in KINDS:
                if got[kind] != [ids[cls][kind]]:
                    failures.append(f"vacuity guard: class {cls} kind {kind}: emulator holds {got[kind]}, expected [{ids[cls][kind]}]")
        if failures:
            return failures

        # The over-cap instance is stopped and started, and EC2 moves its
        # LaunchTime to the start (Moto does not, see the module docstring).
        home = clients[HOME]
        over_cap_instance = ids["over-cap"]["instance"]
        home.stop_instances(InstanceIds=[over_cap_instance])
        home.start_instances(InstanceIds=[over_cap_instance])
        from moto.backends import get_backend

        backend_instance = get_backend("ec2")[MOTO_ACCOUNT][HOME].get_instance(over_cap_instance)
        backend_instance.launch_time = backend_instance.launch_time + RESTART_AFTER
        created = over_cap_creation_times(home, ids["over-cap"])
        cap_failures = cap_vacuity_failures(home, ids["over-cap"], created)
        if cap_failures:
            return cap_failures
        earliest, latest = min(created.values()), max(created.values())

        policy = dec.Policy(regions=REAPED_REGIONS, tag_prefix=P, grace=GRACE, max_deadline=MAX_DEADLINE)
        rec = Recorder()

        def recorded(region: str):
            c = client(region)
            rec.attach(c)
            return c

        # Run 1.
        report = reaper.reap(policy, recorded, now, max_wait_seconds=30, sleep=lambda s: None)
        for cls in CLASSES:
            got = present(clients, cls)
            for kind in KINDS:
                if cls == "expired":
                    if got[kind]:
                        failures.append(f"expired {kind} {ids[cls][kind]} survived the reaper")
                elif got[kind] != [ids[cls][kind]]:
                    failures.append(f"{cls} {kind} {ids[cls][kind]} was deleted")
        deleted = {(o.kind, o.resource_id) for o in report.outcomes if o.result == "deleted"}
        expected = {(k, ids["expired"][k]) for k in KINDS}
        if deleted != expected:
            failures.append(f"report: deleted {sorted(deleted - expected)} beyond, missing {sorted(expected - deleted)}")
        bad = [o.as_dict() for o in report.outcomes if o.result not in ("deleted",)]
        if bad or report.errors or report.unreapable:
            failures.append(f"report: unexpected outcomes {bad}, errors {report.errors}, unreapable {report.unreapable}")
        failures += order_failures(rec.mutating(), ids["expired"])
        if any(c[0] in ("CreateTags", "DeleteTags") for c in rec.calls):
            failures.append("the reaper tagged or untagged something")
        touched = {p.get("InstanceIds", [None])[0] for n, p in rec.calls if n == "TerminateInstances"}
        if touched != {ids["expired"]["instance"]}:
            failures.append(f"terminated {touched}")

        # Negative control: a second run deletes nothing more.
        rec.calls.clear()
        report2 = reaper.reap(policy, recorded, now, max_wait_seconds=30, sleep=lambda s: None)
        if report2.outcomes or rec.mutating():
            failures.append(f"negative control: the second run acted: {[o.as_dict() for o in report2.outcomes]} {rec.mutating()}")

        # The cap's negative control: just before the earliest over-cap
        # resource reaches creation + max_deadline + grace, every over-cap
        # resource stays. (This run may delete the within-grace and
        # unexpired classes, whose deadlines have passed by then; they are
        # asserted gone below.)
        just_before = earliest + MAX_DEADLINE + GRACE - dt.timedelta(seconds=1)
        reaper.reap(policy, recorded, just_before, max_wait_seconds=0, sleep=lambda s: None)
        got = present(clients, "over-cap")
        failures += [f"cap negative control: over-cap {k} deleted before creation + max_deadline + grace" for k in KINDS
                     if got[k] != [ids["over-cap"][k]]]

        # The deadline cap, through the Lambda handler: at exactly the latest
        # creation + max_deadline + grace, the over-cap resources of every
        # kind with a creation time go, the others (deadline in 30 days)
        # stay; the unexpired and within-grace classes are past their
        # deadline by then.
        later = latest + MAX_DEADLINE + GRACE
        env = {
            "AH_REAPER_REGIONS": ",".join(sorted(REAPED_REGIONS)),
            "AH_REAPER_TAG_PREFIX": P,
            "AH_REAPER_GRACE_SECONDS": str(int(GRACE.total_seconds())),
            "AH_REAPER_MAX_DEADLINE_SECONDS": str(int(MAX_DEADLINE.total_seconds())),
            "AH_REAPER_MAX_WAIT_SECONDS": "0",
            "AH_REAPER_METRIC_NAMESPACE": "AgentHarbor/Reaper/test",
        }
        os.environ["AWS_ENDPOINT_URL"] = endpoint
        try:
            dry = handler.lambda_handler({}, None, env={**env, "AH_REAPER_DRY_RUN": "true"}, now=later)
            if not dry["dry_run"] or not dry["deleted"]:
                failures.append("dry run reported nothing")
            if present(clients, "over-cap")["instance"] != [ids["over-cap"]["instance"]]:
                failures.append("dry run deleted something")
            result = handler.lambda_handler({}, None, env=env, now=later)
        finally:
            del os.environ["AWS_ENDPOINT_URL"]
        if result["layer"] != "L3-reaper":
            failures.append(f"report layer {result['layer']}")
        with_creation_time = set(WITH_CREATION_TIME)
        for cls in ("within-grace", "unexpired"):
            got = present(clients, cls)
            failures += [f"{cls} {k} not reaped after its deadline" for k in KINDS if got[k]]
        got = present(clients, "over-cap")
        for kind in KINDS:
            if kind in with_creation_time and got[kind]:
                failures.append(f"over-cap {kind} survived creation + max_deadline + grace")
            if kind not in with_creation_time and got[kind] != [ids["over-cap"][kind]]:
                failures.append(f"over-cap {kind} (no creation time) was deleted before its own deadline")
        for cls in ("unmanaged", "other-region"):
            got = present(clients, cls)
            failures += [f"{cls} {k} was deleted" for k in KINDS if got[k] != [ids[cls][k]]]
        cw = boto3.client("cloudwatch", region_name=HOME, endpoint_url=endpoint)
        names = {m["MetricName"] for m in cw.list_metrics(Namespace="AgentHarbor/Reaper/test")["Metrics"]}
        if names != {"Deleted", "Deferred", "Failed", "Unreapable"}:
            failures.append(f"metrics published: {sorted(names)}")
    finally:
        server.stop()
    return failures


# The falsifying mutations: (name, file in ah_reaper, anchor, replacement,
# a predicate on the scenario's failures that must hold). Ignoring the grace
# moves every deletion earlier, so it must also trip the cap's negative
# control: that shows the control is not vacuous.
MUTATIONS = (
    ("ignore the grace period", "decisions.py", "if now >= deadline + policy.grace:", "if now >= deadline:",
     lambda ms: any(m.startswith("within-grace") and "was deleted" in m for m in ms)
     and any(m.startswith("cap negative control: over-cap") for m in ms)),
    ("ignore the deadline cap", "decisions.py", "    return min(tagged, cap)\n", "    return tagged\n",
     lambda ms: any(m.startswith("over-cap") and "survived" in m for m in ms)),
    ("creation time from the latest LaunchTime", "ec2.py", "    return min(known) if known else None\n",
     '    return _aware(inst.get("LaunchTime"))\n',
     lambda ms: "over-cap instance survived creation + max_deadline + grace" in ms),
)


def mutated_copy(dest: Path, filename: str, anchor: str, replacement: str) -> Path:
    """A copy of ah_reaper with one mutation applied."""
    shutil.copytree(REAPER_ROOT / "ah_reaper", dest / "ah_reaper", ignore=shutil.ignore_patterns("__pycache__"))
    path = dest / "ah_reaper" / filename
    text = path.read_text()
    if text.count(anchor) != 1:
        raise AssertionError(f"mutation anchor not found once in {filename}: {anchor!r}")
    path.write_text(text.replace(anchor, replacement))
    return dest


RESULT_MARKER = "AH-REAPER-SCENARIO-RESULT "


def child(reaper_root: Path) -> list[str]:
    proc = subprocess.run([sys.executable, "-I", __file__, "--scenario", str(reaper_root)], capture_output=True, text=True, timeout=600)
    # The handler prints its report to stdout too; the result is the line
    # carrying RESULT_MARKER.
    lines = [line for line in proc.stdout.splitlines() if line.startswith(RESULT_MARKER)]
    if proc.returncode != 0 or len(lines) != 1:
        return [f"scenario process failed (exit {proc.returncode}): {proc.stderr[-2000:]}"]
    return json.loads(lines[0][len(RESULT_MARKER):])


def main() -> int:
    if len(sys.argv) == 3 and sys.argv[1] == "--scenario":
        print(RESULT_MARKER + json.dumps(scenario(Path(sys.argv[2]))))
        return 0
    work = Path(tempfile.mkdtemp(prefix="ah-reaper-moto-"))
    log = work / "test_reaper_against_moto.log"
    problems = []
    real = child(REAPER_ROOT)
    problems += real
    mutations = {}
    for i, (name, filename, anchor, replacement, detected) in enumerate(MUTATIONS):
        mutations[name] = child(mutated_copy(work / f"mutated-{i}", filename, anchor, replacement))
        if not detected(mutations[name]):
            problems.append(f"falsifying mutation ({name}) was not detected ({mutations[name][:5]})")
    with log.open("w") as f:
        f.write(json.dumps({"real": real, "mutations": mutations}, indent=2))
    if problems:
        print("aws_reaper_deletes_exactly_the_expired_managed_resources: FAILED")
        for p in problems[:40]:
            print(f"  - {p}")
        print(f"  log: {log} ({log.stat().st_size} bytes)")
        return 1
    print(f"aws_reaper_deletes_exactly_the_expired_managed_resources: passed (vacuity guard, ordered deletes, "
          f"negative control, grace mutation detected); aws_reaper_caps_every_deadline_at_creation_plus_the_longest_deadline: "
          f"passed (vacuity guard, kept just before the cap, deleted at it via the handler, cap and LaunchTime mutations "
          f"detected; log: {log})")
    return 0


if __name__ == "__main__":
    sys.exit(main())
