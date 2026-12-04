#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
"""Tests for make_deferred_batches.py. No mocks: real round directories in a temporary folder."""
import json
import sys
import tempfile
import unittest
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))
import make_deferred_batches as m  # noqa: E402


def f(cluster, n, sev, title):
    return {"cluster": cluster, "n": n, "severity": sev, "title": title, "docs": [], "fields": {}}


def make_round(root: Path, project: str, clusters: list[str], first: list, deferred: list):
    b = root / "filing" / project.replace("/", "__") / "batch-001"
    b.mkdir(parents=True, exist_ok=True)
    for c in clusters:  # a round keeps answers/ and bundles/ at its root, as run_round.py writes them
        (root / "answers").mkdir(parents=True, exist_ok=True)
        (root / "answers" / f"{c}.md").write_text("answer")
        (root / "bundles" / c / "packed").mkdir(parents=True, exist_ok=True)
        (root / "bundles" / c / "packed" / "x.md").write_text("spec")
    (b / "candidates.json").write_text(json.dumps(
        {"project": project, "clusters": clusters, "file_first": first, "deferred": deferred}))


class Collect(unittest.TestCase):
    def test_newest_round_wins_and_checked_findings_are_dropped(self):
        with tempfile.TemporaryDirectory() as t:
            r1, r2 = Path(t) / "r1", Path(t) / "r2"
            make_round(r1, "p", ["c1"], [f("c1", 1, "HIGH", "Checked one")],
                       [f("c1", 2, "HIGH", "Old deferred")])
            make_round(r2, "p", ["c1"], [], [f("c1", 1, "HIGH", "checked  ONE"),
                                             f("c1", 2, "CRITICAL", "New deferred")])
            found, holder = m.collect([r1, r2])
            self.assertEqual([x["title"] for x in found], ["New deferred"])
            self.assertEqual(holder["c1"], r2)


class Cut(unittest.TestCase):
    def test_severity_tiers_come_first_and_batches_are_bounded(self):
        fs = [f("c", i, "MEDIUM", f"m{i}") for i in range(5)] + [f("c", 9, "HIGH", "h")]
        out = m.cut(fs, lambda c: "p", 2)
        self.assertEqual([(t, len(b)) for _, t, b in out], [(0, 1), (1, 2), (1, 2), (1, 1)])


class Write(unittest.TestCase):
    def test_batch_has_the_shape_the_brief_expects(self):
        with tempfile.TemporaryDirectory() as t:
            r = Path(t) / "r"
            make_round(r, "a/b", ["c1"], [], [f("c1", 1, "HIGH", "x")])
            found, holder = m.collect([r])
            rows = m.write(Path(t) / "out", m.cut(found, lambda c: "a/b", 30), holder)
            d = Path(t) / "out" / "filing" / "a__b" / "batch-001"
            cand = json.loads((d / "candidates.json").read_text())
            self.assertEqual(len(cand["file_first"]), 1)
            self.assertEqual(cand["deferred"], [])
            self.assertTrue((d / "answers" / "c1.md").is_file())
            self.assertTrue((d / "bundles" / "c1" / "packed" / "x.md").is_file())
            self.assertEqual(rows, [("a/b", "batch-001", 0, 1)])


if __name__ == "__main__":
    unittest.main()
