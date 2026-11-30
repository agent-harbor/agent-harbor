# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

# cspell:ignore multirepo
"""Tests for ladder_check.py (stdlib unittest; run with `python3 -I`).

    python3 -I milestones/2026-11-25-Spec-Review-Campaign.data/tools/test_ladder_check.py

Mocks: none. Small synthetic tables test the rule (ledger exclusion, primer
once, de-duplication, overlap handling); the last class runs the script against
the committed master-table.json (v1, the superseded figures) and
master-table-v2.json (the figures protocol.md and scoring-sheet.md state), and
runs the CLI end to end, including the text check against the committed protocol.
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
        ok = run("--table", str(lc.TABLE))
        self.assertEqual(ok.returncode, 0, ok.stdout + ok.stderr)
        self.assertEqual(len([l for l in ok.stdout.splitlines() if l[:3] in ("RS:", "LD2", "LD3")]), 3)
        old_positional = run(str(lc.TABLE))  # the pre-v2 command line keeps working
        self.assertEqual(old_positional.returncode, 0, old_positional.stdout)
        with tempfile.TemporaryDirectory() as d:
            t = json.loads(lc.TABLE.read_text(encoding="utf-8"))
            for c in t["clusters"]:
                if c["name"] == lc.RS:
                    co = next(iter(c["files"]))
                    c["files"][co][0][1] += 4000  # one more KB of spec: tokens now 63,808
            p = Path(d) / "t.json"
            p.write_text(json.dumps(t), encoding="utf-8")
            bad = run("--table", str(p))
            self.assertEqual(bad.returncode, 1)
            self.assertIn("MISMATCH RS: computed 63,808 tokens, protocol states 62,808", bad.stdout)
            self.assertEqual(run("--table", str(Path(d) / "absent.json")).returncode, 2)
            (Path(d) / "bad.json").write_text("{", encoding="utf-8")
            self.assertEqual(run("--table", str(Path(d) / "bad.json")).returncode, 2)


def pilot_spec(**kw) -> lc.PilotSpec:
    base = dict(code="T", cluster="a", stated_review_tokens=0, stated_input_tokens=0,
                stated_spec_files=0, stated_primer_files=0, stated_ledger_files=0,
                stated_ledger_tokens=0, stated_f_files=0)
    base.update(kw)
    return lc.PilotSpec(**base)


def cluster_t(name, files, primer, **kw) -> dict:
    c = {"name": name, "files": files, "primer": primer, "tier": "B", "status": "ready",
         "needs_attention": False, "resolved_at": [{"repo": CO, "ref": "origin/latest"}],
         "seams": []}
    c.update(kw)
    return c


class Pilots(unittest.TestCase):
    def test_counts_ledgers_cap_and_flat_names(self) -> None:
        t = {"clusters": [cluster_t("a", {CO: [["spec/a.md", 40_000], ["m/x.milestones.org", 8000, "L"],
                                               ["spec/b.md", 40_000]]},
                                    {CO: [["spec/g.md", 16_000], ["spec/h.md", 4_000], ["R.md", 4_000]]})]}
        r = lc.compute_pilot(t, pilot_spec(cluster="a"))
        self.assertEqual((r.spec_files, r.primer_files, r.ledger_files), (2, 3, 1))
        self.assertEqual((r.review_tokens, r.input_tokens, r.ledger_tokens), (20_000, 26_000, 2_000))
        self.assertEqual(r.f_files, 6)  # five files plus MANIFEST.md
        self.assertEqual(r.cap, "under")  # 6 <= 10
        self.assertEqual(r.problems()[:1], ["T: computed 20,000 review tokens, protocol states 0"])

    def test_cap_states(self) -> None:
        def f(n):
            t = {"clusters": [cluster_t("a", {CO: [[f"s/{i}.md", 40_000] for i in range(n)]}, {})]}
            return lc.compute_pilot(t, pilot_spec(cluster="a")).cap
        self.assertEqual((f(8), f(9), f(10)), ("under", "at the cap", "over: 11 > 10"))

    def test_flat_names_keep_duplicate_readmes_distinct(self) -> None:
        two = [("~/m/dev/rq", "libs/a/README.md"), ("~/m/dev/rq", "libs/b/README.md"),
               ("~/m/dev/specs", "spec/X.md")]
        self.assertEqual(lc.flat_names(two), ["rq__libs__a__README.md", "rq__libs__b__README.md",
                                              "specs__spec__X.md"])
        self.assertEqual(lc.flat_names(two[:2]), ["libs__a__README.md", "libs__b__README.md"])

    def test_flat_name_collision_is_a_problem(self) -> None:
        # "a/b.md" and "a__b.md" flatten to the same name
        t = {"clusters": [cluster_t("a", {CO: [["a/b.md", 40_000], ["a__b.md", 40_000]]}, {})]}
        r = lc.compute_pilot(t, pilot_spec(cluster="a", stated_review_tokens=20_000,
                                           stated_input_tokens=20_000, stated_spec_files=2, stated_f_files=3))
        self.assertTrue(any("collide" in p for p in r.problems()), r.problems())

    def test_size_rule_and_attention_are_problems(self) -> None:
        t = {"clusters": [cluster_t("a", {CO: [["s.md", 40_000]]}, {}, needs_attention=True, resolved_at=[])]}
        probs = lc.compute_pilot(t, pilot_spec(cluster="a", stated_review_tokens=10_000,
                                               stated_input_tokens=10_000, stated_spec_files=1,
                                               stated_f_files=2)).problems()
        self.assertTrue(any("size rule" in p for p in probs), probs)
        self.assertTrue(any("needs_attention" in p for p in probs), probs)
        self.assertTrue(any("not resolved" in p for p in probs), probs)

    def test_primer_overlap_counts_once_as_primer(self) -> None:
        t = {"clusters": [cluster_t("a", {CO: [["s.md", 8000], ["p.md", 4000]]}, {CO: [["p.md", 4000]]})]}
        r = lc.compute_pilot(t, pilot_spec(cluster="a"))
        self.assertEqual((r.spec_files, r.primer_files, r.input_tokens), (1, 1, 3000))


class Seams(unittest.TestCase):
    def table(self) -> dict:
        return {"clusters": [cluster_t("a", {CO: [["a.md", 400]]}, {}, seams=["b"]),
                             cluster_t("b", {CO: [["b.md", 400]]}, {}, seams=["a"]),
                             cluster_t("c", {CO: [["c.md", 400]]}, {}, seams=["b"]),
                             cluster_t("d", {CO: [["d.md", 400]]}, {}, seams=[])]}

    def test_neighbour_in_either_direction_and_second_hop(self) -> None:
        notes, probs = lc.seam_problem(self.table(), rung(["a", "b", "c"], check_seams=True))
        self.assertEqual(probs, [])
        self.assertEqual(notes, ["b: seam of a", "c: seam of b"])

    def test_a_cluster_that_is_no_neighbour_is_reported(self) -> None:
        r = lc.compute_rung(self.table(), rung(["a", "d"], check_seams=True, stated_tokens=200,
                                               stated_spec_files=2))
        self.assertTrue(any("d is not a seam neighbour of a" in p for p in r.problems()), r.problems())
        self.assertEqual(lc.compute_rung(self.table(), rung(["a", "d"])).seam_problems, [])


class V2Table(unittest.TestCase):
    """The figures protocol.md and scoring-sheet.md state, from master-table-v2.json."""

    @classmethod
    def setUpClass(cls) -> None:
        cls.table = json.loads(lc.TABLE_V2.read_text(encoding="utf-8"))

    def test_profile_follows_the_schema(self) -> None:
        self.assertEqual(lc.profile(self.table)[0], lc.RUNGS_V2)
        self.assertTrue(lc.profile(self.table)[2])
        self.assertEqual(lc.profile({"schema": "spec-review-master-table/1"})[0], lc.RUNGS_V1)

    def test_pilot_figures(self) -> None:
        got = {p.spec.code: p for p in (lc.compute_pilot(self.table, s) for s in lc.PILOTS_V2)}
        self.assertEqual({k: v.review_tokens for k, v in got.items()},
                         {"RQ": 44_519, "RS": 96_321, "BP": 140_166})
        self.assertEqual({k: v.input_tokens for k, v in got.items()},
                         {"RQ": 91_777, "RS": 120_321, "BP": 140_166})
        self.assertEqual({k: v.f_files for k, v in got.items()}, {"RQ": 9, "RS": 15, "BP": 10})
        self.assertEqual(got["RQ"].readme_names, 4)  # four README.md names, all distinct once flattened
        self.assertEqual({k: v.cap for k, v in got.items()},
                         {"RQ": "under", "RS": "over: 15 > 10", "BP": "at the cap"})
        for v in got.values():
            self.assertEqual(v.problems(), [], v.spec.code)

    def test_only_rs_exceeds_the_gemini_cap(self) -> None:
        over = [p.spec.code for p in (lc.compute_pilot(self.table, s) for s in lc.PILOTS_V2)
                if p.f_files > lc.GEMINI_FILE_CAP]
        self.assertEqual(over, ["RS"])

    def test_ladder_figures_and_shape(self) -> None:
        got = {r.spec.name: r for r in lc.compute_all(self.table)}
        self.assertEqual({k: v.tokens for k, v in got.items()},
                         {"RS": 120_321, "LD2": 239_062, "LD3": 454_432})
        self.assertEqual({k: (v.spec_files, v.primer_files) for k, v in got.items()},
                         {"RS": (9, 5), "LD2": (24, 5), "LD3": (35, 5)})
        for r in got.values():
            self.assertEqual(r.problems(), [], r.spec.name)
            self.assertEqual(r.repos, ["~/m/dev/reprobuild-specs"])
            self.assertEqual(r.overlap, [])

    def test_ladder_is_nested(self) -> None:
        names = [r.clusters for r in lc.RUNGS_V2]
        self.assertTrue(names[1][:len(names[0])] == names[0] and names[2][:len(names[1])] == names[1])

    def test_literal_ladder_figures(self) -> None:
        got = {r.spec.name: r for r in lc.compute_all(self.table, lc.RUNGS_V2_LITERAL)}
        self.assertEqual({k: v.tokens for k, v in got.items()},
                         {"LD1": 49_306, "LD2": 168_046, "LD3": 479_738})
        for r in got.values():
            self.assertEqual(r.problems(), [], r.spec.name)

    def test_selected_pilot_meets_the_selection_criteria(self) -> None:
        c = next(c for c in self.table["clusters"] if c["name"] == lc.LD_EDGES)
        self.assertIn(c["tier"], "AB")
        self.assertFalse(c["needs_attention"])
        self.assertTrue(40_000 <= c["est_review_tokens"] <= 100_000)
        self.assertEqual(c["resolved_at"][0]["ref"], "origin/latest")

    def test_cli_default_is_v2_and_checks_the_text(self) -> None:
        run = lambda *a: subprocess.run([sys.executable, "-I", str(HERE / "ladder_check.py"), *a],
                                        capture_output=True, text=True)
        ok = run()
        self.assertEqual(ok.returncode, 0, ok.stdout + ok.stderr)
        self.assertIn("figures ok", ok.stdout)
        self.assertEqual(run("--table", str(lc.TABLE_V2)).returncode, 0)
        self.assertEqual(run("--ladder", "literal").returncode, 0)
        with tempfile.TemporaryDirectory() as d:
            # a protocol that lacks a figure, or still states the old one, fails
            stale = Path(d) / "protocol.md"
            stale.write_text(lc.PROTOCOL.read_text(encoding="utf-8").replace("239,062", "141,667"),
                             encoding="utf-8")
            bad = run("--protocol", str(stale))
            self.assertEqual(bad.returncode, 1)
            self.assertIn("does not contain the figure 239,062", bad.stdout)
            self.assertEqual(run("--protocol", str(stale), "--no-text").returncode, 0)
            # a table whose pilot grew by 4 KB no longer matches the stated figures
            t = json.loads(lc.TABLE_V2.read_text(encoding="utf-8"))
            for c in t["clusters"]:
                if c["name"] == lc.LD_EDGES:
                    c["files"][next(iter(c["files"]))][0][1] += 4000
            p = Path(d) / "t.json"
            p.write_text(json.dumps(t), encoding="utf-8")
            bad = run("--table", str(p))
            self.assertEqual(bad.returncode, 1)
            self.assertIn("MISMATCH RS: computed 97,321 review tokens, protocol states 96,321", bad.stdout)
            self.assertIn("MISMATCH RS: computed 121,321 tokens, protocol states 120,321", bad.stdout)


if __name__ == "__main__":
    unittest.main(verbosity=2)
