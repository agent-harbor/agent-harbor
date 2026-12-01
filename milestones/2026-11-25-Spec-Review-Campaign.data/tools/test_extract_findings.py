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

    def test_bold_wrapped_heading_layout(self):
        text = ("## **Prioritized findings**\n\n"
                "### **1. HIGH /** `CTFS-Marker.md` **/ \u00a79, \u00a711b.2 \u2014 A partial index can falsely certify**\n\n"
                "**Problem.** It certifies.\n\n"
                "### **2. MEDIUM /** `Other.md` **\u2014 Second title**\n\nBody text of the second.\n\n"
                "## **External dependencies I could not verify**\n\nignored\n")
        got = ef.parse_answer(text)
        self.assertEqual([(f["n"], f["severity"], f["docs"]) for f in got],
                         [(1, "HIGH", ["CTFS-Marker.md"]), (2, "MEDIUM", ["Other.md"])])
        self.assertIn("falsely certify", got[0]["title"])
        self.assertNotIn("*", got[0]["heading"])
        self.assertIn("Body text of the second.", " ".join(got[1]["fields"].values()))

    def test_bold_numbered_paragraph_layout_keeps_the_whole_paragraph(self):
        text = ("## Prioritized findings\n\n"
                "**1. HIGH / `implementation/full-prompt.md` \u00a74 \u2014 There is a path that skips review.** "
                "The text says X and Y.\n\n"
                "**2. MEDIUM / `a.md` \u2014 Second.** More.\n")
        got = ef.parse_answer(text)
        self.assertEqual([f["n"] for f in got], [1, 2])
        self.assertEqual(got[0]["docs"], ["implementation/full-prompt.md"])
        self.assertIn("The text says X and Y.", got[0]["heading"] + " ".join(got[0]["fields"].values()))

    def test_title_first_and_bold_severity_list_layouts(self):
        text = ("## Prioritized findings\n\n### Critical\n\n"
                "**1. CRITICAL \u2014 A proxy compromise becomes a vault compromise** / `specs/Vault.md` \u00a7Q70; `specs/Other.md` \u00a73. "
                "The body follows.\n\n### High\n\n"
                "**2. HIGH \u2014 Revocation has no deadline** / `specs/Cred.md` \u00a74.\n\n"
                "3. **HIGH** / `specs/Session.md` \u2014 \u201cResume\u201d / **Problem:** A resume can lose events.\n")
        got = ef.parse_answer(text)
        self.assertEqual([(f["n"], f["severity"]) for f in got], [(1, "CRITICAL"), (2, "HIGH"), (3, "HIGH")])
        self.assertEqual(got[0]["docs"], ["specs/Vault.md", "specs/Other.md"])
        self.assertEqual(got[0]["title"], "A proxy compromise becomes a vault compromise")
        self.assertEqual(got[1]["title"], "Revocation has no deadline")
        self.assertIn("A resume can lose events.", got[2]["heading"])  # inline label: the whole line is the heading

    def test_lettered_ids_and_severity_section_headers(self):
        text = ("# Review\n\n## **Prioritized findings**\n\n"
                "### **F01 \u2014 CRITICAL / Billing units contradict**\n\n**Location:** `a.md` \u00a71.\n\n"
                "## **HIGH**\n\n### **F-02 \u2014 Production install is not operational**\n\n**Location:** `b.md` \u00a72.\n\n"
                "## **External dependencies**\n\nignored\n")
        got = ef.parse_answer(text)
        self.assertEqual([(f["n"], f["severity"]) for f in got], [(1, "CRITICAL"), (2, "HIGH")])
        self.assertEqual(got[1]["docs"], [])  # the document is in a labelled field, not the heading
        self.assertIn("b.md", got[1]["fields"]["Location"])

    def test_numbered_item_with_the_severity_inside_the_bold_text(self):
        got = ef.parse_answer("## Prioritized findings\n\n1. **CRITICAL \u2014 A shared proxy turns enrollment into reuse.** `specs/R.md` / body\n")
        self.assertEqual([(f["n"], f["severity"]) for f in got], [(1, "CRITICAL")])

    def test_finding_keyword_h2_severity_dotted_and_table_layouts(self):
        text = ("## **Prioritized findings**\n\nFINDING 1 \u00b7 CRITICAL \u00b7 Concurrency and crash recovery\n\n"
                "**Location:** `spec/R.md` \u2192 *The ring*\n\n"
                "# **Prioritized findings**\n\n## **2. HIGH \u2014 Seat billing can silently diverge**\n\nBody.\n\n"
                "## **3. MEDIUM \u2014 Proration is incomplete**\n\nBody.\n\n"
                "## **Review conclusions**\n\nignored\n")
        got = ef.parse_answer(text)
        self.assertEqual([(f["n"], f["severity"]) for f in got], [(1, "CRITICAL"), (2, "HIGH"), (3, "MEDIUM")])
        self.assertEqual(got[1]["title"], "Seat billing can silently diverge")
        dotted = ef.parse_answer("## **1. Prioritized findings**\n\n### **1.1 Arbitrary actions have no boundary**\n\n**Problem**\nx\n\n### **1.2 Second**\n\ny\n\n## **2. Open questions**\n\nignored\n")
        self.assertEqual([(f["n"], f["severity"], f["title"]) for f in dotted],
                         [(1, "UNKNOWN", "Arbitrary actions have no boundary"), (2, "UNKNOWN", "Second")])
        table = ef.parse_answer("## Prioritized findings\n\n### HIGH\n\n| # | Location | Problem | Fix |\n| --- | --- | --- | --- |\n"
                                "| **1** | `xero.md` \u2014 Xero | **Access is workspace-wide** because it is | Fix it |\n"
                                "| **2** | `bank.md` \u2014 Sessions | **The session is reused** | Rotate |\n\n## **External dependencies**\n\nignored\n")
        self.assertEqual([(f["n"], f["severity"], f["docs"]) for f in table],
                         [(1, "HIGH", ["xero.md"]), (2, "HIGH", ["bank.md"])])
        self.assertIn("Access is workspace-wide", table[0]["title"])

    def test_lettered_bold_items_and_severity_on_the_line_after_the_heading(self):
        text = ("## **Prioritized findings**\n\n### **HIGH**\n\n"
                "**H1 /** `specs/Glossary.md` **\u00a7 Tenancy** \u2014 **Conflicting identifier**\n\n**Precise problem:** x\n\n"
                "### **MEDIUM**\n\n**M2 /** `specs/B.md` **\u2014 Second**\n\n## **Review conclusions**\n\nignored\n")
        got = ef.parse_answer(text)
        self.assertEqual([(f["n"], f["severity"], f["docs"]) for f in got],
                         [(1, "HIGH", ["specs/Glossary.md"]), (2, "MEDIUM", ["specs/B.md"])])
        second = ef.parse_answer("# **Prioritized findings**\n\n## **1. Conflicting closure protocols**\n\n"
                                 "HIGH `a/implementation.md` / `review.md`\n\n**Problem**\nTwo commands.\n\n"
                                 "## **2. Fixed iteration is ambiguous**\n\nMEDIUM `b.md`\n\nBody.\n")
        self.assertEqual([(f["n"], f["severity"], f["docs"]) for f in second],
                         [(1, "HIGH", ["a/implementation.md", "review.md"]), (2, "MEDIUM", ["b.md"])])
        self.assertEqual(second[0]["title"], "Conflicting closure protocols")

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
