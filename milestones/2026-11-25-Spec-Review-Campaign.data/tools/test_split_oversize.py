#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
"""Tests for split_oversize.py. No mocks: pure functions over literals."""
import sys
import unittest
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))
import split_oversize as s  # noqa: E402


class Split(unittest.TestCase):
    def test_sizes_come_from_the_section_headings(self):
        text = "# Manifest\n## `a.md`\n" + "x" * 10 + "\n## `b/c.md`\n" + "y" * 20 + "\n"
        sizes = s.file_sizes(text)
        self.assertEqual(sorted(sizes), ["a.md", "b/c.md"])
        self.assertGreater(sizes["b/c.md"], sizes["a.md"])

    def test_greedy_parts_keep_files_whole_and_a_giant_file_stands_alone(self):
        parts = s.split_by_size({"a": 40, "b": 40, "c": 40, "d": 500, "e": 10}, 100)
        self.assertEqual(parts, [["a", "b"], ["c"], ["d"], ["e"]])
        self.assertEqual(sum(parts, []), ["a", "b", "c", "d", "e"])


if __name__ == "__main__":
    unittest.main()
