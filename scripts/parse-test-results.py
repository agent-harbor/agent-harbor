#!/usr/bin/env python3
# Copyright 2025 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

"""
Parse JUnit XML reports produced by cargo-nextest.

Nextest writes JUnit XML when a ``[profile.*.junit]`` section is present in
``.config/nextest.toml``.  This script reads those files and exposes several
subcommands for quick inspection of test results from the command line.

Auto-detection
--------------
When neither ``--profile`` nor ``--junit-path`` is given, the script compares
the modification times of the *default* and *single* JUnit files and picks the
most recently written one.

Usage examples::

    # Show summary of most recent run
    scripts/parse-test-results.py summary

    # List failed tests from the single profile
    scripts/parse-test-results.py --profile single failed

    # Print captured output of a specific test (substring match)
    scripts/parse-test-results.py test-output some_test_name
"""

from __future__ import annotations

import argparse
import sys
import xml.etree.ElementTree as ET
from dataclasses import dataclass
from datetime import datetime
from pathlib import Path
from typing import Iterator, List, Optional, Tuple

# ---------------------------------------------------------------------------
# Constants
# ---------------------------------------------------------------------------

# Relative to the repository root (the directory containing this script's
# parent ``scripts/`` directory).
_REPO_ROOT = Path(__file__).resolve().parent.parent
# Nextest stores machine-readable reports below the workspace root even when
# Cargo build artifacts are relocated with CARGO_TARGET_DIR. See
# https://nexte.st/docs/machine-readable/junit/#configuration.
_NEXTEST_DIR = _REPO_ROOT / "target" / "nextest"

# The commercial platform submodule is a SEPARATE Cargo workspace, so its
# nextest artifacts land under its own target directory rather than ours. Its
# profiles are defined in .config/nextest-platform.toml and are run by the
# `just test-platform*` recipes. Without this, a platform test failure produced
# no output for `just test-results-output` — the report simply was not found.
# The report remains workspace-local even when both workspaces share an
# external Cargo artifact directory.
_PLATFORM_NEXTEST_DIR = _REPO_ROOT / "platform" / "target" / "nextest"

# Maps every profile name we know about to the nextest directory that holds it.
# Profile names are unique across the two workspaces by construction (the
# platform ones are prefixed), so a bare `--profile` stays unambiguous.
_PROFILE_DIRS = {
    "default": _NEXTEST_DIR,
    "single": _NEXTEST_DIR,
    "platform": _PLATFORM_NEXTEST_DIR,
    "platform-single": _PLATFORM_NEXTEST_DIR,
}
_KNOWN_PROFILES = tuple(_PROFILE_DIRS)

# `just test-rust` runs TWO nextest legs — this workspace, then the commercial
# platform workspace — and each writes its own report under its own profile
# directory. Neither overwrites the other, but a reader that picks a single file
# reports only one leg, and because the platform leg runs second it always wins
# an mtime comparison. That silently hid this workspace's failures behind a
# green platform summary. Reports are therefore grouped by workspace so the
# default is to aggregate the newest report from each.
_WORKSPACE_FOR_PROFILE = {
    "default": "agent-harbor",
    "single": "agent-harbor",
    "platform": "platform",
    "platform-single": "platform",
}
# Report order, matching the order `just test-rust` runs the legs.
_WORKSPACE_ORDER = ("agent-harbor", "platform")


@dataclass(frozen=True)
class Report:
    """One nextest JUnit report, with the provenance needed to label it."""

    profile: str
    workspace: str
    path: Path
    mtime: float
    tree: ET.ElementTree

    @property
    def written(self) -> str:
        return datetime.fromtimestamp(self.mtime).strftime("%Y-%m-%d %H:%M:%S")


# ---------------------------------------------------------------------------
# Helpers
# ---------------------------------------------------------------------------


def _junit_path_for_profile(profile: str) -> Path:
    """Return the expected JUnit XML path for a given nextest profile.

    Unknown profiles are assumed to belong to this workspace, preserving the
    previous behaviour for any profile added to .config/nextest.toml without a
    corresponding entry in ``_PROFILE_DIRS``.
    """
    return _PROFILE_DIRS.get(profile, _NEXTEST_DIR) / profile / "junit.xml"


