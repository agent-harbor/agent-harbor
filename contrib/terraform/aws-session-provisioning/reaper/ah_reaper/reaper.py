# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
"""One reaper pass over every configured region, as a library call.

`reap` is what the Lambda handler runs and what the tests drive: it takes
the policy, a factory of per-region EC2 clients and the current time, and
returns a `Report`. Nothing here reads the environment or the clock on its
own, so a caller (the handler, a test, an operator's script) controls all of
it.
"""

from __future__ import annotations

import dataclasses
import datetime as dt
from typing import Any, Callable, Optional

from . import decisions as dec
from . import ec2


@dataclasses.dataclass
class Report:
    """The outcome of one pass. `layer` is the contract's name for the
    reaper (AWC-AREQ5 L3), so logs say which layer removed a resource
    (AWC-AREQ7)."""

    now: str
    dry_run: bool
    layer: str = "L3-reaper"
    outcomes: list[ec2.Outcome] = dataclasses.field(default_factory=list)
    kept: list[dict[str, Any]] = dataclasses.field(default_factory=list)
    unreapable: list[dict[str, Any]] = dataclasses.field(default_factory=list)
    errors: list[dict[str, str]] = dataclasses.field(default_factory=list)

    def count(self, result: str) -> int:
        return sum(1 for o in self.outcomes if o.result == result)

    def as_dict(self) -> dict[str, Any]:
        return {
            "layer": self.layer,
            "now": self.now,
            "dry_run": self.dry_run,
            "deleted": [o.as_dict() for o in self.outcomes if o.result in ("deleted", "dry-run")],
            "gone": [o.as_dict() for o in self.outcomes if o.result == "gone"],
            "deferred": [o.as_dict() for o in self.outcomes if o.result == "deferred"],
            "failed": [o.as_dict() for o in self.outcomes if o.result == "failed"],
            "unreapable": self.unreapable,
            "kept": self.kept,
            "errors": self.errors,
        }

    def metrics(self) -> dict[str, int]:
        """The counts the module alarms on (namespace from the module)."""
        return {
            "Deleted": self.count("deleted"),
            "Deferred": self.count("deferred"),
            "Failed": self.count("failed") + len(self.errors),
            "Unreapable": len(self.unreapable),
        }


def reap(
    policy: dec.Policy,
    client_for_region: Callable[[str], Any],
    now: dt.datetime,
    *,
    dry_run: bool = False,
    max_wait_seconds: float = 300.0,
    sleep: Optional[Callable[[float], None]] = None,
) -> Report:
    """Run one pass in every region of `policy.regions`.

    A failure to list one region is recorded in `Report.errors` (and counted
    as a failure metric) and does not stop the other regions.
    """
    report = Report(now=now.astimezone(dt.timezone.utc).isoformat(), dry_run=dry_run)
    for region in sorted(policy.regions):
        try:
            client = client_for_region(region)
            resources = ec2.collect(client, region, policy.tag_prefix)
        except Exception as exc:  # noqa: BLE001 - reported, other regions go on
            report.errors.append({"region": region, "error": repr(exc)})
            continue
        planned = dec.plan(resources, policy, now)
        for d in planned:
            entry = {
                "kind": d.resource.kind,
                "resource_id": d.resource.resource_id,
                "region": region,
                "reason": d.reason,
                "run": d.resource.tags.get(policy.run_key),
            }
            if d.action is dec.Action.UNREAPABLE:
                report.unreapable.append(entry)
            elif d.action is dec.Action.KEEP:
                report.kept.append(entry)
        kwargs: dict[str, Any] = {"run_key": policy.run_key, "dry_run": dry_run, "max_wait_seconds": max_wait_seconds}
        if sleep is not None:
            kwargs["sleep"] = sleep
        report.outcomes.extend(ec2.execute(client, planned, **kwargs))
    return report
