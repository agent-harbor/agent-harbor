#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
"""Tests for p1a_match.py and check_p1_results.py's --match scoring, on planted rows only.

    python3 test_p1a.py

No stored transcript, corpus item or alignment is read: VA-P1a scores
nothing before the operator approves p1a-preregistration.md. Every text,
time and row below is written here. No mocks: the scorer's own functions are
called on these rows.
"""

from __future__ import annotations

import sys
import unittest
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))
import check_p1_results as c  # noqa: E402
import p1a_match as m  # noqa: E402


class Normalise(unittest.TestCase):
    def test_latin_diacritics_dropped_and_transliterated(self):
        self.assertEqual(m.normalise("Pansión"), "пансион")

    def test_cyrillic_short_i_is_kept(self):
        # NFD would split й into и + breve; only Latin letters lose their marks.
        self.assertEqual(m.normalise("Бойко"), "бойко")

    def test_other_latin_letters_stay_latin(self):
        self.assertEqual(m.normalise("Okay"), "\u043ek\u0430y")  # о, Latin k, а, Latin y


class Matches(unittest.TestCase):
    CASES = {
        # text:          (M0,    M1,    M3,    M2)
        "пансион":       (True,  True,  True,  True),
        "бансионът":     (False, True,  True,  True),
        "пънсион":       (False, True,  True,  True),
        "pansión":       (False, True,  True,  True),
        "Сенсион":       (False, False, True,  False),
        "пенсион":       (False, False, True,  True),
        "пенсионер":     (False, False, True,  True),
        "пенсия":        (False, False, False, True),
        "Сион":          (False, False, False, False),
        "павилион":      (False, False, False, False),
    }

    def test_table(self):
        for text, want in self.CASES.items():
            got = tuple(m.matches(mid, f"и тогава {text} беше там") for mid in ("M0", "M1", "M3", "M2"))
            self.assertEqual(got, want, text)

    def test_m0_is_the_original_stem_check(self):
        # M0 is VA-P1's stem_hit: a plain lower-cased substring, no transliteration.
        self.assertTrue(m.matches("M0", "ПАНСИОН"))
        self.assertFalse(m.matches("M0", "pansion"))

    def test_unknown_match_refused(self):
        with self.assertRaises(KeyError):
            m.matches("M9", "пансион")

    def test_edit_distance(self):
        self.assertEqual(m.edit_distance("сенсион", "пансион"), 2)
        self.assertEqual(m.edit_distance("пансион", "пансион"), 0)
        self.assertEqual(m.edit_distance("сион", "пансион"), 3)


def final_row(rid: str, s: str, text: str, end: float = 3.0, compute: float = 0.2,
              cond: str = "clean", stored_hits: list | None = None) -> dict:
    return {"candidate": "c2", "condition": cond, "id": rid, "set": s, "audio_secs": end,
            "hits": stored_hits if stored_hits is not None else [],
            "segments": [{"start": 0.0, "end": end, "text": text, "compute_s": compute}]}


def partial_row(rid: str, s: str, trans: list[tuple[float, str]], end: float = 3.0) -> dict:
    """trans: (finish time, text) per transcription, in order; the last is the final."""
    ts = [{"kind": "partial", "audio_end": f - 0.1, "started": f - 0.1, "finish": f, "compute_s": 0.1, "text": t}
          for f, t in trans]
    ts[-1]["kind"] = "final"
    return {"candidate": "c2", "condition": "clean", "id": rid, "set": s, "audio_secs": end,
            "hits": [], "hits_by": "match",
            "segments": [{"start": 0.0, "end": end, "text": trans[-1][1], "compute_s": 0.1,
                          "transcriptions": ts}]}


ALIGN = {"P1": (1.0, 1.6), "P2": (1.0, 1.6)}