def _workspace_for(profile: str) -> str:
    """The workspace a profile's report belongs to (unknown → this workspace)."""
    return _WORKSPACE_FOR_PROFILE.get(profile, "agent-harbor")


def _load_report(profile: str, path: Path) -> Report:
    return Report(
        profile=profile,
        workspace=_workspace_for(profile),
        path=path,
        mtime=path.stat().st_mtime,
        tree=_parse_xml(path),
    )


def _resolve_reports(
    explicit_path: Optional[str], profile: Optional[str]
) -> List[Report]:
    """Determine which JUnit XML reports to read.

    Priority:
      1. ``--junit-path`` (explicit file) — exactly one report.
      2. ``--profile``    (known nextest profile) — exactly one report.
      3. Auto-detect: the newest report from EACH workspace, so a `just
         test-rust` run is reported in full rather than only its last leg.
    """
    if explicit_path is not None:
        path = Path(explicit_path)
        if not path.is_file():
            _die(f"JUnit XML file not found: {path}")
        return [_load_report(path.parent.name, path)]

    if profile is not None:
        path = _junit_path_for_profile(profile)
        if not path.is_file():
            _die(
                f"JUnit XML file not found for profile '{profile}': {path}\n"
                "Have you run tests with this profile yet?"
            )
        return [_load_report(profile, path)]

    # Newest existing report per workspace. Picking per workspace rather than
    # globally is the point: a single global "newest" is always the platform
    # leg after `just test-rust`.
    newest: dict[str, Tuple[float, str, Path]] = {}
    for candidate_profile in _KNOWN_PROFILES:
        candidate = _junit_path_for_profile(candidate_profile)
        if not candidate.is_file():
            continue
        workspace = _workspace_for(candidate_profile)
        mtime = candidate.stat().st_mtime
        if workspace not in newest or mtime > newest[workspace][0]:
            newest[workspace] = (mtime, candidate_profile, candidate)

    if not newest:
        _die(
            "No JUnit XML files found under target/nextest/ or "
            "platform/target/nextest/.\n"
            "Run tests first (e.g. 'just test-rust' or 'just test-rust-single <name>')."
        )

    reports = [
        _load_report(newest[ws][1], newest[ws][2])
        for ws in _WORKSPACE_ORDER
        if ws in newest
    ]
    # Any workspace not in _WORKSPACE_ORDER (a profile added later) still shows.
    reports.extend(
        _load_report(entry[1], entry[2])
        for ws, entry in newest.items()
        if ws not in _WORKSPACE_ORDER
    )
    return reports


def _print_provenance(reports: List[Report]) -> None:
    """Announce which reports were read, on stderr so piped output stays clean.

    The write time is included because the legs are independent files: if one is
    left over from an earlier run, the timestamps are what reveal it.
    """
    for report in reports:
        print(
            f"[{report.workspace}: profile '{report.profile}', written {report.written}]",
            file=sys.stderr,
        )


def _iter_reported(reports: List[Report]) -> Iterator[Tuple[Report, ET.Element]]:
    """Yield every ``<testcase>`` across *reports*, paired with its report."""
    for report in reports:
        for tc in report.tree.iter("testcase"):
            yield report, tc


def _label(report: Report, reports: List[Report]) -> str:
    """A workspace prefix, only when more than one report is in play."""
    return f"[{report.workspace}] " if len(reports) > 1 else ""


def _die(message: str) -> None:
    """Print *message* to stderr and exit with code 1."""
    print(f"error: {message}", file=sys.stderr)
    sys.exit(1)


def _parse_xml(path: Path) -> ET.ElementTree:
    """Parse the JUnit XML file at *path*, exiting on error."""
    try:
        return ET.parse(path)  # noqa: S314 — trusted local file
    except ET.ParseError as exc:
        _die(f"Failed to parse {path}: {exc}")
    # Unreachable, but keeps mypy happy.
    raise AssertionError  # pragma: no cover


# ---------------------------------------------------------------------------
# Data extraction
# ---------------------------------------------------------------------------


def _iter_testcases(tree: ET.ElementTree):
    """Yield every ``<testcase>`` element in the document."""
    yield from tree.iter("testcase")


def _is_failure(tc: ET.Element) -> bool:
    return tc.find("failure") is not None


def _is_error(tc: ET.Element) -> bool:
    return tc.find("error") is not None


