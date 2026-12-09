#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
"""Tests for org_records.py. No mocks: real temporary files."""
import sys
import tempfile
import threading
import unittest
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))
import org_records as o  # noqa: E402


class Format(unittest.TestCase):
    def test_round_trip_and_hand_edit(self):
        recs = [{"heading": "A finding", "id": "r1/c/a", "state": "checked", "ref": ""},
                {"heading": "B", "id": "r1/c/b", "state": "resolved", "ref": "abc: with colon"}]
        text = o.dump(recs)
        self.assertEqual(o.parse(text), recs)
        edited = text.replace(":STATE: checked", ":STATE: resolved")  # a person edits the file
        self.assertEqual(o.parse(edited)[0]["state"], "resolved")

    def test_multiline_values_stay_one_line_and_other_text_is_ignored(self):
        text = "Intro prose\n* H\n:PROPERTIES:\n:NOTE: a\n:END:\nbody text\n** sub heading\n"
        self.assertEqual(o.parse(text), [{"heading": "H", "note": "a"}])
        self.assertEqual(o.parse(o.dump([{"heading": "H", "note": "a\nb"}]))[0]["note"], "a b")


class Files(unittest.TestCase):
    def test_missing_file_is_empty_and_writes_are_atomic_under_concurrency(self):
        with tempfile.TemporaryDirectory() as t:
            p = Path(t) / "x.org"
            self.assertEqual(o.read_file(p), [])
            def w(i):
                for _ in range(20):
                    o.write_file(p, [{"heading": f"h{i}", "id": str(i)}] * 50)
            ts = [threading.Thread(target=w, args=(i,)) for i in range(4)]
            [x.start() for x in ts]
            for _ in range(50):
                recs = o.read_file(p)
                self.assertIn(len(recs), (0, 50))  # never half a file
            [x.join() for x in ts]
            self.assertEqual(len(o.read_file(p)), 50)

    def test_table_round_trip(self):
        with tempfile.TemporaryDirectory() as t:
            p = Path(t) / "t.org"
            cols = ["slug", "host", "status"]
            o.table_write(p, cols, [["d1", "h", "running"], ["d2", "h2", "collected"]])
            self.assertEqual(o.table_read(p, cols, "slug"), [["d1", "h", "running"], ["d2", "h2", "collected"]])


if __name__ == "__main__":
    unittest.main()