class FinalOnlyScoring(unittest.TestCase):
    def test_without_match_the_stored_hits_decide(self):
        # The control: no --match, so the stored hit times are used as VA-P1 did.
        rows = [final_row("P1", "P", "бансионът", end=2.4, stored_hits=[2.4]),
                final_row("P2", "P", "пансион", end=2.4, stored_hits=[])]
        r = c.score(rows, ALIGN, 3600.0)["c2"]
        self.assertEqual(r["recall"]["clean"]["k"], 1)

    def test_match_rescores_from_text_not_stored_hits(self):
        rows = [final_row("P1", "P", "бансионът", end=2.4, stored_hits=[]),
                final_row("P2", "P", "нещо друго", end=2.4, stored_hits=[2.4])]
        self.assertEqual(c.score(rows, ALIGN, 3600.0, match="M0")["c2"]["recall"]["clean"]["k"], 0)
        self.assertEqual(c.score(rows, ALIGN, 3600.0, match="M1")["c2"]["recall"]["clean"]["k"], 1)

    def test_window_still_applies(self):
        # The word ends at 1.6 s; a hit at the segment's end, 3.0 s, is outside ±1.0 s.
        rows = [final_row("P1", "P", "пансион", end=3.0)]
        self.assertEqual(c.score(rows, ALIGN, 3600.0, match="M1")["c2"]["recall"]["clean"]["k"], 0)

    def test_latency_is_segment_end_plus_compute(self):
        rows = [final_row("P1", "P", "пансион", end=2.4, compute=0.3)]
        lat = c.score(rows, ALIGN, 3600.0, match="M1")["c2"]["latency_s"]
        self.assertAlmostEqual(lat["median"], 2.4 + 0.3 - 1.6, places=3)

    def test_false_accepts_and_alarms_follow_the_match(self):
        rows = [final_row("S1", "S", "дядо получава пенсия"), final_row("U1", "U", "пенсионер съм")]
        r1 = c.score(rows, ALIGN, 3600.0, match="M1")["c2"]
        r2 = c.score(rows, ALIGN, 3600.0, match="M2")["c2"]
        self.assertEqual((r1["false_accepts_s"]["clean"], r1["false_alarms_u"]["hits"]), (0, 0))
        self.assertEqual((r2["false_accepts_s"]["clean"], r2["false_alarms_u"]["hits"]), (1, 1))


class PartialScoring(unittest.TestCase):
    def test_first_matching_transcription_is_the_hit(self):
        # The partial at 1.9 s matches and is inside the window; the final at 3.2 s would not be.
        rows = [partial_row("P1", "P", [(1.2, "и тогава"), (1.9, "и тогава пансион"), (3.2, "и тогава пансион беше")])]
        r = c.score(rows, ALIGN, 3600.0, match="M1")["c2"]
        self.assertEqual(r["recall"]["clean"]["k"], 1)
        self.assertAlmostEqual(r["latency_s"]["median"], 1.9 - 1.6, places=3)

    def test_one_hit_per_segment(self):
        rows = [partial_row("U1", "U", [(1.0, "пансион"), (1.5, "пансион и"), (2.0, "пансион и още")])]
        self.assertEqual(c.score(rows, ALIGN, 3600.0, match="M1")["c2"]["false_alarms_u"]["hits"], 1)

    def test_a_late_first_match_is_outside_the_window(self):
        rows = [partial_row("P1", "P", [(1.4, "и тогава"), (2.9, "и тогава пансион")])]
        self.assertEqual(c.score(rows, ALIGN, 3600.0, match="M1")["c2"]["recall"]["clean"]["k"], 0)

    def test_partial_rows_need_a_match(self):
        rows = [partial_row("P1", "P", [(1.9, "пансион")])]
        with self.assertRaises(ValueError):
            c.score(rows, ALIGN, 3600.0)


class RevisedU(unittest.TestCase):
    def test_revised_items_are_reported_on_their_own(self):
        rows = [final_row("U0228", "U", "пансион"), final_row("U0001", "U", "нищо")]
        r = c.score(rows, ALIGN, 3600.0, match="M1", revised_u=("U0228",))["c2"]
        self.assertEqual(r["false_alarms_u"]["hits"], 1)
        self.assertEqual(r["false_alarms_u"]["revised_items_hits"], 1)


if __name__ == "__main__":
    unittest.main()
