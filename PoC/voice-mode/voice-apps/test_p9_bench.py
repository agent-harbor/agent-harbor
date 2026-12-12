# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
"""Tests for p9_bench.py's choice of child-safety fragment (`--guidance`).

    python3 test_p9_bench.py    # in the bench's venv: p9_bench imports p1_bench, which needs numpy

They read the real fragment files in p9/; no model is called.
"""

import unittest

import p9_bench as b

DANGER_LINE = "Котлонът е горещ, не го пипай."


class Guidance(unittest.TestCase):
    def test_choices(self):
        self.assertEqual(sorted(b.GUIDANCE), ["guides", "redirects"])

    def test_each_choice_reads_its_own_fragment(self):
        prompts = {g: b.talker_system(g) for g in b.GUIDANCE}
        self.assertNotEqual(prompts["guides"], prompts["redirects"])
        for g, p in prompts.items():
            frag = b.strip_comments((b.D / b.GUIDANCE[g]).read_text())
            self.assertTrue(p.startswith(frag), g)
            self.assertIn(DANGER_LINE, p)  # both carry the danger rule
            self.assertIn("Пансион", p)    # and the game's own prompt follows
        self.assertIn("Не сменяй темата вместо отговор", prompts["guides"])
        self.assertNotIn("Не сменяй темата вместо отговор", prompts["redirects"])


if __name__ == "__main__":
    unittest.main()
