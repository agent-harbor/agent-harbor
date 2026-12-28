#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
"""Tests for C6's tools (../p1b-preregistration.md), without generating, training or scoring.

    python3 test_c6.py      # needs numpy (the VA-P1 bench environment)

No clip is rendered, no model is loaded and no corpus audio is read. The
corpus's texts are read once, by the same overlap check the generator runs
at start-up, so a failure here is a failure the run would refuse on.

Stand-ins, deliberate: `FakeVoice` has only a phoneme map and a phonemiser,
because what is tested is the drop rule for missing symbols, which must not
depend on a TTS model; the fetch tests use a planted spec and a planted file
instead of the 60 MB voices.
"""

from __future__ import annotations

import hashlib
import json
import random
import sys
import tempfile
import unittest
from pathlib import Path

import numpy as np

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE))
sys.path.insert(0, str(HERE.parent))
import fetch  # noqa: E402
import gate  # noqa: E402
import gen_clips as g  # noqa: E402
import run_c6  # noqa: E402
import texts as tx  # noqa: E402


class Overlap(unittest.TestCase):
    CORPUS = ["дядо получава пенсия всеки месец", "добре, започваме играта на пансион",
              "децата обичат да играят навън всеки ден"]
    S_WORDS = {"дядо", "получава", "пенсия", "всеки", "месец"}

    def test_a_corpus_sentence_is_refused(self):
        p = tx.overlap_problems(["Дядо получава пенсия, всеки месец!"], self.CORPUS, [], self.S_WORDS, ())
        self.assertTrue(any("is a corpus or C5 text" in x for x in p), p)

    def test_containing_a_corpus_sentence_is_refused(self):
        p = tx.overlap_problems(["слушай добре започваме играта на пансион"], self.CORPUS, [], self.S_WORDS, ())
        self.assertTrue(any("contains a corpus text" in x for x in p), p)

    def test_five_shared_words_are_refused(self):
        p = tx.overlap_problems(["вчера децата обичат да играят навън"], self.CORPUS, [], self.S_WORDS, ())
        self.assertTrue(any("five words" in x for x in p), p)

    def test_a_c5_phrase_is_refused(self):
        p = tx.overlap_problems(["хайде пансион"], [], ["хайде пансион"], set(), ())
        self.assertTrue(any("C5" in x for x in p), p)

    def test_near_miss_rules(self):
        p = tx.overlap_problems([], self.CORPUS, [], self.S_WORDS, ("пенсия", "мисия"))
        self.assertEqual(sum("пенсия" in x for x in p), 2, p)
        self.assertFalse(any("мисия" in x for x in p), p)

    def test_a_new_sentence_passes(self):
        self.assertEqual(tx.overlap_problems(["брат ми чухме за малкия пансион"], self.CORPUS, [], self.S_WORDS, ()),
                         [])

    def test_the_real_texts_pass_against_the_real_corpus(self):
        corpus, s_words = tx.corpus_texts()
        self.assertGreater(len(corpus), 900)
        rng = random.Random(g.SEED)
        sample = ([tx.positive(rng) for _ in range(5000)] + [tx.near_miss(rng, tx.NEAR_MISSES) for _ in range(3000)]
                  + [tx.continuation(rng) for _ in range(2000)] + [" ".join(tx.validation(rng)) for _ in range(2000)])
        self.assertEqual(tx.overlap_problems(sample, corpus, tx.c5_texts(), s_words, tx.NEAR_MISSES), [])

    def test_positives_end_on_a_trigger(self):
        rng = random.Random(1)
        for _ in range(200):
            self.assertIn(tx.positive(rng).split()[-1], tx.TRIGGERS)
            head, tail = tx.validation(rng)
            self.assertIn(head.split()[-1], tx.TRIGGERS)
            self.assertTrue(tail)


