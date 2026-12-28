#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
"""Tests for p1a_partials.py's partial schedule and cost records, on planted data only.

    python3 test_p1a_partials.py      # needs numpy (the VA-P1 bench environment)

No corpus item or model is read: VA-P1a runs nothing before
p1a-preregistration.md is approved. The transcriber below is a stand-in, and
that is deliberate: what is tested is the one-worker timing and which audio
each transcription receives, which must not depend on a recogniser. It
returns a fixed text and a fixed compute time and records the sample counts
it was given. The real recognisers are used only in the run.
"""

from __future__ import annotations

import contextlib
import io
import json
import sys
import tempfile
import unittest
from pathlib import Path
from unittest import mock

import numpy as np

sys.path.insert(0, str(Path(__file__).resolve().parent))
import check_p1_results as c  # noqa: E402
import p1a_partials as p  # noqa: E402


class Planted:
    def __init__(self, compute: float):
        self.compute, self.lengths = compute, []

    def __call__(self, samples):
        self.lengths.append(len(samples))
        return f"текст {len(self.lengths)}", self.compute, None


class Prefixes(unittest.TestCase):
    def test_every_half_second_from_0_8(self):
        self.assertEqual(p.prefix_ends(2.57), [0.8, 1.3, 1.8, 2.3])

    def test_a_short_segment_has_only_its_final(self):
        self.assertEqual(p.prefix_ends(0.8), [])
        self.assertEqual(p.prefix_ends(0.5), [])


class Schedule(unittest.TestCase):
    def test_fast_worker_finishes_each_at_its_audio_plus_compute(self):
        seg = np.zeros(int(1.5 * 16000), dtype=np.float32)
        tr = Planted(0.1)
        ts, free = p.segment_transcriptions(2.0, seg, tr, 0.0)
        self.assertEqual([t["kind"] for t in ts], ["partial", "partial", "final"])
        self.assertEqual([t["audio_end"] for t in ts], [2.8, 3.3, 3.5])
        self.assertEqual([t["finish"] for t in ts], [2.9, 3.4, 3.6])
        self.assertEqual(tr.lengths, [int(0.8 * 16000), int(1.3 * 16000), len(seg)])
        self.assertAlmostEqual(free, 3.6, places=3)

    def test_slow_worker_queues(self):
        # Each transcription takes 0.7 s, longer than the 0.5 s hop.
        seg = np.zeros(int(1.5 * 16000), dtype=np.float32)
        ts, _ = p.segment_transcriptions(0.0, seg, Planted(0.7), 0.0)
        self.assertEqual([t["started"] for t in ts], [0.8, 1.5, 2.2])
        self.assertEqual([t["finish"] for t in ts], [1.5, 2.2, 2.9])

    def test_worker_busy_from_an_earlier_segment(self):
        seg = np.zeros(int(0.6 * 16000), dtype=np.float32)
        ts, _ = p.segment_transcriptions(1.0, seg, Planted(0.1), 5.0)
        self.assertEqual(ts[0]["started"], 5.0)


class CostRecord(unittest.TestCase):
    """The checker must judge a run by the cost record `cost` writes for its arm."""

    def report(self, arm: str, costs: list[dict]) -> dict:
        row = {"candidate": "c2", "condition": "clean", "id": "U1", "set": "U", "audio_secs": 3.0, "hits": [],
               "segments": [{"start": 0.0, "end": 3.0, "text": "текст", "compute_s": 0.1}]}
        if arm == "R":
            row["hits_by"] = "match"
        with tempfile.TemporaryDirectory() as t:
            run, manifest, cost = (Path(t) / n for n in ("run.json", "manifest.json", "cost.jsonl"))
            run.write_text(json.dumps({"prereg_commit": "planted", "corpus_sha256": "planted", "rows": [row]}))
            manifest.write_text(json.dumps({"items": [{"id": "U1", "set": "U", "audio_secs": 3.0}]}))
            cost.write_text("".join(json.dumps(x) + "\n" for x in costs))
            out = io.StringIO()
            with mock.patch.object(c, "frozen_corpus_sha", return_value="planted"), contextlib.redirect_stdout(out):
                argv = [str(run), "--manifest", str(manifest), "--cost", str(cost), "--match", "M1"]
                self.assertEqual(c.main(argv), 0)
        return json.loads(out.getvalue())["candidates"]["c2"]

    def test_each_arm_is_judged_by_its_own_cost_in_any_order(self):
        final = {**p.cost_labels("final"), "pct_of_one_core": c.THRESHOLDS["cpu_pct_max"] - 1}
        partials = {**p.cost_labels("partials"), "pct_of_one_core": c.THRESHOLDS["cpu_pct_max"] + 1}
        for costs in ([final, partials], [partials, final]):
            f, r = self.report("F", costs), self.report("R", costs)
            self.assertEqual((f["cost"], f["verdict"]["checks"]["cpu"]), (final, True))
            self.assertEqual((r["cost"], r["verdict"]["checks"]["cpu"]), (partials, False))

    def test_arm_r_within_the_threshold_passes(self):
        cost = {**p.cost_labels("partials"), "pct_of_one_core": c.THRESHOLDS["cpu_pct_max"]}
        self.assertTrue(self.report("R", [cost])["verdict"]["checks"]["cpu"])

    def test_arm_r_has_no_cost_when_only_arm_f_was_measured(self):
        # A VA-P1 record names no arm: it measured arm F's configuration.
        for labels in (p.cost_labels("final"), {"candidate": "c2"}):
            r = self.report("R", [{**labels, "pct_of_one_core": 1.0}])
            self.assertIsNone(r["cost"])
            self.assertFalse(r["verdict"]["checks"]["cpu"])
        self.assertTrue(self.report("F", [{"candidate": "c2", "pct_of_one_core": 1.0}])["verdict"]["checks"]["cpu"])


if __name__ == "__main__":
    unittest.main()
