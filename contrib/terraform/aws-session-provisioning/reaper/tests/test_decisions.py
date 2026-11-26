#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
"""Unit tests of the reaper's decisions (ah_reaper.decisions).

The decisions are pure functions over plain data, so these tests need no
EC2 endpoint and use no mocks: every input is a literal `Resource`, every
time an explicit aware datetime. The integration counterpart, against a
local EC2 emulator, is test_reaper_against_moto.py.

Covered: expired, before the deadline, within the grace period, the exact
grace boundary, wrong or missing `managed` tag, a custom tag prefix, another
region, every resource kind, the deadline cap at creation plus the longest
deadline, a missing or malformed deadline (with and without a creation
time), RFC 3339 parsing, the delete order, and an instance's creation time
across a stop and start (ah_reaper.ec2.instance_created_at).

Run: python3 -m unittest discover -s reaper/tests -p 'test_decisions.py'
"""

from __future__ import annotations

import datetime as dt
import sys
import unittest
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))

from ah_reaper import decisions as dec  # noqa: E402
from ah_reaper import ec2  # noqa: E402  (imports nothing beyond the standard library)
from ah_reaper import handler  # noqa: E402  (imports boto3 only when invoked)

UTC = dt.timezone.utc
NOW = dt.datetime(2026, 11, 25, 12, 0, 0, tzinfo=UTC)
POLICY = dec.Policy(regions=frozenset({"us-east-1"}))


def iso(t: dt.datetime) -> str:
    return t.astimezone(UTC).strftime("%Y-%m-%dT%H:%M:%SZ")


def res(kind="volume", rid="vol-1", region="us-east-1", deadline=None, managed="true", created=None, prefix="ah:", extra=None):
    tags = {} if managed is None else {f"{prefix}managed": managed}
    if deadline is not None:
        tags[f"{prefix}deadline"] = deadline if isinstance(deadline, str) else iso(deadline)
    tags.update(extra or {})
    return dec.Resource(kind, rid, region, tags, created)


class ParseDeadline(unittest.TestCase):
    def test_accepts_rfc3339_forms(self):
        expected = dt.datetime(2026, 11, 25, 10, 0, tzinfo=UTC)
        for text in (
            "2026-11-25T10:00:00Z",
            "2026-11-25t10:00:00z",
            "2026-11-25T10:00:00.000Z",
            "2026-11-25T12:00:00+02:00",
            "2026-11-25T05:00:00-05:00",
        ):
            with self.subTest(text=text):
                self.assertEqual(dec.parse_deadline(text), expected)

    def test_rejects_non_rfc3339(self):
        for text in (None, "", "tomorrow", "2026-11-25", "2026-11-25T10:00:00", "2026-11-25 10:00:00Z", "2026-13-40T10:00:00Z", "1764064800"):
            with self.subTest(text=text):
                self.assertIsNone(dec.parse_deadline(text))


