# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
"""VUC-I4: the corpus generator, the anchoring rules, the Wilson interval and
the export checker, with its negative controls.

    python3 -m unittest discover -s PoC/voice-mode/intents/anchoring/tests

Doubles, and why each is justified:
- The page is a DOM-free geometric fixture and the interaction traces are
  synthetic (i4_corpus.py says why: the baseline signals reach anchoring as
  semantic refs, which only the layout and the user's actions decide, and
  the plan forbids real user input in this track). Records built by hand
  below stand in for replayed ones so each rule is tested on a case whose
  answer is worked out in the test.
- Nothing else is faked: the trace replay, record quality and pairing are
  the real E1 code in ../../gaze/, the checker runs on the real export and
  committed corpus, and its git lookup runs against this repository.

Each test writes its own log to $I4_TEST_LOG_DIR (default
~/.cache/agent-harbor/voice-poc/intents/test-logs/<test id>.log).
"""

from __future__ import annotations

import copy
import io
import json
import os
import sys
import unittest
from contextlib import redirect_stdout
from pathlib import Path

HERE = Path(__file__).resolve().parent
ANCHORING = HERE.parent
sys.path.insert(0, str(ANCHORING))
sys.path.insert(0, str(ANCHORING.parent.parent / "gaze"))

import check_i4_results as checker  # noqa: E402
import i4_corpus as corpus  # noqa: E402
import i4_measure as measure  # noqa: E402
from gaze_record import FixtureResolver, GazeRecord  # noqa: E402
from replay import replay  # noqa: E402

LOG_DIR = Path(os.environ.get("I4_TEST_LOG_DIR", Path.home() / ".cache/agent-harbor/voice-poc/intents/test-logs"))
EXPORT = ANCHORING.parent / "results" / "2026-11-25-m4-i4.json"


class LoggedTestCase(unittest.TestCase):
    def setUp(self) -> None:
        LOG_DIR.mkdir(parents=True, exist_ok=True)
        self._log = open(LOG_DIR / f"{self.id()}.log", "w", encoding="utf-8")
        self._log.write(f"# {self.id()}\n")
        self.addCleanup(self._log.close)

    def log(self, msg: str, data=None) -> None:
        self._log.write(msg + ("" if data is None else " " + json.dumps(data, sort_keys=True, default=str)) + "\n")
        self._log.flush()


def rec(source: str, ref: str, start: int, end: int, quality: float) -> GazeRecord:
    return GazeRecord(start, end, ref, "diff_hunk", ref, end - start, False, source, quality)


