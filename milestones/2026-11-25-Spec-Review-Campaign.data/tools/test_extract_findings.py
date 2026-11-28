#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
"""Tests for extract_findings.py.

No mocks: the extractor is a pure text-to-data function, so the tests feed it text and, for the
end-to-end case, real files in a temporary directory. The sample reproduces the two answer layouts
seen from ChatGPT Pro on 2026-11-28 (labels `Problem/Trigger/Fix` and `Precise problem/Concrete
scenario/...`); how the service words a layout it has not produced yet is unknown.
"""
import json
import sys
import tempfile
import unittest
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))
import extract_findings as ef  # noqa: E402

SAMPLE = """## Review scope

I read all files.

## Prioritized findings

### 1. HIGH / `Credentials-Management.md` § Placement—Concurrency; `Account-Selection-Test-Strategy.md` W21 / The margin is wrong

**Problem:** Only openings are serialized.

**Trigger:** Several sessions race.

**Fix:** Use one primitive.

### 2. MEDIUM / `Remote-Proxy.md` § Affinity / Copies diverge

**Precise problem:** Three copies exist.

**Concrete scenario:** A fork uses the stale copy.
Second line of the scenario.

### 3. LOW / `A.md` / Typo-level

**Problem:** Small.

## External dependencies I could not verify

Nothing here is a finding.
"""


class Parse(unittest.TestCase):
    def test_findings_severity_docs_and_labelled_fields(self):
        fs = ef.parse_answer(SAMPLE)
        self.assertEqual([f["n"] for f in fs], [1, 2, 3])
        self.assertEqual([f["severity"] for f in fs], ["HIGH", "MEDIUM", "LOW"])
        self.assertEqual(fs[0]["docs"], ["Credentials-Management.md", "Account-Selection-Test-Strategy.md"])
        self.assertEqual(fs[0]["title"], "The margin is wrong")
        self.assertEqual(fs[0]["fields"]["Problem"], "Only openings are serialized.")
        self.assertEqual(fs[0]["fields"]["Fix"], "Use one primitive.")
        self.assertEqual(fs[1]["fields"]["Concrete scenario"],
                         "A fork uses the stale copy.\nSecond line of the scenario.")

    def test_sections_after_the_findings_are_not_findings(self):
        self.assertEqual(len(ef.parse_answer(SAMPLE)), 3)

    def test_unparsed_input_is_reported_not_dropped(self):
        fs = ef.parse_answer("### 1. HIGH / no backticks here / title\n\n**Problem:** x\n")
        self.assertEqual(fs[0]["docs"], [])
        self.assertEqual(fs[0]["severity"], "HIGH")

    def test_a_heading_without_a_known_severity_is_kept_with_severity_unknown(self):
        fs = ef.parse_answer("### 4. SEVERE / `A.md` / t\n\n**Problem:** x\n")
        self.assertEqual(fs[0]["severity"], "UNKNOWN")

    def test_numbered_bold_list_layout_and_critical_severity(self):
        text = ("## Prioritized findings\n\n"
                "1. **CRITICAL / `specs/A.md` §§1, 3 and \u201cX\u201d / Missing scope.**\n\n"
                "   **Problem:** p1\n\n   **Fix:** f1\n\n"
                "2. **HIGH / `B.md` §2 / Merge loses data.**\n\n   **Problem:** p2\n"
                "   1. a numbered step inside the finding\n\n## Other\n")
        fs = ef.parse_answer(text)
        self.assertEqual([f["severity"] for f in fs], ["CRITICAL", "HIGH"])
        self.assertEqual(fs[0]["docs"], ["specs/A.md"])
        self.assertEqual(fs[0]["title"], "Missing scope.")
        self.assertEqual(fs[0]["fields"]["Fix"], "f1")
        self.assertEqual(len(fs), 2)  # the inner "1. a numbered step" is not a finding
        self.assertIn("a numbered step", fs[1]["fields"]["Problem"])

    def test_severity_word_followed_by_a_qualifier_still_counts(self):
        # Seen 2026-11-28: "HIGH \u2014 conditional cloud-deployment blocker / `A.md` \u00a75.2 / t".
        for head, want in (("HIGH \u2014 conditional blocker / `A.md` / t", "HIGH"),
                           ("MEDIUM, narrow / `A.md` / t", "MEDIUM"),
                           ("CRITICAL: bad / `A.md` / t", "CRITICAL"),
                           ("HIGHLY odd / `A.md` / t", "UNKNOWN")):
            fs = ef.parse_answer(f"### 1. {head}\n\n**Problem:** x\n")
            self.assertEqual(fs[0]["severity"], want, head)

    def test_empty_answer_has_no_findings(self):
        self.assertEqual(ef.parse_answer(""), [])


class Directory(unittest.TestCase):
    def test_extracts_every_answer_and_counts_by_severity(self):
        with tempfile.TemporaryDirectory() as t:
            root = Path(t)
            (root / "answers").mkdir()
            (root / "answers" / "c1.md").write_text(SAMPLE)
            (root / "answers" / "c2.md").write_text("### 1. HIGH / `B.md` / t\n\n**Problem:** p\n")
            (root / "answers" / "short.md").write_text("tiny")  # below the answer floor: ignored
            out = ef.extract_dir(root)
            self.assertEqual(sorted(out), ["c1", "c2"])
            self.assertEqual(ef.summary(out), {"clusters": 2, "findings": 4,
                                               "HIGH": 2, "MEDIUM": 1, "LOW": 1})
            ef.write_json(root, out)
            self.assertEqual(len(json.loads((root / "findings.json").read_text())["c1"]), 3)


if __name__ == "__main__":
    unittest.main()
