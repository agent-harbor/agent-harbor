#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

"""scripts/focused_test_targets.py derives a build bound only when the filter proves one.

The cases are filters as callers write them for `just
test-rust-package-focused` (the first is the one that wrote 54 GiB a run,
issues/2026-11-27-the-focused-test-recipe-builds-every-test-binary-of-the-package-whatever-the-filter-selects.org).
`Targets` is given directly, standing in for `cargo metadata`: what is under
test is the reasoning about the filter, and a real metadata call would only
make the cases depend on which test files the tree has today. The end-to-end
path, with metadata, is covered through the real recipe in
scripts/test_just_variadic_args.py.
"""

from __future__ import annotations

import sys
import unittest
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))

from focused_test_targets import Targets, Unbounded, target_options  # noqa: E402

TARGETS = Targets(
    lib="ah_cli",
    tests=frozenset({"daemon_live_upgrade_m2", "daemon_reconnect", "team_cli"}),
    bins=frozenset({"ah"}),
)


def options(*arguments: str) -> list[str]:
    return target_options("ah-cli", list(arguments), TARGETS)


class BoundedFilters(unittest.TestCase):
    def test_the_overnight_filter_builds_its_two_binaries(self) -> None:
        self.assertEqual(
            options(
                "-E",
                "(binary_id(=ah-cli::daemon_live_upgrade_m2) & "
                "test(=a_leaving_daemon_removes_its_socket_but_never_the_run_directory)) | "
                "(binary_id(=ah-cli::daemon_reconnect) & test(=events_after_a_reconnect))",
            ),
            ["--test=daemon_live_upgrade_m2", "--test=daemon_reconnect"],
        )

    def test_each_exact_form_names_its_target(self) -> None:
        self.assertEqual(options("-E", "binary(=team_cli)"), ["--test=team_cli"])
        self.assertEqual(options("-E", "binary_id(=ah-cli)"), ["--lib"])
        self.assertEqual(options("-E", "binary_id(=ah-cli::bin/ah)"), ["--bin=ah"])
        self.assertEqual(options("--filterset=binary(=team_cli) & test(/x/)"), ["--test=team_cli"])

    def test_operators_that_keep_a_bound(self) -> None:
        self.assertEqual(
            options("-E", "binary(=team_cli) + binary(=daemon_reconnect)"),
            ["--test=daemon_reconnect", "--test=team_cli"],
        )
        self.assertEqual(options("-E", "binary(=team_cli) and not test(=slow)"), ["--test=team_cli"])
        self.assertEqual(options("-E", "binary(=team_cli) - test(=slow)"), ["--test=team_cli"])
        self.assertEqual(options("-E", "test(=x) & binary(=team_cli)"), ["--test=team_cli"])
        # Several -E values are united.
        self.assertEqual(
            options("-E", "binary(=team_cli)", "-E", "binary_id(=ah-cli)"),
            ["--lib", "--test=team_cli"],
        )

    def test_a_regex_may_hold_parentheses_and_bars(self) -> None:
        self.assertEqual(
            options("-E", "binary(=team_cli) & test(/^(a|b)\\)$/)"),
            ["--test=team_cli"],
        )

    def test_other_options_and_their_values_are_skipped(self) -> None:
        self.assertEqual(
            options("--no-capture", "-j", "1", "--run-ignored", "all", "-E", "binary(=team_cli)"),
            ["--test=team_cli"],
        )


class UnboundedFilters(unittest.TestCase):
    def assert_unbounded(self, *arguments: str) -> None:
        with self.assertRaises(Unbounded, msg=str(arguments)):
            options(*arguments)

    def test_a_term_without_an_exact_binary(self) -> None:
        self.assert_unbounded("-E", "test(a) | test(b)")
        self.assert_unbounded("-E", "binary(=team_cli) | test(=x)")
        self.assert_unbounded("-E", "binary(team_cli)")  # not an exact `=` name
        self.assert_unbounded("-E", "binary(/team/)")
        self.assert_unbounded("-E", "not binary(=team_cli)")
        self.assert_unbounded("-E", "package(=ah-cli)")
        self.assert_unbounded("-E", "kind(test)")

    def test_a_name_the_package_has_no_target_for(self) -> None:
        self.assert_unbounded("-E", "binary(=no_such_test)")
        self.assert_unbounded("-E", "binary_id(=ah-rest-server::team_cli)")

    def test_the_caller_already_chose_targets(self) -> None:
        self.assert_unbounded("--test", "team_cli", "-E", "binary(=team_cli)")
        self.assert_unbounded("--lib", "-E", "binary_id(=ah-cli)")

    def test_name_filters_outside_the_filterset(self) -> None:
        self.assert_unbounded("-E", "binary(=team_cli)", "some_test_name")
        self.assert_unbounded("-E", "binary(=team_cli)", "--", "--exact", "x")
        self.assert_unbounded("some_test_name")

    def test_no_filter_or_an_unreadable_one(self) -> None:
        self.assert_unbounded()
        self.assert_unbounded("--no-capture")
        self.assert_unbounded("-E", "binary(=team_cli")
        self.assert_unbounded("-E", "(binary(=team_cli)")
        self.assert_unbounded("-E", "none()")  # selects nothing: no bound to give


if __name__ == "__main__":
    unittest.main()
