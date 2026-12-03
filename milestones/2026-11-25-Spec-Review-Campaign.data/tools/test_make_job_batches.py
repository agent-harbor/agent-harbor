#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
"""Tests for make_job_batches.py. No mocks: real temporary directories and the real ledger functions."""
import json
import sys
import tempfile
import unittest
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))
import finding_states as fs  # noqa: E402
import make_job_batches as m  # noqa: E402

IDX = "id\tproject\tspec_or_record\tquestion\tstatus\tconfidence\tasked\tanswered\n"


def idx(*rows):
    return IDX + "".join("\t".join(r) + "\n" for r in rows)


class Edit(unittest.TestCase):
    def test_answered_skips_reopened_taken_and_unanswered_and_groups_by_project(self):
        index = m.read_index_text(idx(
            ("Q-1", "agent-harbor + platform", "s", "q", "answered", "c", "d", "d"),
            ("Q-2", "agent-harbor", "s", "q", "answered-by-spec", "c", "d", ""),
            ("Q-3", "agent-harbor", "s", "q", "answered-by-spec", "c", "d", ""),
            ("Q-4", "reprobuild-pm", "s", "q", "open", "c", "d", ""),
            ("Q-5", "reprobuild-pm", "s", "q", "answered", "c", "d", "")))
        qs = m.answered(index, "- Q-3 (x): y **Reopened 2026-11-30: do not act on it.**\n")
        self.assertEqual([q["id"] for q in qs], ["Q-1", "Q-2", "Q-5"])
        groups = m.edit_groups(qs, {"Q-2"}, 6)
        self.assertEqual([(p, [q["id"] for q in g]) for p, g in groups],
                         [("agent-harbor", ["Q-1"]), ("reprobuild-pm", ["Q-5"])])
        self.assertEqual([q["id"] for q in m.answered(index, "", {"Q-1"})], ["Q-2", "Q-3", "Q-5"])
        self.assertEqual(len(m.edit_groups([{"id": f"Q-{i}", "project": "p"} for i in range(7)], set(), 3)), 3)

    def test_write_edit_carries_the_decisions_and_the_findings_they_block(self):
        with tempfile.TemporaryDirectory() as t:
            t = Path(t)
            q = t / "q"
            q.mkdir()
            (q / "Q-1.md").write_text("answer")
            (q / "answers-for-sessions.md").write_text("x")
            rows = {}
            fs.seed(rows, "r1", {"c": [{"title": "T", "severity": "HIGH"}, {"title": "U", "severity": "LOW"}]}, set())
            fs.ingest(rows, [{"cluster": "c", "title": "T", "state": "awaiting-decision", "ref": "Q-1"},
                             {"cluster": "c", "title": "U", "state": "awaiting-decision", "ref": "Q-9"}], ["r1"])
            (q / "Q-1.md").write_text("answer\nSources: re5/new:1")
            fs.ingest(rows, [{"cluster": "c", "title": "U", "state": "awaiting-decision", "ref": "re5/new:1"}], ["r1"])
            d = m.write_edit(t / "out", "p", [{"id": "Q-1", "project": "p"}], q, rows, ["r1"])
            cand = json.loads((d / "candidates.json").read_text())
            self.assertEqual([f["title"] for f in cand["file_first"]], ["t", "u"])
            self.assertTrue((d / "decisions" / "Q-1.md").is_file())


class Reconcile(unittest.TestCase):
    def test_checked_findings_are_grouped_by_the_session_whose_report_covers_them(self):
        with tempfile.TemporaryDirectory() as t:
            t = Path(t)
            hf = t / "hostfiles" / "s1"
            hf.mkdir(parents=True)
            (hf / "candidates.json").write_text(json.dumps({"file_first": [{"cluster": "c", "title": "Alpha"}]}))
            (hf / "report.md").write_text("r")
            rows = {}
            fs.seed(rows, "r1", {"c": [{"title": "Alpha", "severity": "HIGH"}, {"title": "Beta", "severity": "HIGH"}]},
                    {("c", "alpha")})
            groups = m.reconcile_groups(rows, ["r1"], [t / "hostfiles"], 4)
            self.assertEqual(len(groups), 1)
            (src, fnds), = groups[0]
            self.assertEqual(src.name, "s1")
            self.assertEqual([f["title"] for f in fnds], ["alpha"])
            qd = t / "q"
            qd.mkdir()
            (qd / "index.tsv").write_text("x")
            d = m.write_reconcile(t / "out", groups[0], qd)
            self.assertTrue((d / "reports" / "s1" / "report.md").is_file())
            self.assertTrue((d / "questions" / "index.tsv").is_file())


if __name__ == "__main__":
    unittest.main()
