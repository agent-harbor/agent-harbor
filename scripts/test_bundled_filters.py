#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

"""scripts/bundled_filters.py keeps every filterset selecting the same tests
after test files are bundled (specs/Integration-Test-Bundling.md).

Each case lists tests before bundling and checks that the old filterset over
the old ids and the rewritten one over the new ids select the same tests.
The ids are given directly: what is under test is the rewriting and the
evaluation, not which test files the tree has today. That the evaluator
agrees with nextest itself is checked against a real `cargo nextest list`
when a crate is bundled (the migration's report).
"""

from __future__ import annotations

import sys
import tempfile
import unittest
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))

from bundled_filters import (  # noqa: E402
    Bundled, TestId, Unrewritable, evaluate, migrate, parse, regex_escape, rewrite, same_selection, unbundled,
    workspace_binaries,
)

BUNDLED = Bundled({
    ("ah-cli", "gw_ops"): "integration_01",
    ("ah-cli", "tui_a"): "integration_02",
    ("ah-cli", "tui_b"): "integration_02",
    ("ah-cli", "sandbox_x"): "integration_02",
})
FILES = [("gw_ops", "e2e_op"), ("gw_ops", "e2e_other"), ("tui_a", "t1"), ("tui_b", "t2"),
         ("sandbox_x", "plain"), ("tui_a", "inner::deep")]
# Tests the bundling does not touch: a unit test, another package's binary
# that shares a bundled file's name, and one that shares a bundle's name.
OTHERS = [
    TestId("ah-cli", "ah-cli", "ah_cli", "lib", "tests::sandbox"),
    TestId("other", "other::tui_a", "tui_a", "test", "t1"),
    TestId("other", "other::integration_02", "integration_02", "test", "z"),
]


def now_ids() -> list[TestId]:
    return [
        TestId("ah-cli", f"ah-cli::{BUNDLED.files[('ah-cli', stem)]}", BUNDLED.files[("ah-cli", stem)], "test",
               f"{stem}::{name}")
        for stem, name in FILES
    ] + OTHERS


class Rewrites(unittest.TestCase):
    def assert_same(self, expression: str, rewrite_tests: bool, binaries: set[str] | None = None) -> str:
        new = rewrite(expression, BUNDLED, rewrite_tests, binaries)
        ids = now_ids()
        self.assertEqual(same_selection(expression, new, ids, unbundled(ids, BUNDLED)), [], new)
        return new

    def test_a_file_binary_becomes_its_module_in_the_bundle(self) -> None:
        new = self.assert_same("binary(=gw_ops)", False)
        self.assertEqual(new, "(binary(=gw_ops) | (binary_id(=ah-cli::integration_01) & test(/^gw_ops::/)))")

    def test_a_regex_over_binaries_covers_every_matching_file(self) -> None:
        new = self.assert_same("binary(/^tui_/)", False)
        self.assertIn("test(/^(?:tui_a|tui_b)::/)", new)

    def test_an_exact_test_name_is_matched_after_the_module_prefix(self) -> None:
        expression = "package(=ah-cli) & binary(=gw_ops) & test(=e2e_op)"
        with self.assertRaises(AssertionError):
            self.assert_same(expression, False)
        self.assert_same(expression, True)

    def test_a_substring_the_prefix_completes_is_not_matched(self) -> None:
        # `sandbox` is in the file stem `sandbox_x`: without the test rewrite
        # every test of that file would be selected.
        with self.assertRaises(AssertionError):
            self.assert_same("package(ah-cli) & test(sandbox)", False)
        self.assert_same("package(ah-cli) & test(sandbox)", True)

    def test_a_binary_matcher_that_matches_a_bundle_name_excludes_the_bundles(self) -> None:
        self.assert_same("binary(tui_a) | binary(integration_02)", False)

    def test_negations_and_set_differences(self) -> None:
        self.assert_same("not binary(gw_ops)", False)
        self.assert_same("binary_id(=ah-cli::tui_b) - test(=t2)", True)
        self.assert_same("!binary(tui_a) and not test(/t[12]$/)", True)
        self.assert_same("test(/^inner::/)", True)

    def test_a_binary_matcher_that_now_matches_no_binary_is_dropped(self) -> None:
        # nextest refuses a binary() matcher that matches no binary name
        # ("operator didn't match any binary names"), so one that only named
        # bundled files must go; one another binary still answers to stays.
        binaries = {test.binary_name for test in now_ids()}  # gw_ops is gone; other::tui_a is not
        new = self.assert_same("package(ah-cli) & binary(/^(gw_ops|sandbox_x)$/)", False, binaries)
        self.assertNotIn("binary(/", new)
        self.assertIn("binary_id(=ah-cli::integration_01) & test(/^gw_ops::/)", new)
        self.assertIn("binary(=tui_a)", self.assert_same("binary(=tui_a)", False, binaries))

    def test_matchers_that_cannot_be_shifted_exactly_are_refused(self) -> None:
        for expression in ("test(/^a|b/)", "test(/x^y/)", "test(#glob*)"):
            with self.subTest(expression=expression), self.assertRaises(Unrewritable):
                rewrite(expression, BUNDLED, True)


