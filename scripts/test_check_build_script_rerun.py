#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

"""Tests for scripts/check_build_script_rerun.py.

Three layers, none mocked:

* the comment stripper and the directive matcher, on Rust source text;
* ``find_violations`` on the repository's real build scripts, each mutated the
  way a regression would change it (the directive deleted, or left only in a
  comment, or a vetted helper losing its directives);
* the command line, run with real ``cargo metadata`` against this repository
  and against a throwaway workspace, which proves the package discovery
  (members, custom ``build =`` paths, ``build = false``) is Cargo's own.
"""

from __future__ import annotations

import shutil
import subprocess
import sys
import tempfile
import textwrap
import unittest
from pathlib import Path

_ROOT = Path(__file__).resolve().parent.parent
if str(_ROOT) not in sys.path:
    sys.path.insert(0, str(_ROOT))

from scripts.check_build_script_rerun import (  # noqa: E402
    VETTED_HELPERS,
    declares_inputs,
    find_violations,
    strip_comments,
    vetted_helper_called,
)

_SCRIPT = _ROOT / "scripts" / "check_build_script_rerun.py"
_DIRECTIVE = 'println!("cargo:rerun-if-changed=build.rs");'


def _metadata(root: Path, scripts: dict[str, str], non_members: tuple[str, ...] = ()) -> dict:
    """``cargo metadata`` output naming ``scripts`` (package -> build script path)."""
    packages = []
    for name, relative in {**scripts, **{n: f"{n}/build.rs" for n in non_members}}.items():
        packages.append(
            {
                "id": f"path+file://{root}/{name}#0.1.0",
                "name": name,
                "targets": [
                    {"kind": ["lib"], "src_path": str(root / name / "src" / "lib.rs")},
                    {"kind": ["custom-build"], "src_path": str(root / relative)},
                ],
            }
        )
    return {
        "packages": packages,
        "workspace_members": [f"path+file://{root}/{name}#0.1.0" for name in scripts],
        "workspace_root": str(root),
    }


class StripComments(unittest.TestCase):
    def test_line_comment_directive_does_not_count(self) -> None:
        self.assertFalse(declares_inputs('// println!("cargo:rerun-if-changed=build.rs");\nfn main() {}\n'))

    def test_nested_block_comment_directive_does_not_count(self) -> None:
        source = '/* outer /* inner */ println!("cargo:rerun-if-changed=build.rs"); */\nfn main() {}\n'
        self.assertFalse(declares_inputs(source))

    def test_doc_comment_directive_does_not_count(self) -> None:
        self.assertFalse(declares_inputs('//! Emits `cargo:rerun-if-changed=x`.\nfn main() {}\n'))

    def test_printed_directive_counts(self) -> None:
        self.assertTrue(declares_inputs(f"fn main() {{\n    {_DIRECTIVE}\n}}\n"))

    def test_double_colon_and_env_forms_count(self) -> None:
        self.assertTrue(declares_inputs('fn main() { println!("cargo::rerun-if-changed=x"); }'))
        self.assertTrue(declares_inputs('fn main() { println!("cargo:rerun-if-env-changed=CC"); }'))

    def test_slashes_inside_a_string_are_not_a_comment(self) -> None:
        source = 'fn main() { let _u = "https://x//y"; println!("cargo:rerun-if-changed=a"); }'
        self.assertTrue(declares_inputs(source))

    def test_raw_string_is_kept_and_does_not_open_a_comment(self) -> None:
        source = 'fn main() { let _h = r#"/* " */"#; println!("cargo:rerun-if-changed=a"); }'
        self.assertTrue(declares_inputs(source))

    def test_quote_character_literal_does_not_open_a_string(self) -> None:
        source = "fn main() { let _q = '\"'; // cargo:rerun-if-changed=x\n}\n"
        self.assertFalse(declares_inputs(source))

    def test_lifetime_is_not_a_character_literal(self) -> None:
        source = "fn f<'a>(s: &'a str) -> &'a str { s } // cargo:rerun-if-changed=x\n"
        self.assertFalse(declares_inputs(source))

    def test_line_numbers_survive(self) -> None:
        source = "a\n/* one\ntwo */\nb // three\nc\n"
        self.assertEqual(strip_comments(source).count("\n"), source.count("\n"))

    def test_directive_only_in_a_test_module_does_not_count(self) -> None:
        source = textwrap.dedent(
            """
            pub fn run() {}
            #[cfg(test)]
            mod tests {
                fn brace_in_a_string() -> &'static str { "}" }
                #[test]
                fn prints() { assert_eq!(super::run(), ()); let _ = "cargo:rerun-if-changed=x"; }
            }
            """
        )
        self.assertFalse(declares_inputs(source))

    def test_directive_only_in_a_test_module_with_more_attributes_does_not_count(self) -> None:
        source = (
            "fn main() {}\n#[cfg(test)]\n#[allow(dead_code)]\nmod tests {\n"
            '    fn f() { println!("cargo:rerun-if-changed=x"); }\n}\n'
        )
        self.assertFalse(declares_inputs(source))

    def test_code_after_a_test_module_still_counts(self) -> None:
        source = (
            '#[cfg(test)]\nmod tests { fn f() { let _ = "{"; } }\n'
            'pub fn run() { println!("cargo:rerun-if-changed=x"); }\n'
        )
        self.assertTrue(declares_inputs(source))

    def test_helper_call_in_a_comment_does_not_count(self) -> None:
        self.assertIsNone(vetted_helper_called("// ah_l10n::build::generate()\nfn main() {}\n"))
        self.assertIsNotNone(vetted_helper_called("fn main() { ah_l10n::build::generate().unwrap(); }"))


