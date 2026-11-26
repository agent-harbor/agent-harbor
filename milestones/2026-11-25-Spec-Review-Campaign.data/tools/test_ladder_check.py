# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

# cspell:ignore multirepo
"""Tests for ladder_check.py (stdlib unittest; run with `python3 -I`).

    python3 -I milestones/2026-11-25-Spec-Review-Campaign.data/tools/test_ladder_check.py

Mocks: none. Small synthetic tables test the rule (ledger exclusion, primer
once, de-duplication, overlap handling); the last class runs the script against
the committed master-table.json and checks the protocol's three figures.
"""

import copy
import json
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE))
import ladder_check as lc  # noqa: E402

CO = "~/m/dev/r"


def table() -> dict:
    def cl(name, files, primer):
        return {"name": name, "files": {CO: files}, "primer": {CO: primer}}
    return {"clusters": [
        cl("a", [["a1.md", 400], ["a1.milestones.org", 4000, "L"], ["shared.md", 800]],
           [["p1.md", 1200], ["p2.md", 400]]),
        cl("b", [["b1.md", 2000], ["shared.md", 800], ["p2.md", 400]],
           [["p1.md", 1200], ["p2.md", 400]]),
    ]}


def rung(names, **kw) -> lc.RungSpec:
    base = dict(name="T", target_tokens=1000, clusters=tuple(names), stated_tokens=0,
                stated_spec_files=0, stated_primer_files=0, tolerance=None)
    base.update(kw)
    return lc.RungSpec(**base)


class Rule(unittest.TestCase):
    def test_ledgers_excluded_primer_once_files_deduplicated(self) -> None:
        r = lc.compute_rung(table(), rung(["a", "b"]))
        # spec: a1 400 + shared 800 + b1 2000 (p2 is primer, so dropped from spec)
        # primer: p1 1200 + p2 400 once
        self.assertEqual((r.spec_files, r.primer_files), (3, 2))
        self.assertEqual(r.tokens, (400 + 800 + 2000 + 1200 + 400) // 4)
        self.assertEqual(r.overlap, [(CO, "p2.md")])

    def test_overlap_is_reported_not_forced(self) -> None:
        r = lc.compute_rung(table(), rung(["a", "b"], stated_tokens=1100, stated_spec_files=3,
                                          stated_primer_files=2))
        self.assertEqual(r.tokens, 1200)
        self.assertEqual(r.appendix_b_tokens, (400 + 800 + 2000 + 400 + 1200 + 400) // 4)
        probs = r.problems()
        self.assertTrue(any("computed 1,200 tokens, protocol states 1,100" in p for p in probs), probs)
        self.assertTrue(any("Appendix B" in p for p in probs), probs)

    def test_single_cluster_matches(self) -> None:
        r = lc.compute_rung(table(), rung(["a"], stated_tokens=(400 + 800 + 1200 + 400) // 4,
                                          stated_spec_files=2, stated_primer_files=2))
        self.assertEqual(r.problems(), [])
        self.assertEqual(r.repos, [CO])

    def test_tolerance_band(self) -> None:
        r = lc.compute_rung(table(), rung(["a"], target_tokens=100, tolerance=0.15,
                                          stated_tokens=700, stated_spec_files=2, stated_primer_files=2))
        self.assertTrue(any("outside" in p for p in r.problems()))

    def test_more_than_one_repository_is_flagged(self) -> None:
        t = copy.deepcopy(table())
        t["clusters"][1]["files"]["~/m/dev/other"] = [["x.md", 4]]
        r = lc.compute_rung(t, rung(["a", "b"]))
        self.assertTrue(any("repositories" in p for p in r.problems()))

    def test_unknown_cluster_raises(self) -> None:
        with self.assertRaises(lc.LadderError):
            lc.compute_rung(table(), rung(["nope"]))

    def test_format_line_matches_appendix_b_shape(self) -> None:
        line = lc.format_line(lc.compute_rung(table(), rung(["a"])))
        self.assertRegex(line, r"^T: 2 spec files \+ 2 primer = 4 paths, \d+ tokens, \d\.\d\d of target, repos \[")


class CommittedTable(unittest.TestCase):
    def test_protocol_figures(self) -> None:
        t = json.loads(lc.TABLE.read_text(encoding="utf-8"))
        got = {r.spec.name: r for r in lc.compute_all(t)}
        self.assertEqual({k: v.tokens for k, v in got.items()},
                         {"RS": 62_808, "LD2": 141_667, "LD3": 398_288})
        self.assertEqual({k: (v.spec_files, v.primer_files) for k, v in got.items()},
                         {"RS": (7, 5), "LD2": (18, 5), "LD3": (99, 5)})
        for r in got.values():
            self.assertEqual(r.problems(), [], r.spec.name)

    def test_cli_exit_codes(self) -> None:
        run = lambda *a: subprocess.run([sys.executable, "-I", str(HERE / "ladder_check.py"), *a],
                                        capture_output=True, text=True)
        ok = run()
        self.assertEqual(ok.returncode, 0, ok.stdout + ok.stderr)
        self.assertEqual(len([l for l in ok.stdout.splitlines() if l[:2] in ("RS", "LD")]), 3)
        with tempfile.TemporaryDirectory() as d:
            t = json.loads(lc.TABLE.read_text(encoding="utf-8"))
            for c in t["clusters"]:
                if c["name"] == lc.RS:
                    co = next(iter(c["files"]))
                    c["files"][co][0][1] += 4000  # one more KB of spec: tokens now 63,808
            p = Path(d) / "t.json"
            p.write_text(json.dumps(t), encoding="utf-8")
            bad = run(str(p))
            self.assertEqual(bad.returncode, 1)
            self.assertIn("MISMATCH RS: computed 63,808 tokens, protocol states 62,808", bad.stdout)
            self.assertEqual(run(str(Path(d) / "absent.json")).returncode, 2)
            (Path(d) / "bad.json").write_text("{", encoding="utf-8")
            self.assertEqual(run(str(Path(d) / "bad.json")).returncode, 2)


if __name__ == "__main__":
    unittest.main(verbosity=2)