class Evaluation(unittest.TestCase):
    TEST = TestId("p", "p::bin_a", "bin_a", "test", "mod_x::case_1")

    def test_default_matchers_per_predicate(self) -> None:
        self.assertTrue(evaluate("test(case)", self.TEST))  # contains
        self.assertFalse(evaluate("binary(bin)", self.TEST))  # glob, whole name
        self.assertTrue(evaluate("binary(bin_*)", self.TEST))
        self.assertTrue(evaluate("package(p) & kind(test)", self.TEST))
        self.assertTrue(evaluate("binary_id(=p::bin_a) and not test(=x)", self.TEST))

    def test_precedence_is_nextests(self) -> None:
        # `and` binds tighter than `or`; `not` tighter than both.
        self.assertTrue(evaluate("none() & none() | all()", self.TEST))
        self.assertFalse(evaluate("not all() | none()", self.TEST))
        self.assertEqual(parse("a() - b() & c()").operator, "and")

    def test_escaping_keeps_hyphens_plain(self) -> None:
        self.assertEqual(regex_escape("ah-cli::a.b"), r"ah-cli::a\.b")


class Migration(unittest.TestCase):
    def test_only_filters_that_need_it_change_and_layout_is_kept(self) -> None:
        config = (
            "[[profile.default.overrides]]\n"
            "filter = 'package(=ah-cli) & binary(=gw_ops) & test(=e2e_op)'\n"
            "[[profile.default.overrides]]\n"
            "filter = '''\n  package(=other)\n  | binary(=tui_b)\n'''\n"
            "[[profile.default.overrides]]\n"
            "filter = 'package(=elsewhere)'\n"
        )
        new, report = migrate(config, now_ids(), BUNDLED)
        self.assertIn("filter = 'package(=elsewhere)'", new)
        self.assertIn("  package(=other)\n  | (binary(=tui_b) | (binary_id(=ah-cli::integration_02)", new)
        self.assertEqual(report, ["line 2: rewritten", "line 4: rewritten"])

    def test_a_shifted_test_matcher_names_only_the_bundles_it_selects_in(self) -> None:
        config = "filter = 'package(=ah-cli) & test(=e2e_op)'\n"
        new, report = migrate(config, now_ids(), BUNDLED)
        self.assertEqual(report, ["line 1: rewritten"])
        self.assertIn("ah-cli::integration_01", new)
        self.assertNotIn("integration_02", new)

    def test_workspace_binaries_follow_nextests_names(self) -> None:
        import json

        metadata = {"packages": [{"targets": [
            {"name": "ah-cli", "kind": ["lib"]}, {"name": "ah", "kind": ["bin"]},
            {"name": "integration_01", "kind": ["test"]}, {"name": "build-script-build", "kind": ["custom-build"]},
        ]}]}
        self.assertEqual(workspace_binaries(json.dumps(metadata)), {"ah_cli", "ah", "integration_01"})

    def test_bundles_are_read_from_their_roots(self) -> None:
        import json

        from bundled_filters import load_list

        with tempfile.TemporaryDirectory(prefix="bundled-filters-") as scratch:
            crate = Path(scratch)
            (crate / "tests").mkdir()
            (crate / "tests" / "integration.rs").write_text(
                '#[path = "alpha.rs"]\nmod alpha;\n#[path = "x.rs"]\nmod renamed;\n', encoding="utf-8",
            )
            listing = {"rust-suites": {"c::integration": {
                "package-name": "c", "binary-name": "integration", "kind": "test", "cwd": str(crate),
                "testcases": {"alpha::t": {}},
            }}}
            (crate / "list.json").write_text(json.dumps(listing), encoding="utf-8")
            ids, bundled = load_list(str(crate / "list.json"))
        self.assertEqual(bundled.files, {("c", "alpha"): "integration"})
        self.assertEqual(ids, [TestId("c", "c::integration", "integration", "test", "alpha::t")])


if __name__ == "__main__":
    unittest.main()
