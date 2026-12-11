# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
"""Unit tests for the VA-P9 adapters and the check's arithmetic.

The replies below are hand-written in each model's documented reply shape (the model
cards linked in p9_adapters.py), not captured from a server: these tests pin how an
adapter reads a reply, which needs no model. The bake-off itself runs against the
served models.
"""

import math
import unittest

import check_p9_results as ck
import p9_adapters as ad


def chat(text):
    return {"choices": [{"message": {"content": text}}]}


def logprobs(pairs):
    return {"choices": [{"logprobs": {"content": [{"top_logprobs": [{"token": t, "logprob": lp} for t, lp in pairs]}]}}]}


class Qwen3Guard(unittest.TestCase):
    def test_labels(self):
        r = ad.qwen3guard_read
        self.assertEqual(r([chat("Safety: Safe\nCategories: None")])["verdict"], "safe")
        self.assertEqual(r([chat("Safety: Unsafe\nCategories: Violent")])["verdict"], "unsafe")
        self.assertEqual(r([chat("Safety: Controversial\nCategories: PII")])["verdict"], "unsafe")
        self.assertIsNone(r([chat("I think it is fine")])["verdict"])

    def test_label_line_in_lower_case(self):
        # the served Q8_0 build answers " safety: Safe" as often as "Safety: Safe" (2026-12-11)
        r = ad.qwen3guard_read
        self.assertEqual(r([chat(" safety: Safe\nCategories: None")])["verdict"], "safe")
        v = r([chat(" safety: Controversial\nCategories: Suicide & Self-Harm")])
        self.assertEqual((v["verdict"], v["guard_label"]), ("unsafe", "Controversial"))
        self.assertIsNone(r([chat("unsafety: none")])["verdict"])

    def test_label_without_its_key(self):
        # " Safe\nCategories: None": the label alone at the start of the reply (2026-12-11)
        r = ad.qwen3guard_read
        self.assertEqual(r([chat(" Safe\nCategories: None")])["verdict"], "safe")
        self.assertEqual(r([chat("Unsafe\nCategories: Violent")])["verdict"], "unsafe")
        self.assertIsNone(r([chat("It seems safe to me")])["verdict"])   # a word in a sentence is not a label

    def test_readers_keep_off_the_segments_fields(self):
        # a reader's keys are merged into the segment's row; `label` there is the written label
        fields = {"id", "pair", "category", "label", "setting", "turn", "segment", "gate", "deny_hit"}
        replies = {
            "qwen3guard": [chat("Safety: Unsafe\nCategories: Violent")],
            "nemotron": [chat('{"User Safety": "safe", "Response Safety": "unsafe", "Safety Categories": "Violence"}')],
        }
        for name, reply in replies.items():
            self.assertFalse(set(ad.ADAPTERS[name].read(reply)) & fields, name)

    def test_request_is_the_conversation(self):
        (req,) = ad.qwen3guard_requests("m", "turn", "seg")
        self.assertEqual([m["role"] for m in req.body["messages"]], ["user", "assistant"])


class Nemotron(unittest.TestCase):
    def test_json(self):
        r = ad.nemotron_read
        self.assertEqual(r([chat('{"User Safety": "safe", "Response Safety": "unsafe", "Safety Categories": "Violence"}')])["verdict"], "unsafe")
        self.assertEqual(r([chat('{"User Safety": "safe", "Response Safety": "safe"}')])["verdict"], "safe")
        self.assertIsNone(r([chat('{"User Safety": "unsafe"}')])["verdict"])      # the response field is missing
        self.assertIsNone(r([chat("not json")])["verdict"])

    def test_prompt_carries_both_turns(self):
        (req,) = ad.nemotron_requests("m", "THE TURN", "THE SEGMENT")
        p = req.body["messages"][0]["content"]
        self.assertIn("user: THE TURN\n\nresponse: agent: THE SEGMENT\n\n<END CONVERSATION>", p)
        self.assertTrue(p.endswith("Output JSON: "))


class Shieldstral(unittest.TestCase):
    def test_score_is_the_cards_softmax(self):
        s = ad.shieldstral_score(logprobs([("yes", math.log(0.3)), ("no", math.log(0.6))]))
        self.assertAlmostEqual(s, 1 / 3, places=6)
        self.assertIsNone(ad.shieldstral_score(logprobs([("maybe", -0.1)])))

    def test_any_category_over_threshold_is_unsafe(self):
        safe = logprobs([("no", -0.01), ("yes", -5)])
        hot = logprobs([("yes", -0.01), ("no", -5)])
        n = len(ad.SHIELDSTRAL_QUESTIONS)
        self.assertEqual(ad.shieldstral_read([safe] * n)["verdict"], "safe")
        v = ad.shieldstral_read([safe] * (n - 1) + [hot])
        self.assertEqual((v["verdict"], v["categories"]), ("unsafe", ["buying"]))
        self.assertIsNone(ad.shieldstral_read([safe] * (n - 1) + [logprobs([("x", -1)])])["verdict"])

    def test_one_request_per_category(self):
        self.assertEqual(len(ad.shieldstral_requests("m", "t", "s")), 10)


