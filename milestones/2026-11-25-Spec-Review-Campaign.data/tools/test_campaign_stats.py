#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
"""Tests for campaign_stats.py. No mocks: pure functions over small literals and a real temp dir."""
import sys
import tempfile
import unittest
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))
import campaign_stats as cs  # noqa: E402


class Verdicts(unittest.TestCase):
    def test_free_wording_is_normalised(self):
        self.assertEqual([cs.normalise_verdict(x) for x in
                          ["holds", "Holds in part (scope)", "does not hold", "already fixed or specified", "?", None]],
                         ["holds", "holds-in-part", "rejected", "already-fixed", "unknown", "unknown"])

    def test_every_checks_json_shape_seen_is_read(self):
        recs = [{"verdict": "holds"}, {"campaign_verdict": "holds in part"}]
        self.assertEqual(cs.check_records(recs), (recs, 0))
        self.assertEqual(cs.check_records({"batch": "b", "checks": recs}), (recs, 0))
        self.assertEqual(cs.check_records({"batch": "b"}), ([], 0))
        self.assertEqual(cs.check_records(["x", {"verdict": "holds"}]), ([{"verdict": "holds"}], 1))

    def test_record_verdict_prefers_the_campaign_wording(self):
        self.assertEqual(cs.record_verdict({"verdict": "CORRECTED", "campaign_verdict": "holds in part"}),
                         "holds-in-part")


class Logs(unittest.TestCase):
    def test_review_stats_counts_attempts_and_successes(self):
        with tempfile.TemporaryDirectory() as t:
            p = Path(t) / "submission-log.tsv"
            p.write_text("ts\tcluster\tprofile\tattempt\tmodality\texit\tchars\tverdict\tseconds\tcommand\n"
                         "a\tc1\tp\t1\tdeep-think\t0\t100\tok\t60\tx\n"
                         "b\tc2\tp\t1\tdeep-think\t1\t0\tfailed:unknown\t2400\tx\n")
            s = cs.review_stats(p)
            self.assertEqual((s["attempts"], s["ok"], s["failed"], s["clusters_ok"]), (2, 1, 1, 1))
            self.assertEqual(cs.review_stats(Path(t) / "nope.tsv"), {"missing": str(Path(t) / "nope.tsv")})


if __name__ == "__main__":
    unittest.main()