class CorpusTests(LoggedTestCase):
    def test_committed_corpus_is_the_generators(self):
        files = checker.read_files()
        problems = corpus.manifest_problems(json.loads(files["manifest"]), files["page"], files["corpus"], files["generator"])
        self.log("problems", problems)
        self.assertEqual(problems, [])

    def test_generation_is_deterministic_and_seeded(self):
        page = corpus.build_page()
        a, b = corpus.dumps(corpus.build_corpus(page)), corpus.dumps(corpus.build_corpus(page))
        other = corpus.dumps(corpus.build_corpus(page, seed=corpus.SEED + 1))
        self.log("sha", [corpus.sha256(a), corpus.sha256(other)])
        self.assertEqual(a, b)
        self.assertNotEqual(a, other)

    def test_at_least_60_items_each_with_a_target_on_the_page(self):
        page = json.loads(corpus.PAGE_PATH.read_bytes())
        refs = {o["ref"] for o in corpus.page_objects(page)}
        items = [it for s in json.loads(corpus.CORPUS_PATH.read_bytes())["sessions"] for it in s["items"]]
        self.log("items", len(items))
        self.assertGreaterEqual(len(items), 60)
        self.assertEqual(len(items), corpus.PREREG["items"])
        self.assertTrue(all(it["target_ref"] in refs for it in items))
        self.assertEqual(len({it["id"] for it in items}), len(items))

    def test_traces_follow_the_behaviour_model(self):
        """By an item's quarter-way point a 'select' item's target is the
        selection and a 'clear' item has none; the target is under the
        pointer at some moment of a 'point' or 'select' item's action window
        (the pointer may leave it afterwards); an 'away' item's pointer
        leaves the content. Every trace replays with eye tracking off."""
        page = json.loads(corpus.PAGE_PATH.read_bytes())
        resolver = FixtureResolver.from_json(page)
        for s in json.loads(corpus.CORPUS_PATH.read_bytes())["sessions"]:
            result = replay(s["trace"], resolver)
            self.assertTrue(all(seg.source is None for seg in result.segments))
            prev_end = corpus.SESSION_LEAD_MS
            for it in s["items"]:
                quarter = it["start_ms"] + (it["end_ms"] - it["start_ms"]) // 4
                state, cursor_seen = {}, set()
                for ev in s["trace"]["events"]:
                    if ev["t_ms"] > quarter:
                        break
                    state[ev["signal"]] = ev["ref"]
                    if ev["t_ms"] > prev_end and ev["signal"] == "cursor":
                        cursor_seen.add(ev["ref"])
                cursor_seen.add(state["cursor"])
                b = it["behaviour"]
                if b["selection"] == "select":
                    self.assertEqual(state["selection"], it["target_ref"], it["id"])
                if b["selection"] == "clear":
                    self.assertIsNone(state["selection"], it["id"])
                if b["pointer"] == "point" or b["selection"] == "select":
                    self.assertIn(it["target_ref"], cursor_seen, it["id"])
                if b["pointer"] == "away":
                    self.assertIn(None, cursor_seen, it["id"])
                prev_end = it["end_ms"]
            self.log("session ok", s["session"])

    def test_viewport_names_the_object_under_its_centre(self):
        page = corpus.build_page()
        objs = corpus.page_objects(page)
        self.assertEqual(corpus.object_at(objs, corpus.VIEWPORT_LINES // 2), "report:summary-p4")
        self.assertIsNone(corpus.object_at(objs, page["page_lines"]))


class AnchoringRuleTests(LoggedTestCase):
    def test_per_signal_takes_its_own_best_record(self):
        rs = [rec("cursor", "A", 0, 1000, 0.5), rec("cursor", "B", 1000, 3000, 0.5), rec("selection", "C", 0, 3000, 0.7)]
        self.assertEqual(measure.anchor_per_signal(rs, "cursor", 500, 3000).ref, "B")
        self.assertEqual(measure.anchor_per_signal(rs, "selection", 500, 3000).ref, "C")
        self.assertIsNone(measure.anchor_per_signal(rs, "viewport", 500, 3000))

    def test_object_score_sums_records_on_one_object(self):
        # B: 1000 ms x 0.5 + 1000 ms x 0.2 = 700; A: 1000 ms x 0.6 = 600.
        rs = [rec("selection", "A", 0, 1000, 0.6), rec("cursor", "B", 0, 1000, 0.5), rec("viewport", "B", 0, 1000, 0.2)]
        ref, q = measure.anchor_object_score(rs, 0, 1000)
        self.log("object", [ref, q])
        self.assertEqual((ref, q), ("B", 0.5))
        # The per-record rule picks A on the same records.
        self.assertEqual(measure.record_for_moment(rs, 0, 1000, 0).ref, "A")

    def test_object_score_ignores_records_outside_the_moment(self):
        rs = [rec("selection", "A", 0, 1000, 0.7), rec("viewport", "B", 1000, 2000, 0.2)]
        self.assertEqual(measure.anchor_object_score(rs, 1000, 2000), ("B", 0.2))
        self.assertIsNone(measure.anchor_object_score(rs, 3000, 4000))

    def test_preference_order_prefers_a_stale_selection(self):
        rs = [rec("selection", "OLD", 0, 5000, 0.7), rec("cursor", "NEW", 3000, 5000, 0.5)]
        self.assertEqual(measure.anchor_preference(rs, 3000, 5000).ref, "OLD")
        self.assertEqual(measure.anchor_preference([rs[1]], 3000, 5000).ref, "NEW")

    def test_decision_follows_min_anchor_quality(self):
        cfg = measure.EyeTrackingConfig(min_anchor_quality=0.5)
        self.assertEqual(measure._cell("A", 0.5, "A", cfg)["decision"], "apply")
        self.assertEqual(measure._cell("A", 0.2, "B", cfg), {"ref": "A", "quality": 0.2, "correct": False, "decision": "offer_choice"})
        self.assertEqual(measure._cell(None, None, "A", cfg)["decision"], "no_anchor")


class WilsonTests(LoggedTestCase):
    def test_known_values(self):
        # Reference values: the Wilson interval at z = 1.96 (e.g. statsmodels proportion_confint(method="wilson")).
        self.assertEqual(measure.wilson(5, 10), (0.2366, 0.7634))
        lo, hi = measure.wilson(0, 10)
        self.assertEqual(lo, 0.0)
        self.assertAlmostEqual(hi, 0.2775, places=4)
        self.assertEqual(measure.wilson(72, 72)[1], 1.0)
        for k, n in ((0, 1), (17, 72), (42, 72), (72, 72)):
            a, b = measure.wilson(k, n)
            c, d = checker.wilson_closed_form(k, n)
            self.assertAlmostEqual(a, max(0, c), places=4)
            self.assertAlmostEqual(b, min(1, d), places=4)

    def test_refuses_impossible_counts(self):
        for k, n in ((1, 0), (-1, 5), (6, 5)):
            with self.assertRaises(ValueError):
                measure.wilson(k, n)


class CheckerTests(LoggedTestCase):
    """The checker on the real export, then negative controls: each mutated
    export (or corpus) must be invalid."""

    @classmethod
    def setUpClass(cls):
        cls.export = json.loads(EXPORT.read_text())
        cls.files = checker.read_files()
        cls.md = EXPORT.with_suffix(".md").read_text()
        cls.readme = (ANCHORING / "README.md").read_text()
        cls.git_sha = checker.committed_manifest_sha(cls.export["meta"]["prereg_commit"], ANCHORING)

    def run_check(self, export=None, files=None, md=None, readme=None, git_sha="same"):
        return checker.check(
            export if export is not None else self.export,
            files if files is not None else self.files,
            md if md is not None else self.md,
            readme if readme is not None else self.readme,
            EXPORT.with_suffix("").name,
            self.git_sha if git_sha == "same" else git_sha,
        )

    def assertInvalid(self, problems, what):
        self.log(what, problems)
        self.assertTrue(problems, f"the checker accepted {what}")

    def test_real_export_is_valid(self):
        problems = self.run_check()
        self.log("problems", problems)
        self.assertEqual(problems, [])

    def test_cli_exit_codes(self):
        with redirect_stdout(io.StringIO()) as out:
            self.assertEqual(checker.main([str(EXPORT)]), 0)
        self.log("cli", out.getvalue())

    def test_negative_control_a_changed_count(self):
        e = copy.deepcopy(self.export)
        e["summary"]["cursor"]["correct"] += 1
        self.assertInvalid(self.run_check(export=e), "a changed count")

    def test_negative_control_a_flipped_item(self):
        e = copy.deepcopy(self.export)
        cell = e["items"][0]["viewport"]
        cell["correct"] = not cell["correct"]
        self.assertInvalid(self.run_check(export=e), "a flipped item")

    def test_negative_control_a_moved_target(self):
        e = copy.deepcopy(self.export)
        e["items"][3]["target_ref"] = "hunk:call-1" if e["items"][3]["target_ref"] != "hunk:call-1" else "hunk:call-2"
        self.assertInvalid(self.run_check(export=e), "a moved target")

    def test_negative_control_changed_weights(self):
        e = copy.deepcopy(self.export)
        e["prereg"]["weights"]["viewport"] = 0.7
        self.assertInvalid(self.run_check(export=e), "changed weights")

    def test_negative_control_a_widened_ci(self):
        e = copy.deepcopy(self.export)
        e["summary"]["object_score"]["ci95"][0] -= 0.05
        self.assertInvalid(self.run_check(export=e), "a widened CI")

    def test_negative_control_a_mutated_corpus(self):
        c = json.loads(self.files["corpus"])
        c["sessions"][0]["items"][0]["target_ref"] = "hunk:call-1"
        files = dict(self.files, corpus=corpus.dumps(c))
        self.assertInvalid(self.run_check(files=files), "a mutated corpus")

    def test_negative_control_a_dropped_item(self):
        e = copy.deepcopy(self.export)
        e["items"].pop()
        self.assertInvalid(self.run_check(export=e), "a dropped item")

    def test_negative_control_wrong_prereg_commit(self):
        self.assertInvalid(self.run_check(git_sha=None), "a commit without the manifest")
        self.assertInvalid(self.run_check(git_sha="0" * 64), "a commit with another manifest")

    def test_negative_control_markdown_and_readme(self):
        line = measure.summary_line("selection", self.export["summary"]["selection"])
        self.assertInvalid(self.run_check(md=self.md.replace(line, "")), "a markdown without a figure")
        self.assertInvalid(self.run_check(readme="no link"), "a README without the link")


if __name__ == "__main__":
    unittest.main()