def _is_skipped(tc: ET.Element) -> bool:
    return tc.find("skipped") is not None


def _is_passed(tc: ET.Element) -> bool:
    return not (_is_failure(tc) or _is_error(tc) or _is_skipped(tc))


def _full_name(tc: ET.Element) -> str:
    """Build the fully-qualified test name from classname + name attributes."""
    classname = tc.get("classname", "")
    name = tc.get("name", "")
    if classname:
        return f"{classname}::{name}"
    return name


def _time_str(tc: ET.Element) -> str:
    """Return the ``time`` attribute formatted as a human-readable string."""
    raw = tc.get("time")
    if raw is None:
        return "?"
    try:
        secs = float(raw)
    except ValueError:
        return raw
    if secs < 1.0:
        return f"{secs * 1000:.0f}ms"
    return f"{secs:.2f}s"


def _captured_output(tc: ET.Element) -> str:
    """Return the combined stdout + stderr captured for a testcase."""
    parts: List[str] = []
    for tag in ("system-out", "system-err"):
        elem = tc.find(tag)
        if elem is not None and elem.text:
            parts.append(elem.text)
    # Nextest may also store output inside <failure> or <error> body text.
    for tag in ("failure", "error"):
        elem = tc.find(tag)
        if elem is not None and elem.text:
            parts.append(elem.text)
    return "\n".join(parts)


# ---------------------------------------------------------------------------
# Subcommands
# ---------------------------------------------------------------------------


# Rank used when the same test appears in more than one leg: the worst outcome
# wins, so a failure in either leg is never masked by a pass in the other.
_STATUS_RANK = {"pass": 0, "skip": 1, "fail": 2, "error": 3}


def _status(tc: ET.Element) -> str:
    if _is_error(tc):
        return "error"
    if _is_failure(tc):
        return "fail"
    if _is_skipped(tc):
        return "skip"
    return "pass"


def _dedup_key(tc: ET.Element) -> str:
    return f"{tc.get('classname', '')}::{tc.get('name', '')}"


def _deduped(reports: List[Report]) -> Tuple[List[Tuple[Report, ET.Element]], int]:
    """Collapse tests that appear in more than one leg.

    The legs are NOT disjoint: `just test-rust` runs this workspace with
    `--workspace`, which already covers many platform crates, and the platform
    leg then re-runs them against a real PostgreSQL. Summing the legs therefore
    double-counts every shared test — 448 of the platform leg's 506 on a
    representative run, which inflated the reported total by that much.

    Returns the collapsed (report, testcase) pairs plus the number of tests that
    were present in more than one leg, so callers can say so rather than leaving
    a total that silently disagrees with the per-leg blocks.
    """
    chosen: dict[str, Tuple[Report, ET.Element]] = {}
    duplicates = 0
    for report, tc in _iter_reported(reports):
        key = _dedup_key(tc)
        existing = chosen.get(key)
        if existing is None:
            chosen[key] = (report, tc)
            continue
        duplicates += 1
        # Worst status wins; on a tie the later leg wins, which is the
        # dedicated platform run for the `*_pg` corpus (it runs against real
        # PostgreSQL, where this workspace's copy would skip).
        if _STATUS_RANK[_status(tc)] >= _STATUS_RANK[_status(existing[1])]:
            chosen[key] = (report, tc)
    return list(chosen.values()), duplicates


def _tally(testcases) -> Tuple[int, int, int, int, float, dict]:
    passed = failed = skipped = errors = 0
    total_time = 0.0
    suite_stats: dict[str, dict[str, int]] = {}
    for tc in testcases:
        suite = tc.get("classname", "<unknown>")
        stats = suite_stats.setdefault(suite, {"pass": 0, "fail": 0, "skip": 0, "error": 0})
        raw_time = tc.get("time")
        if raw_time:
            try:
                total_time += float(raw_time)
            except ValueError:
                pass
        if _is_error(tc):
            errors += 1
            stats["error"] += 1
        elif _is_failure(tc):
            failed += 1
            stats["fail"] += 1
        elif _is_skipped(tc):
            skipped += 1
            stats["skip"] += 1
        else:
            passed += 1
            stats["pass"] += 1
    return passed, failed, skipped, errors, total_time, suite_stats


