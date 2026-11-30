#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
"""Tests for make_coverage_clusters.py. No mocks: pure functions over literal tables."""
import sys
import unittest
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))
import make_coverage_clusters as m  # noqa: E402


class Chunking(unittest.TestCase):
    def test_chunks_are_even_and_complete(self):
        parts = m.chunk([str(i) for i in range(61)], 30)
        self.assertEqual([len(p) for p in parts], [21, 21, 19])
        self.assertEqual(sum(parts, []), [str(i) for i in range(61)])
        self.assertEqual(m.chunk([], 30), [])

    def test_group_key_uses_the_first_directories(self):
        self.assertEqual(m.group_key("spec/Testing/a/b.md"), "spec/Testing")
        self.assertEqual(m.group_key("spec/x.md"), "spec")
        self.assertEqual(m.group_key("README2.md"), "(root)")


class Merge(unittest.TestCase):
    def test_small_groups_fold_into_one_misc_group(self):
        out = m.merge_small({"a": ["1", "2", "3"], "b": ["4"], "c": ["5", "6"]}, 3)
        self.assertEqual(out, {"a": ["1", "2", "3"], "(misc)": ["4", "5", "6"]})


class Append(unittest.TestCase):
    def test_new_clusters_copy_the_template_and_are_named_by_directory(self):
        table = {"clusters": [{"name": "t", "files": {"~/r": [["a.md", 1]]}, "primer": {"~/r": []},
                               "resolved_at": [{"repo": "~/r"}], "wave": "w", "status": "ready"}]}
        rows = [{"checkout": "~/r", "path": f"spec/T/{i}.md"} for i in range(3)] + \
               [{"checkout": "~/r", "path": "docs/x.md"}, {"checkout": "~/other", "path": "z.md"}]
        names = m.append_clusters(table, rows, 2, 1)
        self.assertEqual(names, ["cov-r-docs", "cov-r-spec-t-part-1", "cov-r-spec-t-part-2"])
        new = table["clusters"][1]
        self.assertEqual(new["resolved_at"], [{"repo": "~/r"}])
        self.assertEqual(new["seams"], [])
        self.assertEqual(new["primer"], {})  # the template's primer must not leak into a new cluster
        self.assertEqual(table["clusters"][0]["files"], {"~/r": [["a.md", 1]]})  # template untouched


if __name__ == "__main__":
    unittest.main()