class Classify(unittest.TestCase):
    def test_expired_past_grace_is_deleted(self):
        d = dec.classify(res(deadline=NOW - dt.timedelta(minutes=6)), POLICY, NOW)
        self.assertIs(d.action, dec.Action.DELETE)
        self.assertEqual(d.reason, "expired")

    def test_exact_grace_boundary_is_deleted(self):
        d = dec.classify(res(deadline=NOW - POLICY.grace), POLICY, NOW)
        self.assertIs(d.action, dec.Action.DELETE)

    def test_within_grace_is_kept(self):
        d = dec.classify(res(deadline=NOW - dt.timedelta(minutes=4, seconds=59)), POLICY, NOW)
        self.assertIs(d.action, dec.Action.KEEP)
        self.assertEqual(d.reason, "within grace")

    def test_before_deadline_is_kept(self):
        d = dec.classify(res(deadline=NOW + dt.timedelta(hours=1)), POLICY, NOW)
        self.assertIs(d.action, dec.Action.KEEP)
        self.assertEqual(d.reason, "before deadline")

    def test_zero_grace_deletes_at_the_deadline(self):
        policy = dec.Policy(regions=frozenset({"us-east-1"}), grace=dt.timedelta(0))
        self.assertIs(dec.classify(res(deadline=NOW), policy, NOW).action, dec.Action.DELETE)

    def test_wrong_or_missing_managed_tag_is_kept(self):
        long_expired = NOW - dt.timedelta(days=30)
        for managed in (None, "false", "True", "yes", ""):
            with self.subTest(managed=managed):
                d = dec.classify(res(deadline=long_expired, managed=managed, created=long_expired), POLICY, NOW)
                self.assertIs(d.action, dec.Action.KEEP)
                self.assertIn("not tagged", d.reason)

    def test_other_prefix_is_not_managed(self):
        # Tagged with the default prefix while the reaper uses another.
        policy = dec.Policy(regions=frozenset({"us-east-1"}), tag_prefix="team:")
        d = dec.classify(res(deadline=NOW - dt.timedelta(days=1)), policy, NOW)
        self.assertIs(d.action, dec.Action.KEEP)
        d = dec.classify(res(deadline=NOW - dt.timedelta(days=1), prefix="team:"), policy, NOW)
        self.assertIs(d.action, dec.Action.DELETE)

    def test_other_region_is_kept(self):
        d = dec.classify(res(region="eu-west-1", deadline=NOW - dt.timedelta(days=1)), POLICY, NOW)
        self.assertIs(d.action, dec.Action.KEEP)
        self.assertIn("eu-west-1", d.reason)

    def test_every_kind_follows_the_same_rule(self):
        for kind in dec.DELETE_ORDER:
            with self.subTest(kind=kind):
                self.assertIs(dec.classify(res(kind=kind, deadline=NOW - dt.timedelta(hours=1)), POLICY, NOW).action, dec.Action.DELETE)
                self.assertIs(dec.classify(res(kind=kind, deadline=NOW - dt.timedelta(minutes=1)), POLICY, NOW).action, dec.Action.KEEP)
                self.assertIs(dec.classify(res(kind=kind, deadline=NOW + dt.timedelta(hours=1)), POLICY, NOW).action, dec.Action.KEEP)
                self.assertIs(
                    dec.classify(res(kind=kind, deadline=NOW - dt.timedelta(hours=1), managed="false"), POLICY, NOW).action,
                    dec.Action.KEEP,
                )

    def test_deadline_beyond_the_cap_is_capped_at_creation_plus_max(self):
        created = NOW - dt.timedelta(hours=4, minutes=6)  # cap passed 6 min ago
        d = dec.classify(res(kind="instance", deadline=NOW + dt.timedelta(days=7), created=created), POLICY, NOW)
        self.assertIs(d.action, dec.Action.DELETE)
        self.assertEqual(d.effective_deadline, created + POLICY.max_deadline)
        # Before the cap passes (plus grace) it is kept.
        created = NOW - dt.timedelta(hours=4, minutes=4)
        d = dec.classify(res(kind="instance", deadline=NOW + dt.timedelta(days=7), created=created), POLICY, NOW)
        self.assertIs(d.action, dec.Action.KEEP)

    def test_cap_never_extends_an_earlier_tag(self):
        created = NOW - dt.timedelta(minutes=30)
        d = dec.classify(res(kind="volume", deadline=NOW - dt.timedelta(minutes=10), created=created), POLICY, NOW)
        self.assertIs(d.action, dec.Action.DELETE)
        self.assertEqual(d.effective_deadline, NOW - dt.timedelta(minutes=10))

    def test_missing_or_bad_deadline_falls_back_to_the_cap(self):
        old = NOW - dt.timedelta(hours=5)
        young = NOW - dt.timedelta(hours=1)
        for deadline in (None, "never", "2026-11-25"):
            with self.subTest(deadline=deadline):
                self.assertIs(dec.classify(res(kind="snapshot", deadline=deadline, created=old), POLICY, NOW).action, dec.Action.DELETE)
                self.assertIs(dec.classify(res(kind="snapshot", deadline=deadline, created=young), POLICY, NOW).action, dec.Action.KEEP)

    def test_missing_deadline_without_creation_time_is_unreapable(self):
        for kind in ("address", "network-interface", "security-group"):
            with self.subTest(kind=kind):
                d = dec.classify(res(kind=kind, deadline=None), POLICY, NOW)
                self.assertIs(d.action, dec.Action.UNREAPABLE)

    def test_naive_now_is_refused(self):
        with self.assertRaises(ValueError):
            dec.classify(res(deadline=NOW), POLICY, NOW.replace(tzinfo=None))


class PolicyValidation(unittest.TestCase):
    def test_invalid_policies_are_refused(self):
        for kwargs in (
            {"regions": frozenset()},
            {"regions": frozenset({"us-east-1"}), "tag_prefix": ""},
            {"regions": frozenset({"us-east-1"}), "grace": dt.timedelta(seconds=-1)},
            {"regions": frozenset({"us-east-1"}), "max_deadline": dt.timedelta(0)},
        ):
            with self.subTest(kwargs=kwargs), self.assertRaises(ValueError):
                dec.Policy(**kwargs)

    def test_unknown_kind_is_refused(self):
        with self.assertRaises(ValueError):
            dec.Resource("bucket", "b", "us-east-1", {})


