#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

"""scripts/bundle_integration_tests.py writes bundles Cargo accepts and
refuses crates it cannot bundle exactly (specs/Integration-Test-Bundling.md).

Each case builds a small crate in a temporary directory: what is under test
is what the script writes and refuses. That the written bundles compile and
run the same tests is checked by building a real bundled crate (the
measurements and test runs recorded in the spec).
"""

from __future__ import annotations

import sys
import tempfile
import unittest
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))

import contextlib  # noqa: E402
import io  # noqa: E402

from bundle_integration_tests import bundle_names, partition, problems_of, test_files  # noqa: E402
from bundle_integration_tests import main as script_main  # noqa: E402


def main(argv: list[str]) -> int:
    """The script's entry point, its messages kept out of the test output."""
    with contextlib.redirect_stdout(io.StringIO()), contextlib.redirect_stderr(io.StringIO()):
        return script_main(argv)

MANIFEST = """[package]
name = "demo"
version = "0.1.0"

[dependencies]
anyhow = "1"
"""


class Crate:
    def __init__(self, files: dict[str, str], manifest: str = MANIFEST) -> None:
        self._scratch = tempfile.TemporaryDirectory(prefix="bundle-tests-")
        self.root = Path(self._scratch.name)
        (self.root / "Cargo.toml").write_text(manifest, encoding="utf-8")
        for name, source in files.items():
            path = self.root / "tests" / name
            path.parent.mkdir(parents=True, exist_ok=True)
            path.write_text(source, encoding="utf-8")

    def read(self, name: str) -> str:
        return (self.root / name).read_text(encoding="utf-8")

    def close(self) -> None:
        self._scratch.cleanup()


def lines(n: int) -> str:
    return "#[test]\nfn t() {}\n" + "// filler\n" * n


class OneBundle(unittest.TestCase):
    def setUp(self) -> None:
        self.crate = Crate({"alpha.rs": lines(3), "beta.rs": "#![cfg(unix)]\n" + lines(3), "data/fixture.txt": "x"})
        self.addCleanup(self.crate.close)

    def test_every_file_becomes_a_module_and_autotests_go_off(self) -> None:
        self.assertEqual(main([str(self.crate.root)]), 0)
        root = self.crate.read("tests/integration.rs")
        self.assertIn('#[path = "alpha.rs"]\nmod alpha;\n#[path = "beta.rs"]\nmod beta;\n', root)
        self.assertIn("fn every_test_file_is_bundled()", root)
        manifest = self.crate.read("Cargo.toml")
        self.assertIn('version = "0.1.0"\nautotests = false\n', manifest)
        self.assertTrue(manifest.rstrip().endswith('[[test]]\nname = "integration"\npath = "tests/integration.rs"'))
        # The dependency table is untouched and autotests is set once.
        self.assertEqual(manifest.count("autotests"), 1)
        self.assertIn('[dependencies]\nanyhow = "1"', manifest)

    def test_check_writes_nothing(self) -> None:
        self.assertEqual(main([str(self.crate.root), "--check"]), 0)
        self.assertFalse((self.crate.root / "tests" / "integration.rs").exists())
        self.assertEqual(self.crate.read("Cargo.toml"), MANIFEST)


class SeveralBundles(unittest.TestCase):
    def test_ranges_are_contiguous_and_balanced_by_lines(self) -> None:
        sizes = {"a.rs": 100, "b.rs": 100, "c.rs": 100, "d.rs": 300, "e.rs": 50, "f.rs": 50}
        crate = Crate({name: lines(n) for name, n in sizes.items()})
        self.addCleanup(crate.close)
        groups = partition(test_files(crate.root, []), 3)
        self.assertEqual([[p.name for p in g] for g in groups], [["a.rs", "b.rs", "c.rs"], ["d.rs"], ["e.rs", "f.rs"]])
        # Never an empty bundle, even when one file outweighs the rest.
        crate2 = Crate({"a.rs": lines(1000), "b.rs": lines(1), "c.rs": lines(1)})
        self.addCleanup(crate2.close)
        self.assertEqual([len(g) for g in partition(test_files(crate2.root, []), 3)], [1, 1, 1])

    def test_explicit_targets_stay_their_own_and_the_guard_knows_them(self) -> None:
        manifest = MANIFEST + '\n[[test]]\nname = "renamed"\npath = "tests/kept.rs"\nrequired-features = ["x"]\n'
        crate = Crate({"a.rs": lines(5), "b.rs": lines(5), "c.rs": lines(5), "kept.rs": lines(5)}, manifest)
        self.addCleanup(crate.close)
        self.assertEqual(main([str(crate.root), "--bundles", "2"]), 0)
        first, second = crate.read("tests/integration_01.rs"), crate.read("tests/integration_02.rs")
        self.assertNotIn("mod kept;", first + second)
        self.assertIn('const BUNDLES: &[&str] = &["integration_01", "integration_02"];', first)
        self.assertIn('const STANDALONE: &[&str] = &["kept"];', first)
        self.assertNotIn("fn every_test_file_is_bundled", second)
        manifest = crate.read("Cargo.toml")
        self.assertIn('name = "renamed"\npath = "tests/kept.rs"', manifest)
        self.assertEqual(manifest.count("[[test]]"), 3)
        self.assertEqual(bundle_names("integration", 10)[9], "integration_10")


