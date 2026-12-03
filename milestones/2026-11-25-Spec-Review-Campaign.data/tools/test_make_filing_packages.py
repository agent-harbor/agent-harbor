#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
"""Tests for make_filing_packages.py.

No mocks: the module reads and writes files and groups rows, so the tests build a throwaway run
directory (answers, bundles, findings.json, a small master table) in a temporary directory and
read back what the module wrote. The shape of the real master table is taken from
master-table-v2.json (fields `name`, `repo`).
"""
import json
import sys
import tempfile
import unittest
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))
import make_filing_packages as mp  # noqa: E402

ROWS = [
    {"name": "c1", "repo": "agent-harbor"},
    {"name": "c2", "repo": "agent-harbor/platform"},
    {"name": "c3", "repo": "metacraft-specs"},
    {"name": "c4", "repo": "io-mon (+wslock-io-mon worktree, nim-stackable-hooks)"},
    {"name": "c5", "repo": "metacraft-specs"},
]


def finding(n, sev, doc="A.md"):
    return {"n": n, "severity": sev, "docs": [doc], "title": f"t{n}", "heading": "h", "fields": {}}


def make_run(tmp: Path, done):
    (tmp / "answers").mkdir()
    (tmp / "bundles").mkdir()
    findings = {}
    for c in done:
        (tmp / "answers" / f"{c}.md").write_text("answer " * 100)
        (tmp / "bundles" / c / "packed").mkdir(parents=True)
        (tmp / "bundles" / c / "packed" / f"{c}.md").write_text("spec text")
        findings[c] = [finding(1, "HIGH"), finding(2, "CRITICAL"), finding(3, "MEDIUM")]
    (tmp / "findings.json").write_text(json.dumps(findings))
    (tmp / "table.json").write_text(json.dumps(ROWS))


class Grouping(unittest.TestCase):
    def test_project_key_drops_the_parenthesised_checkout_list(self):
        self.assertEqual(mp.project_key("io-mon (+wslock-io-mon worktree)"), "io-mon")
        self.assertEqual(mp.project_key("agent-harbor/platform"), "agent-harbor/platform")

    def test_groups_only_finished_clusters_by_project(self):
        g = mp.group(ROWS, {"c1", "c3", "c5", "c4"})
        self.assertEqual(g, {"agent-harbor": ["c1"], "metacraft-specs": ["c3", "c5"],
                             "io-mon": ["c4"]})

    def test_rank_puts_critical_first_then_high_then_by_number(self):
        fs = [finding(5, "HIGH"), finding(2, "MEDIUM"), finding(9, "CRITICAL"), finding(1, "HIGH")]
        self.assertEqual([f["n"] for f in mp.rank(fs)], [9, 1, 5, 2])


class Packages(unittest.TestCase):
    def test_builds_one_package_per_project_and_records_dispatch(self):
        with tempfile.TemporaryDirectory() as t:
            tmp = Path(t)
            make_run(tmp, ["c1", "c3", "c5"])
            out = mp.build(tmp, tmp / "table.json", min_clusters=1, cap=2)
            self.assertEqual(sorted(out), ["agent-harbor", "metacraft-specs"])
            pkg = tmp / "filing" / "metacraft-specs" / "batch-001"  # later batches get their own dir
            self.assertTrue((pkg / "answers" / "c3.md").is_file())
            self.assertTrue((pkg / "bundles" / "c3" / "packed" / "c3.md").is_file())
            cand = json.loads((pkg / "candidates.json").read_text())
            self.assertEqual(sorted(cand["clusters"]), ["c3", "c5"])
            # cap 2 per project: the two best of all findings of the project go first
            self.assertEqual(len(cand["file_first"]), 2)
            self.assertEqual({f["severity"] for f in cand["file_first"]}, {"CRITICAL"})
            self.assertEqual(len(cand["deferred"]), 6 - 2)
            state = json.loads((tmp / "filing" / "state.json").read_text())
            self.assertEqual(sorted(state["metacraft-specs"]), ["c3", "c5"])

    def test_second_build_only_packages_new_clusters(self):
        with tempfile.TemporaryDirectory() as t:
            tmp = Path(t)
            make_run(tmp, ["c1"])
            mp.build(tmp, tmp / "table.json", min_clusters=1, cap=10)
            make_run_more(tmp, ["c3"])
            out = mp.build(tmp, tmp / "table.json", min_clusters=1, cap=10)
            self.assertEqual(sorted(out), ["metacraft-specs"])  # agent-harbor not repeated

    def test_small_batches_wait_until_min_clusters_or_final(self):
        with tempfile.TemporaryDirectory() as t:
            tmp = Path(t)
            make_run(tmp, ["c3"])
            self.assertEqual(mp.build(tmp, tmp / "table.json", min_clusters=2, cap=10), {})
            self.assertEqual(sorted(mp.build(tmp, tmp / "table.json", min_clusters=2, cap=10,
                                             final=True)), ["metacraft-specs"])


def make_run_more(tmp: Path, done):
    findings = json.loads((tmp / "findings.json").read_text())
    for c in done:
        (tmp / "answers" / f"{c}.md").write_text("answer " * 100)
        (tmp / "bundles" / c / "packed").mkdir(parents=True)
        (tmp / "bundles" / c / "packed" / f"{c}.md").write_text("spec text")
        findings[c] = [finding(1, "HIGH")]
    (tmp / "findings.json").write_text(json.dumps(findings))


if __name__ == "__main__":
    unittest.main()
