#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
"""Tests for fixture.py's name replacement and corpus revision, on handmade
inputs only.

    python3 test_fixture.py

The neutral text is a few sentences written here, not the pinned source, so
nothing is fetched. `say` exists only on macOS, so the one test of a
successful revision replaces corpus_manifest.generate with a stand-in that
returns fixed file fields; it checks what revise() does with them (which
items change, the hash, the record), not how a WAV is rendered. The refusals
are tested without any stand-in.
"""

from __future__ import annotations

import sys
import unittest
from pathlib import Path
from unittest import mock

sys.path.insert(0, str(Path(__file__).resolve().parent))
import fixture as f  # noqa: E402

TEXT = "\n".join([
    "Захари беше доволен.",
    "Сега Захария взе да вика.",
    "Захарий не е същото име.",
    "Купихме захар от магазина.",
    "Котката спи на стола.",
])


def entry(it: dict, sha: str = "0" * 64) -> dict:
    return {**it, "wav": f.cm.wav_name(it), "sha256": sha, "bytes": 1, "audio_secs": 1.0}


class Rename(unittest.TestCase):
    def test_both_forms(self):
        self.assertEqual(f.renamed("Захари беше доволен."), "Стоян беше доволен.")
        self.assertEqual(f.renamed("Сега Захария взе да вика."), "Сега Стоян взе да вика.")

    def test_other_words_untouched(self):
        for s in ("Захарий не е същото име.", "Купихме захар от магазина.", "захари"):
            self.assertEqual(f.renamed(s), s)

    def test_neutral_items_renamed_keep_ids_and_order(self):
        with mock.patch.object(f, "renamed", lambda s: s):
            before = f.neutral_items(TEXT)
        after = f.neutral_items(TEXT)
        self.assertEqual([i["id"] for i in before], [i["id"] for i in after])
        changed = [(b["text"], a["text"]) for b, a in zip(before, after) if b != a]
        self.assertEqual(len(changed), 2)  # vacuity guard: the sample does hold both forms
        for b, a in zip(before, after):
            self.assertNotRegex(a["text"], f.RENAME)
            self.assertTrue(a["spoken"].endswith(a["text"]))
            self.assertEqual(f.renamed(b["text"]), a["text"])


class Revise(unittest.TestCase):
    def setUp(self):
        with mock.patch.object(f, "renamed", lambda s: s):
            old = f.neutral_items(TEXT)
        entries = [entry(it) for it in old]
        self.manifest = {"items": entries, "count": len(entries),
                         "corpus_sha256": f.cm.corpus_sha256(entries)}
        self.items = f.neutral_items(TEXT)

    def test_revises_only_changed_items(self):
        def fake_generate(items, wav_dir, regenerate=False):
            self.assertTrue(regenerate)
            return [entry(it, "1" * 64) for it in items]
        with mock.patch.object(f.cm, "generate", fake_generate), \
             mock.patch.object(f.cm, "macos_version", lambda: "test"):
            m = f.revise(self.manifest, self.items, Path("/nonexistent"), "why")
        rev = m["revisions"][-1]
        self.assertEqual(len(rev["ids"]), 2)
        self.assertEqual(rev["replaces_corpus_sha256"], self.manifest["corpus_sha256"])
        self.assertEqual(rev["why"], "why")
        self.assertEqual(m["corpus_sha256"], f.cm.corpus_sha256(m["items"]))
        self.assertNotEqual(m["corpus_sha256"], self.manifest["corpus_sha256"])
        for old, new in zip(self.manifest["items"], m["items"]):
            if new["id"] in rev["ids"]:
                self.assertEqual(new["sha256"], "1" * 64)
            else:
                self.assertEqual(new, old)
        self.assertEqual(f.cm.text_problems({**m, "schema": "s"}, self.items, "s"), [])

    def test_refuses_changed_ids(self):
        with self.assertRaises(ValueError):
            f.revise(self.manifest, self.items[1:], Path("/nonexistent"), "why")

    def test_refuses_nothing_changed(self):
        same = {**self.manifest, "items": [entry(it) for it in self.items]}
        with self.assertRaises(ValueError):
            f.revise(same, self.items, Path("/nonexistent"), "why")


if __name__ == "__main__":
    unittest.main()
