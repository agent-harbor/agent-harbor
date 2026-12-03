#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
"""Tests for p2_bench.py and check_p2_results.py, on handmade inputs only.

    python3 test_p2.py

No corpus item, transcript or label is read: VA-P2 scores nothing before
the operator approves its thresholds (p2-preregistration.md). The sentences
below are written here and are not in the corpus. The agent is not called;
its reply parser is tested on literal strings, so no model stands in for it.
"""

from __future__ import annotations

import sys
import unittest
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))
import check_p2_results as c  # noqa: E402
import p2_bench as p  # noqa: E402


class Rules(unittest.TestCase):
    def test_accept(self):
        self.assertEqual(p.rules_verdict("Хайде да играем на Пансион!"), "real")
        self.assertEqual(p.rules_verdict("почваме сега играта на пансион"), "real")

    def test_reject_place_wins_over_accept(self):
        self.assertEqual(p.rules_verdict("да играем в пансиона в Созопол"), "not")

    def test_no_match_is_none(self):
        self.assertIsNone(p.rules_verdict("пансионът е хубав"))

    def test_modes_without_agent(self):
        self.assertEqual(p.verdict("rules", "пансионът е хубав"), {"verdict": "not", "by": "rules"})
        self.assertEqual(p.verdict("rules-then-agent", "хайде да играем на пансион")["by"], "rules")


class AgentReply(unittest.TestCase):
    def test_parse(self):
        self.assertEqual(p.parse_agent_reply('{"verdict": "real", "confidence": 0.9}'), "real")
        self.assertEqual(p.parse_agent_reply('sure: {"verdict":"not"}'), "not")
        self.assertEqual(p.parse_agent_reply("yes, they are starting"), "not")
        self.assertEqual(p.parse_agent_reply('{"verdict": real}'), "not")


class Outage(unittest.TestCase):
    def test_kinds(self):
        import urllib.error
        self.assertTrue(p.is_outage(urllib.error.URLError(ConnectionRefusedError(111, "Connection refused"))))
        self.assertTrue(p.is_outage(urllib.error.HTTPError("u", 503, "loading", {}, None)))
        self.assertFalse(p.is_outage(TimeoutError("timed out")))
        self.assertFalse(p.is_outage(urllib.error.HTTPError("u", 400, "bad", {}, None)))


class Scoring(unittest.TestCase):
    def rows(self, p_real: int, iw_real: int) -> list[dict]:
        base = {"mode": "rules-then-agent", "source": "large-v3", "condition": "clean", "reasoning": "off"}
        out = [{**base, "set": "P", "verdict": "real" if i < p_real else "not", "by": "rules"} for i in range(40)]
        out += [{**base, "set": "I" if i < 16 else "W", "verdict": "real" if i < iw_real else "not",
                 "by": "agent", "latency_s": 0.5} for i in range(36)]
        return out

    def test_viable_at_the_thresholds(self):
        v = c.verdict(c.score(self.rows(36, 2)))
        self.assertTrue(v["viable"], v)

    def test_not_viable_below(self):
        self.assertFalse(c.verdict(c.score(self.rows(35, 2)))["viable"])
        self.assertFalse(c.verdict(c.score(self.rows(40, 3)))["viable"])

    def test_counts(self):
        cell = c.score(self.rows(38, 1))["rules-then-agent/large-v3/clean/off"]
        self.assertEqual((cell["sensitivity_p"]["k"], cell["false_accepts_iw"]["k"], cell["agent_decided"]), (38, 1, 36))


if __name__ == "__main__":
    unittest.main()
