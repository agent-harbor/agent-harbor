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
import os
import sys
import xml.etree.ElementTree as ET
from pathlib import Path
from typing import List, Optional

# ---------------------------------------------------------------------------
# Constants
# ---------------------------------------------------------------------------

# Relative to the repository root (the directory containing this script's
# parent ``scripts/`` directory).
_REPO_ROOT = Path(__file__).resolve().parent.parent
# Honor CARGO_TARGET_DIR (the devshell relocates the build directory out of the
# worktree); fall back to the in-tree `target` when unset.
_TARGET_DIR = (
    Path(os.environ["CARGO_TARGET_DIR"])
    if os.environ.get("CARGO_TARGET_DIR")
    else _REPO_ROOT / "target"
)
_NEXTEST_DIR = _TARGET_DIR / "nextest"

# The commercial platform submodule is a SEPARATE Cargo workspace, so its
# nextest artifacts land under its own target directory rather than ours. Its
# profiles are defined in .config/nextest-platform.toml and are run by the
# `just test-platform*` recipes. Without this, a platform test failure produced
# no output for `just test-results-output` — the report simply was not found.
# When CARGO_TARGET_DIR is set it applies to every cargo invocation, so both
# workspaces share one build directory and one nextest root.
_PLATFORM_NEXTEST_DIR = (
    _NEXTEST_DIR
    if os.environ.get("CARGO_TARGET_DIR")
    else _REPO_ROOT / "platform" / "target" / "nextest"
)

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


def _resolve_junit_path(
    explicit_path: Optional[str], profile: Optional[str]
) -> Path:
    """Determine which JUnit XML file to read.

    Priority:
      1. ``--junit-path`` (explicit file)
      2. ``--profile``    (known nextest profile name)
      3. Auto-detect: compare mtime of known profiles, pick the newest.
    """
    if explicit_path is not None:
        path = Path(explicit_path)
        if not path.is_file():
            _die(f"JUnit XML file not found: {path}")
        return path

    if profile is not None:
        path = _junit_path_for_profile(profile)
        if not path.is_file():
            _die(
                f"JUnit XML file not found for profile '{profile}': {path}\n"
                "Have you run tests with this profile yet?"
            )
        return path

    # Auto-detect: pick newest file among known profiles.
    candidates: list[tuple[float, Path]] = []
    for p in _KNOWN_PROFILES:
        candidate = _junit_path_for_profile(p)
        if candidate.is_file():
            candidates.append((candidate.stat().st_mtime, candidate))

    if not candidates:
        _die(
            "No JUnit XML files found under target/nextest/ or "
            "platform/target/nextest/.\n"
            "Run tests first (e.g. 'just test-rust' or 'just test-rust-single <name>')."
        )

    # Sort by mtime descending and pick the newest.
    candidates.sort(key=lambda t: t[0], reverse=True)
    chosen = candidates[0][1]
    # Inform the user which file was auto-selected so there is no ambiguity.
    profile_name = chosen.parent.name
    print(f"[auto-detected profile: {profile_name}]", file=sys.stderr)
    return chosen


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


def cmd_summary(tree: ET.ElementTree, _args: argparse.Namespace) -> None:
    """Print a summary table: pass / fail / skip / error counts."""
    passed = failed = skipped = errors = 0
    total_time = 0.0
    suite_stats: dict[str, dict[str, int]] = {}

    for tc in _iter_testcases(tree):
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

    total = passed + failed + skipped + errors
    print(f"Total : {total}")
    print(f"Passed: {passed}")
    print(f"Failed: {failed}")
    print(f"Errors: {errors}")
    print(f"Skipped: {skipped}")
    print(f"Time  : {total_time:.2f}s")

    if len(suite_stats) > 1:
        print("\nPer-suite breakdown:")
        for suite, s in sorted(suite_stats.items()):
            counts = ", ".join(
                f"{k}={v}" for k, v in s.items() if v > 0
            )
            print(f"  {suite}: {counts}")