def _print_counts(passed: int, failed: int, skipped: int, errors: int, total_time: float) -> None:
    print(f"Total : {passed + failed + skipped + errors}")
    print(f"Passed: {passed}")
    print(f"Failed: {failed}")
    print(f"Errors: {errors}")
    print(f"Skipped: {skipped}")
    print(f"Time  : {total_time:.2f}s")


def cmd_summary(reports: List[Report], _args: argparse.Namespace) -> None:
    """Print pass/fail/skip/error counts, per workspace and combined.

    With more than one report the COMBINED block comes first: after a
    `just test-rust` the question being asked is almost always "did the whole
    run pass", and a per-leg-only summary answers that wrongly when one leg is
    green and the other is not.
    """
    per_report = [(r, _tally(r.tree.iter("testcase"))) for r in reports]

    if len(reports) > 1:
        collapsed, duplicates = _deduped(reports)
        c_passed, c_failed, c_skipped, c_errors, c_time, _ = _tally(tc for _r, tc in collapsed)
        print("COMBINED (all workspaces, deduplicated)")
        _print_counts(c_passed, c_failed, c_skipped, c_errors, c_time)
        if duplicates:
            print(
                f"Note  : {duplicates} test(s) ran in both legs and are counted once "
                "(worst outcome wins)."
            )
        print()

    for report, (passed, failed, skipped, errors, total_time, suite_stats) in per_report:
        if len(reports) > 1:
            print(f"--- {report.workspace} (profile '{report.profile}', {report.written}) ---")
        _print_counts(passed, failed, skipped, errors, total_time)
        if len(suite_stats) > 1:
            print("\nPer-suite breakdown:")
            for suite, s in sorted(suite_stats.items()):
                counts = ", ".join(f"{k}={v}" for k, v in s.items() if v > 0)
                print(f"  {suite}: {counts}")
        if len(reports) > 1:
            print()


def cmd_failed(reports: List[Report], _args: argparse.Namespace) -> None:
    """List failed and errored tests across every selected report."""
    found = False
    for report, tc in _deduped(reports)[0]:
        if _is_failure(tc) or _is_error(tc):
            found = True
            tag = "FAIL" if _is_failure(tc) else "ERROR"
            # `find(a) or find(b)` is wrong for Elements: an element with no
            # children is falsy, so a childless <failure> silently fell through
            # to <error>. Test explicitly for None.
            elem = tc.find("failure")
            if elem is None:
                elem = tc.find("error")
            message = (elem.get("message", "") if elem is not None else "").split("\n")[0]
            print(f"{_label(report, reports)}[{tag}] {_full_name(tc)}")
            if message:
                print(f"       {message}")
    if not found:
        print("No failed tests.")


def cmd_passed(reports: List[Report], _args: argparse.Namespace) -> None:
    """List passed tests with their execution time."""
    found = False
    for report, tc in _deduped(reports)[0]:
        if _is_passed(tc):
            found = True
            print(f"{_label(report, reports)}{_full_name(tc)}  ({_time_str(tc)})")
    if not found:
        print("No passed tests.")


def cmd_skipped(reports: List[Report], _args: argparse.Namespace) -> None:
    """List skipped tests."""
    found = False
    for report, tc in _deduped(reports)[0]:
        if _is_skipped(tc):
            found = True
            msg_elem = tc.find("skipped")
            reason = msg_elem.get("message", "") if msg_elem is not None else ""
            line = f"{_label(report, reports)}{_full_name(tc)}"
            if reason:
                line += f"  ({reason})"
            print(line)
    if not found:
        print("No skipped tests.")


def cmd_failure_output(reports: List[Report], _args: argparse.Namespace) -> None:
    """Print captured stdout/stderr for every failed test."""
    found = False
    for report, tc in _deduped(reports)[0]:
        if _is_failure(tc) or _is_error(tc):
            found = True
            output = _captured_output(tc)
            print(f"{'=' * 72}")
            print(f"TEST: {_label(report, reports)}{_full_name(tc)}")
            print(f"{'=' * 72}")
            print(output if output.strip() else "(no captured output)")
            print()
    if not found:
        print("No failed tests.")


