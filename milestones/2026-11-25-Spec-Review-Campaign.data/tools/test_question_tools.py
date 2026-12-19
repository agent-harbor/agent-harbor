# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
"""Tests for the question submission and answer ingestion tools.

They run on real files in a temporary directory and mock nothing: the tools only read and write text files, and the one
external call (`fleet-ask quick`) is built as an argument list that the tests inspect without running it.
"""
import json
import sys
import tempfile
import unittest
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))
import ingest_fleet_answers as ing  # noqa: E402
import submit_open_questions as sub  # noqa: E402

NUMBERED = """# Q-1 Must it be bounded?

## Question

Must the builders run in bounded memory?

## Options

1. **Bounded (recommended).** Flush bounded runs, merged at close.
2. **Unbounded.** State the ceiling; no code change.

**Recommendation.** Option 1.

## Answer
"""

INLINE = """# Q-2 Who carries the risk?

## Question

Who carries the risk?

## Options, recommendation and drafted wording

**Options.** **A.** Vendor risk: the pilot records a fresh run. **B.** Customer risk: the customer supplies the recording.

**Recommendation.** B.

## Answer
"""


class Submit(unittest.TestCase):
    def test_numbered_options_split_into_label_and_implication(self):
        opts = sub.parse_options(NUMBERED)
        self.assertEqual([o[0] for o in opts], ["Bounded (recommended)", "Unbounded"])
        self.assertIn("Flush bounded runs", opts[0][1])

    def test_inline_lettered_options_are_found(self):
        self.assertEqual([o[0] for o in sub.parse_options(INLINE)], ["Vendor risk", "Customer risk"])

    def test_a_file_without_options_becomes_a_free_text_question(self):
        q = sub.build("Q-3", "# Q-3 What now?\n\n## Question\n\nWhat now?\n\n## Answer\n")
        self.assertEqual(q["options"], [])
        self.assertIn("--text", sub.command(q, "Q-3.md"))

    def test_the_prompt_falls_back_to_the_title_when_the_question_is_only_a_blocks_line(self):
        q = sub.build("Q-4", "# Q-4 Must it be bounded?\n\n## Question\n\n**Blocks:** `x: y`\n\n## Answer\n")
        self.assertEqual(q["prompt"], "Must it be bounded?")


def setup(tmp: str, answers: dict) -> tuple[Path, Path]:
    q = Path(tmp) / "q"
    a = Path(tmp) / "a"
    q.mkdir()
    a.mkdir()
    (q / "Q-1.md").write_text(NUMBERED)
    (q / "Q-2.md").write_text(INLINE)
    (q / "index.tsv").write_text("id\tstatus\tanswered\nQ-1\topen\t\nQ-2\topen\t\n")
    (q / "fleet-ask-map.tsv").write_text("Q-1\tq-a\nQ-2\tq-b\n")
    for fid, body in answers.items():
        (a / f"{fid}.json").write_text(json.dumps(body))
    return q, a


class Ingest(unittest.TestCase):
    def test_an_answer_is_recorded_in_the_file_and_the_index(self):
        with tempfile.TemporaryDirectory() as tmp:
            q, a = setup(tmp, {"q-a": {"answered_at": "2026-12-18T01:00:00Z",
                                       "response": {"answer": "Bounded (recommended)"}}})
            r = ing.ingest(q, a)
            self.assertEqual((r["written"], r["pending"]), (["Q-1"], ["Q-2"]))
            self.assertIn("Decision: Bounded (recommended)", (q / "Q-1.md").read_text())
            self.assertIn("Q-1\tanswered\t2026-12-18", (q / "index.tsv").read_text())

    def test_an_empty_answer_is_not_recorded(self):
        with tempfile.TemporaryDirectory() as tmp:
            q, a = setup(tmp, {"q-a": {"answered_at": "2026-12-18T01:00:00Z", "response": {"selectedOptions": []}}})
            r = ing.ingest(q, a)
            self.assertEqual((r["empty"], r["written"]), (["Q-1"], []))
            self.assertIn("Q-1\topen", (q / "index.tsv").read_text())

    def test_a_comment_alone_is_recorded_without_picking_an_option(self):
        with tempfile.TemporaryDirectory() as tmp:
            q, a = setup(tmp, {"q-a": {"answered_at": "2026-12-18T01:00:00Z", "response": {},
                                       "comment": "Neither; ask again after the audit."}})
            self.assertEqual(ing.ingest(q, a)["written"], ["Q-1"])
            text = (q / "Q-1.md").read_text()
            self.assertIn("no listed option was chosen", text)
            self.assertIn("ask again after the audit", text)

    def test_an_existing_answer_is_never_overwritten(self):
        with tempfile.TemporaryDirectory() as tmp:
            q, a = setup(tmp, {"q-a": {"answered_at": "2026-12-18T01:00:00Z", "response": {"answer": "Unbounded"}}})
            (q / "Q-1.md").write_text(NUMBERED.replace("## Answer\n", "## Answer\n\nOperator, earlier: keep.\n"))
            self.assertEqual(ing.ingest(q, a)["kept"], ["Q-1"])
            self.assertNotIn("Decision: Unbounded", (q / "Q-1.md").read_text())


if __name__ == "__main__":
    unittest.main()