class Refusals(unittest.TestCase):
    def assert_refused(self, files: dict[str, str], reason: str) -> None:
        crate = Crate(files)
        self.addCleanup(crate.close)
        found = problems_of(crate.root, ["integration"])
        self.assertTrue(any(reason in p for p in found), found)
        before = {p: p.read_bytes() for p in crate.root.rglob("*") if p.is_file()}
        self.assertEqual(main([str(crate.root)]), 1)
        self.assertEqual({p: p.read_bytes() for p in crate.root.rglob("*") if p.is_file()}, before)

    def test_what_needs_a_hand_made_change_first(self) -> None:
        self.assert_refused({"a.rs": "use crate::x;\n", "b.rs": ""}, "a.rs: uses crate:: paths")
        self.assert_refused({"a.rs": "", "b.rs": "", "h/m.rs": "use crate::a;\n"}, "h/m.rs: uses crate:: paths")
        self.assert_refused({"a.rs": "#[macro_export]\nmacro_rules! m { () => {} }\n", "b.rs": ""}, "a.rs: uses #[macro_export]")
        self.assert_refused(
            {"a.rs": "", "b.rs": "", "h/mod.rs": "#[macro_export]\nmacro_rules! m { () => {} }\n"},
            "h/mod.rs: uses #[macro_export]",
        )
        self.assert_refused({"a.rs": "#![feature(x)]\n", "b.rs": ""}, "inner attribute #![feature]")
        self.assert_refused({"a.rs": "fn main() {}\n", "b.rs": ""}, "defines fn main")
        self.assert_refused(
            {"a.rs": 'fn f() { std::env::current_exe(); g(["--exact", "t"]); }\n', "b.rs": ""},
            "re-runs its own executable",
        )
        self.assert_refused({"integration.rs": "", "a.rs": "", "b.rs": ""}, "already a test file of its own")

    def test_a_test_that_reruns_itself_through_a_library_helper_is_refused(self) -> None:
        # ah-session-supervision's tests pass `const NAME = "<own test fn>"`
        # to ah_proc_contain::contract::isolated(), which re-runs the binary
        # with --exact NAME: in a bundle the test is `<stem>::<fn>`, so the
        # child ran nothing (2026-12-20, the 36-crate run).
        source = (
            "use ah_proc_contain::contract::{isolated, Isolation};\n"
            'const NAME: &str = "test_oom";\n'
            "#[test]\nfn test_oom() {\n    let Some(_env) = isolated(NAME, Isolation::DelegatedScope) else { return };\n}\n"
        )
        self.assert_refused(
            {"a.rs": source, "b.rs": ""}, "a.rs: re-runs itself through ah_proc_contain::contract without module_path!()"
        )

    def test_helpers_included_from_outside_tests_are_checked_too(self) -> None:
        # ah-cli's tests include llm-api-proxy's test helpers by #[path];
        # their `crate::support` named the including file's root and would
        # name the bundle's (found by the ah-cli K=70 bundle, 2026-12-20).
        include = '#[path = "../shared/h.rs"]\nmod h;\n'
        self.assert_refused(
            {"a.rs": include, "b.rs": "", "../shared/h.rs": "use crate::support::*;\n"},
            "../shared/h.rs: uses crate:: paths",
        )
        # Followed through a helper that includes another one.
        self.assert_refused(
            {
                "a.rs": include,
                "b.rs": "",
                "../shared/h.rs": '#[path = "deeper.rs"]\nmod deeper;\n',
                "../shared/deeper.rs": "#[macro_export]\nmacro_rules! m { () => {} }\n",
            },
            "../shared/deeper.rs: uses #[macro_export]",
        )

    def test_comments_and_module_path_names_are_fine(self) -> None:
        crate = Crate({
            "a.rs": "//! See `crate::x` in the server.\n// Not #[macro_export]: the helper is #[macro_use].\n",
            "b.rs": 'fn f() { std::env::current_exe(); let _ = (module_path!(), "--exact"); }\n',
            # A test naming itself (a log label), or re-running through the
            # helper with a name built from module_path!(), is fine.
            "c.rs": '#[test]\nfn t_c() { log("t_c"); }\n',
            "d.rs": 'use ah_proc_contain::contract::isolated;\n#[test]\nfn t_d() { isolated(&format!("{}::t_d", module_path!()), I); }\n',
        })
        self.addCleanup(crate.close)
        self.assertEqual(problems_of(crate.root, ["integration"]), [])


if __name__ == "__main__":
    unittest.main()