class PlanOrder(unittest.TestCase):
    def test_deletions_follow_the_dependency_order(self):
        expired = NOW - dt.timedelta(hours=1)
        # Deliberately listed in reverse order, across two regions.
        policy = dec.Policy(regions=frozenset({"us-east-1", "us-west-2"}))
        resources = []
        for region in ("us-west-2", "us-east-1"):
            for kind in reversed(dec.DELETE_ORDER):
                resources.append(res(kind=kind, rid=f"{kind}-{region}", region=region, deadline=expired))
        resources.append(res(kind="instance", rid="i-live", deadline=NOW + dt.timedelta(hours=1)))
        planned = dec.plan(resources, policy, NOW)
        kinds = [d.resource.kind for d in planned if d.action is dec.Action.DELETE]
        expected = [k for k in dec.DELETE_ORDER for _ in range(2)]
        self.assertEqual(kinds, expected)
        # Within a kind, regions are ordered; the kept instance comes last.
        self.assertEqual(planned[0].resource.region, "us-east-1")
        self.assertEqual(planned[-1].resource.resource_id, "i-live")
        self.assertIs(planned[-1].action, dec.Action.KEEP)
        self.assertEqual(len(dec.deletions(planned)), 16)

    def test_order_constraints_hold(self):
        order = list(dec.DELETE_ORDER)
        for before, after in (
            ("instance", "volume"),
            ("instance", "network-interface"),
            ("instance", "security-group"),
            ("instance", "address"),
            ("image", "snapshot"),
            ("network-interface", "security-group"),
        ):
            with self.subTest(before=before, after=after):
                self.assertLess(order.index(before), order.index(after))


class InstanceCreationTime(unittest.TestCase):
    """The cap's creation time for an instance survives a stop and start
    (LaunchTime is the latest start; attachments keep the first launch)."""

    def test_restarted_instance_keeps_its_first_launch(self):
        first = NOW - dt.timedelta(hours=6)
        restarted = {
            "LaunchTime": NOW - dt.timedelta(minutes=10),
            "NetworkInterfaces": [{"Attachment": {"AttachTime": first, "DeviceIndex": 0}}],
            "BlockDeviceMappings": [{"DeviceName": "/dev/xvda", "Ebs": {"AttachTime": first + dt.timedelta(seconds=2)}}],
        }
        created = ec2.instance_created_at(restarted)
        self.assertEqual(created, first)
        # And so the cap, not the far tag, expires it.
        d = dec.classify(dec.Resource("instance", "i-1", "us-east-1", {"ah:managed": "true", "ah:deadline": iso(NOW + dt.timedelta(days=30))}, created), POLICY, NOW)
        self.assertEqual(d.action, dec.Action.DELETE)

    def test_launch_time_alone_and_nothing(self):
        self.assertEqual(ec2.instance_created_at({"LaunchTime": NOW}), NOW)
        self.assertEqual(ec2.instance_created_at({"LaunchTime": "2026-11-25T12:00:00Z"}), NOW)
        self.assertIsNone(ec2.instance_created_at({}))


class HandlerConfig(unittest.TestCase):
    def test_reads_the_module_environment(self):
        policy = handler.policy_from_env({
            "AH_REAPER_REGIONS": "us-east-1, us-west-2,",
            "AH_REAPER_TAG_PREFIX": "team:",
            "AH_REAPER_GRACE_SECONDS": "60",
            "AH_REAPER_MAX_DEADLINE_SECONDS": "7200",
        })
        self.assertEqual(policy.regions, frozenset({"us-east-1", "us-west-2"}))
        self.assertEqual(policy.tag_prefix, "team:")
        self.assertEqual(policy.grace, dt.timedelta(seconds=60))
        self.assertEqual(policy.max_deadline, dt.timedelta(hours=2))

    def test_defaults(self):
        policy = handler.policy_from_env({"AH_REAPER_REGIONS": "us-east-1"})
        self.assertEqual((policy.tag_prefix, policy.grace, policy.max_deadline), ("ah:", dt.timedelta(minutes=5), dt.timedelta(hours=4)))

    def test_invalid_environment_is_refused(self):
        for env in (
            {},
            {"AH_REAPER_REGIONS": " , "},
            {"AH_REAPER_REGIONS": "us-east-1", "AH_REAPER_GRACE_SECONDS": "five"},
            {"AH_REAPER_REGIONS": "us-east-1", "AH_REAPER_GRACE_SECONDS": "-1"},
            {"AH_REAPER_REGIONS": "us-east-1", "AH_REAPER_MAX_DEADLINE_SECONDS": "0"},
        ):
            with self.subTest(env=env), self.assertRaises(handler.ConfigError):
                handler.policy_from_env(env)


if __name__ == "__main__":
    unittest.main()