class FindViolations(unittest.TestCase):
    """The repository's own build scripts and helpers, copied and mutated."""

    def setUp(self) -> None:
        self._scratch = tempfile.TemporaryDirectory()
        self.root = Path(self._scratch.name)
        for helper in VETTED_HELPERS:
            target = self.root / helper.source
            target.parent.mkdir(parents=True, exist_ok=True)
            shutil.copy2(_ROOT / helper.source, target)
        self.scripts: dict[str, str] = {}
        for package, relative in (
            ("ah-cli", "crates/ah-cli/build.rs"),
            ("ah-vault", "crates/ah-vault/build.rs"),
            ("ah-tui", "crates/ah-tui/build.rs"),
            ("ah-local-db", "crates/ah-local-db/build.rs"),
        ):
            target = self.root / relative
            target.parent.mkdir(parents=True, exist_ok=True)
            shutil.copy2(_ROOT / relative, target)
            self.scripts[package] = relative

    def tearDown(self) -> None:
        self._scratch.cleanup()

    def _violations(self, non_members: tuple[str, ...] = ()) -> list[str]:
        return find_violations(_metadata(self.root, self.scripts, non_members), self.root)

    def _edit(self, relative: str, old: str, new: str) -> None:
        path = self.root / relative
        text = path.read_text(encoding="utf-8")
        self.assertIn(old, text, f"mutation target vanished from {relative}")
        path.write_text(text.replace(old, new), encoding="utf-8")

    def _assert_only_flagged(self, fragment: str) -> None:
        violations = self._violations()
        self.assertEqual(len(violations), 1, violations)
        self.assertIn(fragment, violations[0])

    def test_the_copies_pass(self) -> None:
        self.assertEqual(self._violations(), [])

    def test_ah_cli_without_its_directive_fails(self) -> None:
        self._edit("crates/ah-cli/build.rs", _DIRECTIVE, "")
        self._assert_only_flagged("crates/ah-cli/build.rs (ah-cli): prints no cargo:rerun-if-changed")

    def test_directive_left_only_in_a_comment_fails(self) -> None:
        self._edit("crates/ah-vault/build.rs", _DIRECTIVE, "// " + _DIRECTIVE)
        self._assert_only_flagged("crates/ah-vault/build.rs (ah-vault)")

    def test_empty_build_script_fails(self) -> None:
        (self.root / "crates/ah-cli/build.rs").write_text("fn main() {}\n", encoding="utf-8")
        self._assert_only_flagged("crates/ah-cli/build.rs (ah-cli)")

    def test_helper_that_stops_printing_directives_fails(self) -> None:
        self._edit("crates/ah-l10n/src/build.rs", '"rerun-if-changed={}"', '"rerun-if-unchanged={}"')
        self._assert_only_flagged("crates/ah-l10n/src/build.rs: vetted helper ah_l10n::build::generate")

    def test_migrations_helper_that_stops_printing_directives_fails(self) -> None:
        self._edit(
            "crates/ah-db-migrations/src/build_script.rs",
            '"cargo:rerun-if-changed={}"',
            '"cargo:warning={}"',
        )
        self._assert_only_flagged("vetted helper ah_db_migrations::build_script::run")

    def test_build_script_that_cannot_be_read_fails(self) -> None:
        (self.root / "crates/ah-vault/build.rs").unlink()
        self._assert_only_flagged("crates/ah-vault/build.rs (ah-vault): cannot read build script")

    def test_non_member_build_script_is_ignored(self) -> None:
        # A package `cargo metadata` lists but not as a workspace member (a
        # dependency) is not this workspace's to fix.
        vendored = self.root / "vendored" / "build.rs"
        vendored.parent.mkdir(parents=True)
        vendored.write_text("fn main() {}\n", encoding="utf-8")
        self.assertEqual(self._violations(non_members=("vendored",)), [])


