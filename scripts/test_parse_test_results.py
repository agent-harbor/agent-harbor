#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

"""Regression tests for aggregating both `just test-rust` legs.

`just test-rust` runs two nextest legs — this workspace, then the commercial
platform workspace — each writing its own JUnit report. The reader used to pick
a single file by newest mtime, and because the platform leg always finishes
last it always won: a run where this workspace failed 85 tests was reported as
`Total: 506, Failed: 0`. The failures were never overwritten, merely unread.
These tests pin the aggregation so that cannot regress.
"""

from __future__ import annotations

import importlib.util
import sys
import unittest
from pathlib import Path
from typing import Optional

# The script's filename is not a valid module name, so it is loaded by path.
# It must be registered in sys.modules BEFORE execution: @dataclass resolves the
# defining module through sys.modules and raises AttributeError otherwise.
_MODULE_PATH = Path(__file__).resolve().parent / "parse-test-results.py"
_spec = importlib.util.spec_from_file_location("parse_test_results", _MODULE_PATH)
assert _spec and _spec.loader
parse_test_results = importlib.util.module_from_spec(_spec)
sys.modules["parse_test_results"] = parse_test_results
_spec.loader.exec_module(parse_test_results)


def junit(tests: int, failures: int, *, suite: str, first_test: str = "t0") -> str:
    """A minimal nextest-shaped JUnit document with `failures` failing cases."""
    cases = []
    for index in range(tests):
        name = first_test if index == 0 else f"{first_test}_{index}"
        if index < failures:
            cases.append(
                f'<testcase name="{name}" classname="{suite}" time="0.5">'
                f'<failure message="boom {name}">captured output {name}</failure>'
                "</testcase>"
            )
        else:
            cases.append(f'<testcase name="{name}" classname="{suite}" time="0.5"/>')
    joined = "".join(cases)
    return (
        '<?xml version="1.0" encoding="UTF-8"?>'
        f'<testsuites tests="{tests}" failures="{failures}" errors="0">'
        f'<testsuite name="{suite}" tests="{tests}" failures="{failures}" errors="0">'
        f"{joined}</testsuite></testsuites>"
    )


class ReportResolutionTests(unittest.TestCase):
    """`_resolve_reports` must return one report per workspace, not one total."""

    def setUp(self) -> None:
        import tempfile

        self._tmp = tempfile.TemporaryDirectory()
        root = Path(self._tmp.name)
        self.ours = root / "target" / "nextest" / "default" / "junit.xml"
        self.platform = root / "platform" / "target" / "nextest" / "platform" / "junit.xml"
        for path, doc in (
            (self.ours, junit(10, 3, suite="ah-cli", first_test="ours")),
            (self.platform, junit(4, 0, suite="ah-auth", first_test="theirs")),
        ):
            path.parent.mkdir(parents=True, exist_ok=True)
            path.write_text(doc)

        # The platform leg finishes second, so it is always the newer file.
        # This is exactly the condition that made a global "newest" wrong.
        import os

        os.utime(self.ours, (1_000_000, 1_000_000))
        os.utime(self.platform, (2_000_000, 2_000_000))

        self._orig = dict(parse_test_results._PROFILE_DIRS)
        parse_test_results._PROFILE_DIRS.update(
            {
                "default": self.ours.parent.parent,
                "single": self.ours.parent.parent,
                "platform": self.platform.parent.parent,
                "platform-single": self.platform.parent.parent,
            }
        )

    def tearDown(self) -> None:
        parse_test_results._PROFILE_DIRS.clear()
        parse_test_results._PROFILE_DIRS.update(self._orig)
        self._tmp.cleanup()

    def resolve(self, profile: Optional[str] = None):
        return parse_test_results._resolve_reports(None, profile)

    def test_both_workspaces_are_reported(self) -> None:
        reports = self.resolve()
        self.assertEqual(
            [r.workspace for r in reports],
            ["agent-harbor", "platform"],
            "both legs must be read, in run order",
        )

    def test_newer_platform_report_does_not_hide_our_failures(self) -> None:
        # The regression: the platform leg is newer AND green, so a
        # single-newest reader reported zero failures for the whole run.
        reports = self.resolve()
        total_failures = sum(
            1
            for _report, tc in parse_test_results._iter_reported(reports)
            if parse_test_results._is_failure(tc) or parse_test_results._is_error(tc)
        )
        self.assertEqual(total_failures, 3)

    def test_explicit_profile_still_selects_exactly_one(self) -> None:
        reports = self.resolve("platform")
        self.assertEqual(len(reports), 1)
        self.assertEqual(reports[0].workspace, "platform")

    def test_explicit_junit_path_selects_exactly_one(self) -> None:
        reports = parse_test_results._resolve_reports(str(self.ours), None)
        self.assertEqual(len(reports), 1)
        self.assertEqual(reports[0].path, self.ours)

    def test_rerun_filter_never_spans_workspaces(self) -> None:
        """A filter is fed to nextest against ONE workspace.

        Platform package names match nothing here and nextest exits 4 on an
        empty selection, so a filter mixing both legs breaks
        `just test-rust-rerun-failed`.
        """
        import io
        from contextlib import redirect_stdout

        buffer = io.StringIO()
        with redirect_stdout(buffer):
            parse_test_results.cmd_rerun_filter(self.resolve(), None)
        emitted = buffer.getvalue()
        self.assertIn("package(=ah-cli)", emitted)
        self.assertNotIn("ah-auth", emitted, "platform packages must not leak in")


