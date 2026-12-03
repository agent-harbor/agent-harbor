#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
"""Tests for finding_states.py. No mocks: pure functions over dictionaries and a real temp file."""
import sys
import tempfile
import unittest
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))
import finding_states as fs  # noqa: E402

F = lambda t, s="HIGH": {"title": t, "severity": s}  # noqa: E731
ORDER = ["r1", "r2"]


class Seed(unittest.TestCase):
    def test_checked_and_unchecked_and_upgrade(self):
        rows = {}
        fs.seed(rows, "r1", {"c": [F("A one"), F("B two")]}, {("c", fs.norm("A one"))})
        self.assertEqual(rows[("r1", "c", "a one")]["state"], "checked")
        self.assertEqual(rows[("r1", "c", "b two")]["state"], "unchecked")
        fs.seed(rows, "r1", {"c": [F("A one"), F("B two")]}, {("c", "b two")})
        self.assertEqual(rows[("r1", "c", "b two")]["state"], "checked")


class Ready(unittest.TestCase):
    def test_a_bundle_is_ready_only_when_nothing_blocks_and_provisional_is_under_the_bound(self):
        rows = {}
        fs.seed(rows, "r1", {"c": [F("a"), F("b"), F("c")], "d": [F("x")]}, set())
        fs.ingest(rows, [{"cluster": "c", "title": "a", "state": "resolved", "ref": "abc"},
                         {"cluster": "c", "title": "b", "state": "provisional"},
                         {"cluster": "c", "title": "c", "state": "awaiting-decision"}], ORDER)
        st = fs.readiness(rows, ORDER, bound=2)
        self.assertFalse(st["c"]["ready"])
        self.assertEqual(st["c"]["blocked_by"], ["awaiting-decision"])
        fs.ingest(rows, [{"cluster": "c", "title": "c", "state": "resolved"}], ORDER)
        self.assertTrue(fs.readiness(rows, ORDER, bound=2)["c"]["ready"])
        self.assertFalse(fs.readiness(rows, ORDER, bound=1)["c"]["ready"])  # one provisional, bound one
        self.assertEqual(fs.readiness(rows, ORDER)["d"]["blocked_by"], ["unchecked"])

    def test_only_the_newest_round_counts(self):
        rows = {}
        fs.seed(rows, "r1", {"c": [F("old")]}, set())
        fs.seed(rows, "r2", {"c": [F("new")]}, set())
        fs.ingest(rows, [{"cluster": "c", "title": "new", "state": "resolved"}], ORDER)
        self.assertTrue(fs.readiness(rows, ORDER)["c"]["ready"])


class Ingest(unittest.TestCase):
    def test_prefix_match_and_unmatched_and_bad_state(self):
        rows = {}
        fs.seed(rows, "r1", {"c": [F("A long finding title that goes on and on and on")]}, set())
        lost = fs.ingest(rows, [
            {"cluster": "c", "title": "A long finding title that goes on and on", "state": "resolved"},
            {"cluster": "c", "title": "nothing like it", "state": "resolved"},
            {"cluster": "c", "title": "A long finding title that goes on and on", "state": "bogus"}], ORDER)
        self.assertEqual(len(lost), 2)
        self.assertEqual(next(iter(rows.values()))["state"], "resolved")

    def test_backfill_resolves_only_findings_that_do_not_hold(self):
        out = fs.backfill_checks([{"cluster": "c", "title": "a", "verdict": "does not hold"},
                                  {"cluster": "c", "title": "b", "verdict": "holds in part"},
                                  {"cluster": "c", "title": "d", "verdict": "Already specified: reviewer miss"},
                                  "junk"], {}, ORDER)
        self.assertEqual([x["title"] for x in out], ["a", "d"])


class Persist(unittest.TestCase):
    def test_directory_ledger_is_chunked_per_round_and_round_trips(self):
        with tempfile.TemporaryDirectory() as t:
            d = Path(t) / "finding-states"
            rows = {}
            fs.seed(rows, "r1", {"c": [F(f"title {i}") for i in range(fs.CHUNK + 5)]}, set())
            fs.seed(rows, "r2", {"c": [F("other")]}, set())
            fs.save(d, rows)
            self.assertEqual(sorted(f.name for f in d.glob("*.org")), ["r1-01.org", "r1-02.org", "r2-01.org"])
            self.assertEqual(fs.load(d), rows)
            del rows[("r2", "c", "other")]
            fs.save(d, rows)  # a chunk with no rows left is removed
            self.assertEqual(sorted(f.name for f in d.glob("*.org")), ["r1-01.org", "r1-02.org"])

    def test_org_ledger_round_trips_and_a_hand_edit_is_read(self):
        with tempfile.TemporaryDirectory() as t:
            p = Path(t) / "finding-states.org"
            rows = {}
            fs.seed(rows, "r1", {"c": [F("Some title")]}, set())
            fs.save(p, rows)
            self.assertEqual(fs.load(p), rows)
            p.write_text(p.read_text().replace(":STATE: unchecked", ":STATE: resolved"))
            self.assertEqual(fs.load(p)[("r1", "c", "some title")]["state"], "resolved")

    def test_round_trip(self):
        with tempfile.TemporaryDirectory() as t:
            p = Path(t) / "l" / "finding-states.tsv"
            rows = {}
            fs.seed(rows, "r1", {"c": [F("a")]}, set())
            fs.save(p, rows)
            self.assertEqual(fs.load(p), rows)


if __name__ == "__main__":
    unittest.main()
