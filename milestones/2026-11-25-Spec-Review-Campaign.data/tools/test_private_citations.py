# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
"""Tests for private_citations.py. No mocks: the check only reads text. The examples are invented."""
import contextlib
import io
import sys
import tempfile
import unittest
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))
import private_citations as pc  # noqa: E402


class Find(unittest.TestCase):
    def test_a_private_repository_with_a_commit_is_found(self):
        self.assertEqual(pc.find("see example-pm 696866b7d for the rule"), ["example-pm 696866b7d"])

    def test_a_private_repository_with_a_path_is_found(self):
        for text in ("example-pm spec/Design-Principles.md", "example-pm issues/2026-11-29-x.md",
                     "example-pm:spec/Foo.md", "example-pm@abcdef1", "platform specs/Billing.md", "infra docs/runbook.md"):
            self.assertTrue(pc.find(text), text)

    def test_a_bare_mention_of_a_repository_is_allowed(self):
        for text in ("the example-pm repository holds it", "ask the platform team", "infra is deployed live",
                     "a platform of record"):
            self.assertEqual(pc.find(text), [], text)

    def test_public_references_are_allowed(self):
        self.assertEqual(pc.find("specs/WebUI-PRD.md and commit 34606cce70 of agent-harbor"), [])

    def test_the_command_line_names_the_file_and_the_citation(self):
        with tempfile.TemporaryDirectory() as tmp:
            ok, bad = Path(tmp) / "ok.md", Path(tmp) / "bad.md"
            ok.write_text("nothing private here")
            bad.write_text("settled by example-pm 696866b7d spec/Rule.md")
            out = io.StringIO()
            with contextlib.redirect_stdout(out):
                self.assertEqual(pc.main(["check", str(ok)]), 0)
                self.assertEqual(pc.main(["check", str(ok), str(bad)]), 4)
            self.assertIn("bad.md", out.getvalue())
            self.assertIn("example-pm 696866b7d", out.getvalue())


if __name__ == "__main__":
    unittest.main()