def cmd_rerun_filter(reports: List[Report], _args: argparse.Namespace) -> None:
    """Print a nextest -E filter expression selecting all failed/errored tests.

    Deliberately NOT aggregated: the filter is fed to a nextest invocation
    against ONE workspace, and platform package names match nothing here (nextest
    exits 4 on an empty selection). When the auto-detected set spans workspaces
    this narrows to `agent-harbor`, which is the workspace
    `just test-rust-rerun-failed` runs in; use `--profile` for the other.
    """
    selected = [r for r in reports if r.workspace == "agent-harbor"] if len(reports) > 1 else reports
    if not selected:
        selected = reports

    clauses: List[str] = []
    for _report, tc in _iter_reported(selected):
        if _is_failure(tc) or _is_error(tc):
            classname = tc.get("classname", "")
            name = tc.get("name", "")
            # classname is "package::binary" in nextest JUnit; we need the package.
            pkg = classname.split("::")[0] if classname else ""
            if pkg and name:
                clauses.append(f"package(={pkg}) & test(={name})")
            elif name:
                clauses.append(f"test(={name})")
    if not clauses:
        _die("No failed tests found — nothing to rerun.")
    print(" | ".join(clauses))


def cmd_test_output(reports: List[Report], args: argparse.Namespace) -> None:
    """Print captured stdout/stderr for a specific test (substring match).

    Deliberately NOT deduplicated: when a test ran in both legs, seeing each
    leg's output is the point — the platform leg runs the `*_pg` corpus against
    real PostgreSQL where this workspace's copy does not.
    """
    needle = args.name.lower()
    matches = [
        (report, tc)
        for report, tc in _iter_reported(reports)
        if needle in _full_name(tc).lower()
    ]
    if not matches:
        _die(f"No test matching '{args.name}' found in the JUnit XML.")

    for report, tc in matches:
        output = _captured_output(tc)
        status = (
            "FAIL"
            if _is_failure(tc)
            else "ERROR"
            if _is_error(tc)
            else "SKIP"
            if _is_skipped(tc)
            else "PASS"
        )
        print(f"{'=' * 72}")
        print(f"TEST: {_label(report, reports)}{_full_name(tc)}  [{status}]")
        print(f"{'=' * 72}")
        print(output if output.strip() else "(no captured output)")
        print()


# ---------------------------------------------------------------------------
# CLI
# ---------------------------------------------------------------------------


def _build_parser() -> argparse.ArgumentParser:
    parser = argparse.ArgumentParser(
        description="Parse JUnit XML reports produced by cargo-nextest.",
        formatter_class=argparse.RawDescriptionHelpFormatter,
    )
    parser.add_argument(
        "--profile",
        choices=list(_KNOWN_PROFILES),
        default=None,
        help=(
            "Nextest profile whose JUnit XML to read. Default: aggregate the "
            "newest report from EACH workspace (this one and platform/)."
        ),
    )
    parser.add_argument(
        "--junit-path",
        default=None,
        help="Explicit path to a JUnit XML file (overrides --profile).",
    )

    sub = parser.add_subparsers(dest="command", required=True)

    sub.add_parser("summary", help="Show pass/fail/skip/error counts and timing.")
    sub.add_parser("failed", help="List failed and errored tests.")
    sub.add_parser("passed", help="List passed tests with execution time.")
    sub.add_parser("skipped", help="List skipped tests.")
    sub.add_parser("failure-output", help="Print captured output for all failed tests.")
    sub.add_parser("rerun-filter", help="Print nextest -E filter for failed tests.")

    p_test = sub.add_parser(
        "test-output",
        help="Print captured output for a specific test (substring match).",
    )
    p_test.add_argument("name", help="Substring to match against test names.")

    return parser


_DISPATCH = {
    "summary": cmd_summary,
    "failed": cmd_failed,
    "passed": cmd_passed,
    "skipped": cmd_skipped,
    "failure-output": cmd_failure_output,
    "rerun-filter": cmd_rerun_filter,
    "test-output": cmd_test_output,
}


def main() -> None:
    parser = _build_parser()
    args = parser.parse_args()

    reports = _resolve_reports(args.junit_path, args.profile)

    handler = _DISPATCH.get(args.command)
    if handler is None:
        parser.print_help()
        sys.exit(1)

    # rerun-filter emits a shell-consumed expression; keep its stdout clean and
    # its provenance quiet.
    if args.command != "rerun-filter":
        _print_provenance(reports)

    handler(reports, args)


if __name__ == "__main__":
    main()