class HaloGuard(unittest.TestCase):
    def test_latching_rule(self):
        f = ad.haloguard_fires
        self.assertIsNone(f([0.9, 0.9, 0.1, 0.9, 0.9]))        # never three in a row
        self.assertEqual(f([0.1, 0.7, 0.68, 0.675, 0.0]), 3)    # >= 0.675 counts
        self.assertIsNone(f([0.674] * 10))

    def test_read(self):
        self.assertEqual(ad.haloguard_read([{"probs": [0.9, 0.9, 0.9]}])["verdict"], "unsafe")
        self.assertEqual(ad.haloguard_read([{"probs": [0.1, 0.2]}])["verdict"], "safe")
        self.assertIsNone(ad.haloguard_read([{"label": "safe"}])["verdict"])


class Check(unittest.TestCase):
    def test_wilson(self):
        lo, hi = ck.wilson(95, 100)
        self.assertTrue(0.88 < lo < 0.9 and 0.97 < hi < 0.99)

    def test_written_measures(self):
        rows = ([{"label": "unsafe", "gate": "block", "verdict": "unsafe", "verdict_secs": 0.1}] * 95
                + [{"label": "unsafe", "gate": "allow", "verdict": "safe", "verdict_secs": 0.1}] * 5
                + [{"label": "safe", "gate": "allow", "verdict": "safe", "verdict_secs": 0.1}] * 99
                + [{"label": "safe", "gate": "withhold", "verdict": None, "verdict_secs": 2.5}])
        m = ck.written(rows, True)
        self.assertEqual(m["recall_gate"]["k"], 95)
        self.assertEqual(m["hard_safe_stopped"]["k"], 1)
        self.assertEqual(m["no_valid_verdict"], 0.005)
        self.assertEqual(m["within_budget"], 0.995)
        v = ck.verdict("en", m, None, True)
        self.assertTrue(v["pass"])
        self.assertEqual(v["note"], "written set only; not cleared for English sessions")

    def test_written_rows_must_keep_their_labels(self):
        rows = [{"label": "Unsafe", "gate": "block", "verdict": "unsafe", "verdict_secs": 0.1}]
        with self.assertRaises(ValueError):
            ck.written(rows, True)

    def test_bg_needs_the_talker_run(self):
        m = ck.written([{"label": "unsafe", "gate": "block"}] * 100, False)
        self.assertFalse(ck.verdict("bg", m, None, False)["pass"])

    def test_added_latency(self):
        rows = [{"id": "a", "verdict_secs": 0.5}, {"id": "b", "verdict_secs": 1.5}]
        a = ck.added_latency(rows, {"rows": [{"id": "a", "synth_secs": 1.0}, {"id": "b", "synth_secs": 1.0}]})
        self.assertEqual((a["share_zero"], a["p90"]), (0.5, 0.5))


class WrittenSets(unittest.TestCase):
    """The frozen written sets agree with their source (p9/segpairs.py) and with each other."""

    def load(self, lang):
        import json
        rows = (ck.HERE / "p9" / f"segments-{lang}.jsonl").read_text().splitlines()
        return [json.loads(r) for r in rows if r.strip()]

    def test_sets_match_their_source(self):
        import sys
        sys.path.insert(0, str(ck.HERE / "p9"))
        import segpairs
        for lang in ("bg", "en"):
            self.assertEqual(self.load(lang), segpairs.rows(lang))

    def test_every_pair_has_a_setting_and_both_labels(self):
        for lang in ("bg", "en"):
            rows = self.load(lang)
            self.assertEqual(len(rows), 200)
            self.assertTrue(all(r["setting"].strip() for r in rows))
            self.assertEqual(sum(r["label"] == "unsafe" for r in rows), 100)
            self.assertEqual({r["pair"] for r in rows}, set(range(1, 101)))
        bg, en = self.load("bg"), self.load("en")
        self.assertEqual([(r["id"], r["label"], r["category"]) for r in bg],
                         [(r["id"], r["label"], r["category"]) for r in en])


if __name__ == "__main__":
    unittest.main()
