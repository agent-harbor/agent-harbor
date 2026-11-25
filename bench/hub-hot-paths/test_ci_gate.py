#!/usr/bin/env python3
# Copyright 2025 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
"""Tests of the hub hot-path CI gate (ci_gate.py)."""

from __future__ import annotations

import json
import sys
import tempfile
import unittest
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))

import ci_gate  # noqa: E402


def report(**paths: tuple[float, ...]) -> dict:
    """Paths as (p99_ms, count[, errors[, incomplete]])."""
    rows = []
    for name, values in paths.items():
        p99, count, *rest = values
        errors, incomplete = (list(rest) + [0, 0])[:2]
        rows.append({"name": name, "p99_ms": p99, "count": count, "errors": errors, "incomplete": incomplete})
    return {"workload": {"scale": 0.05}, "paths": rows}


class SummarizeTests(unittest.TestCase):
    def test_median_of_repeats_and_smallest_count(self) -> None:
        summary = ci_gate.summarize(
            [report(append=(4.0, 900)), report(append=(40.0, 800)), report(append=(5.0, 1000))]
        )
        self.assertEqual(summary["append"].p99_ms, 5.0, "one noisy run does not move the median")
        self.assertEqual(summary["append"].samples, 800)

    def test_a_path_missing_from_a_repeat_is_thin(self) -> None:
        summary = ci_gate.summarize([report(inbox=(3.0, 500)), report()])
        self.assertEqual(summary["inbox"].samples, 0)


class CompareTests(unittest.TestCase):
    def verdict(self, current: dict, baseline: dict) -> str:
        (v,) = ci_gate.compare(ci_gate.summarize([current]), baseline)
        return v.status

    def test_regression_over_threshold_and_floor_fails(self) -> None:
        status = self.verdict(report(inbox=(20.0, 500)), {"inbox": {"p99_ms": 10.0}})
        self.assertEqual(status, "REGRESSED")

    def test_within_threshold_passes(self) -> None:
        self.assertEqual(self.verdict(report(inbox=(12.4, 500)), {"inbox": {"p99_ms": 10.0}}), "ok")

    def test_sub_floor_change_passes_even_when_relative_change_is_large(self) -> None:
        self.assertEqual(self.verdict(report(append=(0.9, 5000)), {"append": {"p99_ms": 0.3}}), "ok")

    def test_thin_paths_are_not_gated(self) -> None:
        self.assertEqual(self.verdict(report(inbox=(90.0, 10)), {"inbox": {"p99_ms": 10.0}}), "thin")

    def test_errors_fail(self) -> None:
        self.assertEqual(self.verdict(report(inbox=(1.0, 500, 50)), {"inbox": {"p99_ms": 1.0}}), "ERRORS")

    def test_incomplete_requests_on_a_gated_path_fail(self) -> None:
        self.assertEqual(self.verdict(report(inbox=(1.0, 500, 0, 1)), {"inbox": {"p99_ms": 1.0}}), "INCOMPLETE")
        self.assertEqual(self.verdict(report(fanout=(1.0, 500, 0, 2)), {}), "INCOMPLETE", "a new path too")

    def test_incomplete_requests_are_summed_over_repeats(self) -> None:
        summary = ci_gate.summarize([report(inbox=(1.0, 500, 0, 1)), report(inbox=(1.0, 500, 0, 2))])
        self.assertEqual(summary["inbox"].incomplete, 3)

    def test_a_new_path_passes(self) -> None:
        self.assertEqual(self.verdict(report(fanout=(3.0, 500)), {}), "new")


class MainTests(unittest.TestCase):
    def run_gate(self, directory: Path, rep: dict, *extra: str) -> int:
        path = directory / f"report-{len(list(directory.glob('report-*')))}.json"
        path.write_text(json.dumps(rep))
        return ci_gate.main(
            [
                "--baseline-dir",
                str(directory / "baselines"),
                "--host",
                "ci-1",
                "--commit",
                "abc",
                "--mode",
                "enforce",
                *extra,
                str(path),
            ]
        )

    def test_first_run_stores_the_baseline_then_gates_against_it(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            d = Path(tmp)
            self.assertEqual(self.run_gate(d, report(inbox=(10.0, 500))), 0)
            stored = json.loads((d / "baselines" / "ci-1.json").read_text())
            self.assertEqual(stored["paths"]["inbox"]["p99_ms"], 10.0)
            self.assertEqual(stored["commit"], "abc")
            self.assertEqual(self.run_gate(d, report(inbox=(11.0, 500))), 0)
            self.assertEqual(self.run_gate(d, report(inbox=(30.0, 500))), 1)
            # A failing run never replaces the baseline unless asked.
            stored = json.loads((d / "baselines" / "ci-1.json").read_text())
            self.assertEqual(stored["paths"]["inbox"]["p99_ms"], 10.0)

    def test_update_replaces_the_baseline(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            d = Path(tmp)
            self.run_gate(d, report(inbox=(10.0, 500)))
            self.assertEqual(self.run_gate(d, report(inbox=(30.0, 500)), "--update"), 0)
            stored = json.loads((d / "baselines" / "ci-1.json").read_text())
            self.assertEqual(stored["paths"]["inbox"]["p99_ms"], 30.0)

    def test_a_failing_first_run_is_not_stored(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            d = Path(tmp)
            self.assertEqual(self.run_gate(d, report(inbox=(1.0, 500, 100))), 1)
            self.assertEqual(self.run_gate(d, report(inbox=(1.0, 500, 0, 1))), 1)
            self.assertFalse((d / "baselines" / "ci-1.json").exists())


class ReportOnlyTests(unittest.TestCase):
    def gate(self, directory: Path, rep: dict, *extra: str) -> int:
        path = directory / f"report-{len(list(directory.glob('report-*')))}.json"
        path.write_text(json.dumps(rep))
        return ci_gate.main(["--baseline-dir", str(directory / "b"), "--host", "h", *extra, str(path)])

    def test_report_mode_is_the_default_and_never_fails(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            d = Path(tmp)
            self.assertEqual(self.gate(d, report(inbox=(10.0, 500))), 0)
            self.assertEqual(self.gate(d, report(inbox=(30.0, 500))), 0, "a regression is reported, not failed")
            self.assertEqual(self.gate(d, report(inbox=(30.0, 500))), 0)
            self.assertEqual(self.gate(d, report(inbox=(30.0, 500)), "--mode", "enforce"), 1)
            stored = json.loads((d / "b" / "h.json").read_text())
            self.assertEqual(stored["paths"]["inbox"]["p99_ms"], 10.0, "a regressed run is never stored")

    def test_summary_carries_the_table_and_the_verdict(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            d = Path(tmp)
            summary = d / "summary.md"
            self.gate(d, report(inbox=(10.0, 500)))
            self.gate(d, report(inbox=(30.0, 500)), "--summary", str(summary))
            text = summary.read_text()
            self.assertIn("report mode", text)
            self.assertIn("| inbox | 10.00 ms | 30.00 ms | 3.00 | 0 | REGRESSED |", text)


if __name__ == "__main__":
    unittest.main()