def _cargo_workspace(root: Path) -> None:
    """A throwaway workspace whose build scripts cover each discovery case."""

    def write(relative: str, text: str) -> None:
        path = root / relative
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text(textwrap.dedent(text).lstrip(), encoding="utf-8")

    write(
        "Cargo.toml",
        """
        [workspace]
        resolver = "2"
        members = ["good", "bad", "custom", "disabled", "plain"]
        """,
    )
    for name, extra in (
        ("good", ""),
        ("bad", ""),
        ("custom", 'build = "tools/generate.rs"\n'),
        ("disabled", "build = false\n"),
        ("plain", ""),
    ):
        write(
            f"{name}/Cargo.toml",
            f'[package]\nname = "{name}"\nversion = "0.1.0"\nedition = "2021"\n{extra}',
        )
        write(f"{name}/src/lib.rs", "")
    write("good/build.rs", f"fn main() {{ {_DIRECTIVE} }}\n")
    write("bad/build.rs", "// cargo:rerun-if-changed=build.rs\nfn main() {}\n")
    # A custom path Cargo uses instead of build.rs; its build.rs is a decoy.
    write("custom/tools/generate.rs", "fn main() {}\n")
    write("custom/build.rs", f"fn main() {{ {_DIRECTIVE} }}\n")
    # `build = false` turns the file into a non-build-script.
    write("disabled/build.rs", "fn main() {}\n")
    for helper in VETTED_HELPERS:
        target = root / helper.source
        target.parent.mkdir(parents=True, exist_ok=True)
        shutil.copy2(_ROOT / helper.source, target)
    # `--locked` needs a lock file; a workspace without dependencies has a
    # trivial one, written here rather than by cargo.
    (root / "Cargo.lock").write_text(
        "version = 4\n"
        + "".join(
            f'\n[[package]]\nname = "{n}"\nversion = "0.1.0"\n'
            for n in sorted(("good", "bad", "custom", "disabled", "plain"))
        ),
        encoding="utf-8",
    )


def _run(manifest: Path) -> subprocess.CompletedProcess[str]:
    return subprocess.run(
        [sys.executable, str(_SCRIPT), "--manifest-path", str(manifest)],
        capture_output=True,
        text=True,
        check=False,
    )


class CommandLine(unittest.TestCase):
    def test_the_repository_passes(self) -> None:
        result = _run(_ROOT / "Cargo.toml")
        self.assertEqual((result.returncode, result.stdout, result.stderr), (0, "", ""))

    def test_cargo_discovery_in_a_scratch_workspace(self) -> None:
        with tempfile.TemporaryDirectory() as scratch:
            root = Path(scratch)
            _cargo_workspace(root)
            result = _run(root / "Cargo.toml")
            self.assertEqual(result.returncode, 1, result.stderr)
            flagged = sorted(line.split(" ", 1)[0] for line in result.stdout.splitlines())
            # `bad` names the directive only in a comment; `custom`'s real
            # script is the one its manifest names; `disabled` and `plain` have
            # no build script, and `good` declares its input.
            self.assertEqual(flagged, ["bad/build.rs", "custom/tools/generate.rs"], result.stdout)

    def test_cargo_failure_is_reported_not_passed(self) -> None:
        with tempfile.TemporaryDirectory() as scratch:
            result = _run(Path(scratch) / "Cargo.toml")
            self.assertEqual(result.returncode, 2)
            self.assertIn("cargo", result.stderr)
            self.assertEqual(result.stdout, "")


if __name__ == "__main__":
    unittest.main()