def cmd_failed(tree: ET.ElementTree, _args: argparse.Namespace) -> None:
    """List failed tests with their failure message (first line)."""
    found = False
    for tc in _iter_testcases(tree):
        if _is_failure(tc) or _is_error(tc):
            found = True
            tag = "FAIL" if _is_failure(tc) else "ERROR"
            name = _full_name(tc)
            # Extract first line of failure/error message for a quick summary.
            elem = tc.find("failure") or tc.find("error")
            message = (elem.get("message", "") if elem is not None else "").split("\n")[0]
            print(f"[{tag}] {name}")
            if message:
                print(f"       {message}")
    if not found:
        print("No failed tests.")


def cmd_passed(tree: ET.ElementTree, _args: argparse.Namespace) -> None:
    """List passed tests with their execution time."""
    found = False
    for tc in _iter_testcases(tree):
        if _is_passed(tc):
            found = True
            print(f"{_full_name(tc)}  ({_time_str(tc)})")
    if not found:
        print("No passed tests.")


def cmd_skipped(tree: ET.ElementTree, _args: argparse.Namespace) -> None:
    """List skipped tests."""
    found = False
    for tc in _iter_testcases(tree):
        if _is_skipped(tc):
            found = True
            msg_elem = tc.find("skipped")
            reason = msg_elem.get("message", "") if msg_elem is not None else ""
            line = _full_name(tc)
            if reason:
                line += f"  ({reason})"
            print(line)
    if not found:
        print("No skipped tests.")


def cmd_failure_output(tree: ET.ElementTree, _args: argparse.Namespace) -> None:
    """Print captured stdout/stderr for every failed test."""
    found = False
    for tc in _iter_testcases(tree):
        if _is_failure(tc) or _is_error(tc):
            found = True
            name = _full_name(tc)
            output = _captured_output(tc)
            print(f"{'=' * 72}")
            print(f"TEST: {name}")
            print(f"{'=' * 72}")
            if output.strip():
                print(output)
            else:
                print("(no captured output)")
            print()
    if not found:
        print("No failed tests.")


def cmd_rerun_filter(tree: ET.ElementTree, _args: argparse.Namespace) -> None:
    """Print a nextest -E filter expression that selects all failed/errored tests."""
    clauses: List[str] = []
    for tc in _iter_testcases(tree):
        if _is_failure(tc) or _is_error(tc):
            classname = tc.get("classname", "")
            name = tc.get("name", "")
            # classname is "package::binary" in nextest JUnit; we need just the package.
            pkg = classname.split("::")[0] if classname else ""
            if pkg and name:
                clauses.append(f"package(={pkg}) & test(={name})")
            elif name:
                clauses.append(f"test(={name})")
    if not clauses:
        _die("No failed tests found — nothing to rerun.")
    print(" | ".join(clauses))


def cmd_test_output(tree: ET.ElementTree, args: argparse.Namespace) -> None:
    """Print captured stdout/stderr for a specific test (substring match)."""
    needle = args.name.lower()
    matches: List[ET.Element] = []
    for tc in _iter_testcases(tree):
        if needle in _full_name(tc).lower():
            matches.append(tc)

    if not matches:
        _die(f"No test matching '{args.name}' found in the JUnit XML.")

    for tc in matches:
        name = _full_name(tc)
        output = _captured_output(tc)
        print(f"{'=' * 72}")
        status = "FAIL" if _is_failure(tc) else "ERROR" if _is_error(tc) else "SKIP" if _is_skipped(tc) else "PASS"
        print(f"TEST: {name}  [{status}]")
        print(f"{'=' * 72}")
        if output.strip():
            print(output)
        else:
            print("(no captured output)")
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
        help="Nextest profile whose JUnit XML to read (default: auto-detect newest).",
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

    junit_path = _resolve_junit_path(args.junit_path, args.profile)
    tree = _parse_xml(junit_path)

    handler = _DISPATCH.get(args.command)
    if handler is None:
        parser.print_help()
        sys.exit(1)

    handler(tree, args)


if __name__ == "__main__":
    main()