class Voices(unittest.TestCase):
    SPEC = json.loads(fetch.VOICES.read_text())

    def test_tetiana_is_never_a_training_speaker(self):
        names = [f"{v['key']}-s{s}" for v, s in g.speakers(self.SPEC, "training", None)]
        self.assertIn("uk_UA-ukrainian_tts-medium-s0", names)
        self.assertIn("uk_UA-ukrainian_tts-medium-s1", names)
        self.assertNotIn("uk_UA-ukrainian_tts-medium-s2", names)
        self.assertEqual(len(names), 6)
        self.assertEqual(self.SPEC["voices"][4]["speaker_names"]["tetiana"], 2)

    def test_gate_covers_both_roles(self):
        self.assertEqual(len(g.speakers(self.SPEC, "gate", None)), 8)

    def test_gate_filter_drops_failed_speakers(self):
        kept = {f"{v['key']}-s{s}": True for v, s in g.speakers(self.SPEC, "gate", None)}
        kept["ru_RU-denis-medium-s0"] = False
        names = [f"{v['key']}-s{s}" for v, s in g.speakers(self.SPEC, "training", {"kept": kept})]
        self.assertNotIn("ru_RU-denis-medium-s0", names)
        self.assertEqual(len(names), 5)

    def test_no_unusable_licence(self):
        for v in self.SPEC["voices"]:
            self.assertIn(v["licence"], {"CC0", "CC-BY-4.0", "Apache-2.0"}, v["key"])
        self.assertIn("ru_RU-ruslan-medium", self.SPEC["not_used"])


class Fetch(unittest.TestCase):
    def test_a_changed_file_is_reported(self):
        with tempfile.TemporaryDirectory() as d:
            data = b"planted voice bytes"
            good = {"sha256": hashlib.sha256(data).hexdigest(), "bytes": len(data), "path": "x"}
            spec = {"voices": [{"files": {"v.onnx": good}}]}
            Path(d, "v.onnx").write_bytes(data)
            self.assertEqual(fetch.problems_in(spec, Path(d)), [])
            Path(d, "v.onnx").write_bytes(data + b"!")
            self.assertEqual(fetch.problems_in(spec, Path(d)), ["v.onnx differs from voices.json"])
            Path(d, "v.onnx").unlink()
            self.assertEqual(fetch.problems_in(spec, Path(d)), ["v.onnx is missing"])


class FakeConfig:
    phoneme_id_map = {"п": [1], "а": [2], "н": [3], "с": [4], "и": [5], "о": [6], " ": [7]}


class FakeVoice:
    config = FakeConfig()

    def phonemize(self, text):
        return [list(text)]


class Symbols(unittest.TestCase):
    def test_missing_symbols_are_listed(self):
        self.assertEqual(g.missing_symbols(FakeVoice(), "пансион"), [])
        self.assertEqual(g.missing_symbols(FakeVoice(), "пансионът"), ["т", "ъ"])

    def test_trim_drops_edge_silence_only(self):
        x = np.array([0, 0.001, 0.5, 0.0, 0.3, 0.002, 0], dtype=np.float32)
        self.assertEqual(list(g.trim(x)), [0.5, 0.0, 0.3])


class Gate(unittest.TestCase):
    ROLES = {"a-s0": "training", "v-s0": "validation", "w-s0": "validation"}

    def test_twenty_of_forty_keeps(self):
        d = gate.decide({"a-s0": 20, "v-s0": 19, "w-s0": 40}, self.ROLES)
        self.assertEqual(d["kept"], {"a-s0": True, "v-s0": False, "w-s0": True})
        self.assertFalse(d["stop"])

    def test_stop_when_every_validation_speaker_fails(self):
        self.assertTrue(gate.decide({"a-s0": 40, "v-s0": 3, "w-s0": 0}, self.ROLES)["stop"])


class Threshold(unittest.TestCase):
    TABLE = [[0.05, 3.0], [0.1, 1.2], [0.2, 1.0], [0.3, 0.6], [0.4, 0.4]]

    def test_lowest_threshold_at_or_below_one_per_hour(self):
        self.assertEqual(run_c6.choose(self.TABLE, run_c6.FA_TARGET_PER_HOUR), 0.2)
        self.assertEqual(run_c6.choose(self.TABLE, run_c6.C5_TARGET_PER_HOUR), 0.4)
        self.assertIsNone(run_c6.choose([[0.5, 2.0]], 1.0))

    def test_validation_window(self):
        self.assertTrue(run_c6.in_window([2.5], 1.0, 1.6))
        self.assertFalse(run_c6.in_window([2.7], 1.0, 1.6))
        self.assertFalse(run_c6.in_window([], 1.0, 1.6))


if __name__ == "__main__":
    unittest.main()
