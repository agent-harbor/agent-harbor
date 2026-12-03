#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
"""Tests for build_ledger.py. No mocks: a real temporary run directory."""
import json
import sys
import tempfile
import unittest
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))
import build_ledger as bl  # noqa: E402
import finding_states as fs  # noqa: E402


class Refresh(unittest.TestCase):
    def test_seed_check_and_backfill(self):
        with tempfile.TemporaryDirectory() as t:
            r = Path(t) / "r1"
            (r / "filing" / "p" / "batch-001").mkdir(parents=True)
            fnd = [{"title": "Alpha", "severity": "HIGH", "n": 1}, {"title": "Beta", "severity": "HIGH", "n": 2},
                   {"title": "Gamma", "severity": "LOW", "n": 3}]
            (r / "findings.json").write_text(json.dumps({"c": fnd}))
            (r / "filing" / "p" / "batch-001" / "candidates.json").write_text(json.dumps(
                {"project": "p", "clusters": ["c"], "file_first": [dict(fnd[0], cluster="c"), dict(fnd[1], cluster="c")],
                 "deferred": [dict(fnd[2], cluster="c")]}))
            cd = Path(t) / "checks" / "s1"
            cd.mkdir(parents=True)
            (cd / "checks.json").write_text(json.dumps([{"cluster": "c", "title": "Alpha", "verdict": "does not hold"}]))
            ledger = Path(t) / "led.tsv"
            out = bl.refresh(ledger, [r], ["r1"], None, [Path(t) / "checks"])
            self.assertEqual(out["rows"], 3)
            rows = fs.load(ledger)
            self.assertEqual(rows[("r1", "c", "alpha")]["state"], "resolved")
            self.assertEqual(rows[("r1", "c", "beta")]["state"], "checked")
            self.assertEqual(rows[("r1", "c", "gamma")]["state"], "unchecked")
            bl.refresh(ledger, [r], ["r1"], None, [Path(t) / "checks"])  # idempotent
            self.assertEqual(fs.load(ledger), rows)


if __name__ == "__main__":
    unittest.main()