class OverlapDeduplicationTests(unittest.TestCase):
    """The two legs are NOT disjoint, so combining must not double-count.

    `just test-rust` runs this workspace with `--workspace`, which already
    covers many platform crates, and the platform leg then re-runs them against
    real PostgreSQL. On a representative run 448 of the platform leg's 506 tests
    were also in this workspace's report; summing the legs inflated the total by
    exactly that many.
    """

    def setUp(self) -> None:
        import os
        import tempfile

        self._tmp = tempfile.TemporaryDirectory()
        root = Path(self._tmp.name)
        self.ours = root / "target" / "nextest" / "default" / "junit.xml"
        self.platform = root / "platform" / "target" / "nextest" / "platform" / "junit.xml"

        # `shared` appears in BOTH legs; it fails here and passes over there.
        ours_doc = (
            '<?xml version="1.0" encoding="UTF-8"?><testsuites><testsuite name="s">'
            '<testcase name="only_ours" classname="ah-cli" time="1"/>'
            '<testcase name="shared" classname="ah-platform-api" time="1">'
            '<failure message="db unavailable">no postgres</failure></testcase>'
            "</testsuite></testsuites>"
        )
        platform_doc = (
            '<?xml version="1.0" encoding="UTF-8"?><testsuites><testsuite name="s">'
            '<testcase name="shared" classname="ah-platform-api" time="9"/>'
            '<testcase name="only_theirs" classname="ah-auth" time="1"/>'
            "</testsuite></testsuites>"
        )
        for path, doc in ((self.ours, ours_doc), (self.platform, platform_doc)):
            path.parent.mkdir(parents=True, exist_ok=True)
            path.write_text(doc)
        os.utime(self.ours, (1_000_000, 1_000_000))
        os.utime(self.platform, (2_000_000, 2_000_000))

        self._orig = dict(parse_test_results._PROFILE_DIRS)
        parse_test_results._PROFILE_DIRS.update(
            {
                "default": self.ours.parent.parent,
                "single": self.ours.parent.parent,
                "platform": self.platform.parent.parent,
                "platform-single": self.platform.parent.parent,
            }
        )
        self.reports = parse_test_results._resolve_reports(None, None)

    def tearDown(self) -> None:
        parse_test_results._PROFILE_DIRS.clear()
        parse_test_results._PROFILE_DIRS.update(self._orig)
        self._tmp.cleanup()

    def test_shared_test_is_counted_once(self) -> None:
        collapsed, duplicates = parse_test_results._deduped(self.reports)
        self.assertEqual(len(collapsed), 3, "only_ours + shared + only_theirs")
        self.assertEqual(duplicates, 1)

    def test_worst_outcome_wins_for_a_shared_test(self) -> None:
        # A failure in either leg must not be masked by a pass in the other.
        collapsed, _ = parse_test_results._deduped(self.reports)
        by_name = {parse_test_results._dedup_key(tc): tc for _r, tc in collapsed}
        shared = by_name["ah-platform-api::shared"]
        self.assertTrue(
            parse_test_results._is_failure(shared),
            "the failing copy must win over the passing one",
        )

    def test_listings_are_deduplicated(self) -> None:
        import io
        from contextlib import redirect_stdout

        buffer = io.StringIO()
        with redirect_stdout(buffer):
            parse_test_results.cmd_passed(self.reports, None)
        # `shared` failed in one leg, so it is not a pass at all after collapsing.
        self.assertEqual(buffer.getvalue().count("only_ours"), 1)
        self.assertEqual(buffer.getvalue().count("shared"), 0)

    def test_test_output_still_shows_every_leg(self) -> None:
        # Not deduplicated on purpose: comparing the legs is the whole point.
        import argparse as _argparse
        import io
        from contextlib import redirect_stdout

        buffer = io.StringIO()
        with redirect_stdout(buffer):
            parse_test_results.cmd_test_output(
                self.reports, _argparse.Namespace(name="shared")
            )
        emitted = buffer.getvalue()
        self.assertIn("[agent-harbor]", emitted)
        self.assertIn("[platform]", emitted)


class FailureMessageTests(unittest.TestCase):
    """A childless <failure> must still be recognized as the failure element."""

    def test_childless_failure_element_is_not_skipped(self) -> None:
        # `find("failure") or find("error")` is wrong for Elements: an element
        # with no children is falsy, so this case fell through to <error> (None)
        # and the message was reported as empty.
        import xml.etree.ElementTree as ET

        tc = ET.fromstring(
            '<testcase name="t" classname="p"><failure message="the reason"/></testcase>'
        )
        self.assertTrue(parse_test_results._is_failure(tc))
        elem = tc.find("failure")
        self.assertIsNotNone(elem)
        self.assertEqual(elem.get("message"), "the reason")
        # An element with no children is what made the legacy truthiness test
        # falsy; assert that shape directly rather than calling bool() and
        # emitting the very DeprecationWarning this guards against.
        self.assertEqual(len(elem), 0, "childless <failure> is the trap case")


if __name__ == "__main__":
    unittest.main()
