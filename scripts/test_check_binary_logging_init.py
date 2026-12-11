#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

"""Tests for scripts/check_binary_logging_init.py.

Each test writes a small Cargo workspace into a temporary root — the shapes a
real binary takes (a `src/main.rs`, a `src/bin/<name>/` tree with modules, a
`[[bin]]` outside `src/`) — and asserts which subscriber installations the
checker names. The control binary initialises logging through `ah_logging`
and must pass, as must installations the compiler never builds into the
binary (under `#[cfg(test)]`, in a comment or a string) and binaries of test
crates.
"""

from __future__ import annotations

import sys
import tempfile
import textwrap
import unittest
from pathlib import Path
from unittest import mock

_ROOT = Path(__file__).resolve().parent.parent
if str(_ROOT) not in sys.path:
    sys.path.insert(0, str(_ROOT))

from scripts import check_binary_logging_init as check  # noqa: E402

_WORKSPACE = """\
[workspace]
members = ["crates/*", "tests/*"]
exclude = ["crates/excluded"]
"""

_COMPLIANT_MAIN = """\
use clap::Parser;

#[derive(Parser)]
struct Args {
    #[command(flatten)]
    logging: ah_logging::CliLoggingArgs,
}

fn main() -> anyhow::Result<()> {
    let args = Args::parse();
    let _logging_guard = args.logging.init("compliant", false)?;
    tracing::info!("started");
    Ok(())
}
"""


class CheckBinaryLoggingInitTest(unittest.TestCase):
    def setUp(self) -> None:
        self._tmp = tempfile.TemporaryDirectory(prefix="check-binary-logging-init-")
        self.root = Path(self._tmp.name)
        self.write("Cargo.toml", _WORKSPACE)
        # The repository's own exemptions name files these fixtures lack.
        exempt = mock.patch.object(check, "EXEMPT", {})
        exempt.start()
        self.addCleanup(exempt.stop)

    def tearDown(self) -> None:
        self._tmp.cleanup()

    def write(self, relative: str, text: str) -> None:
        path = self.root / relative
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text(textwrap.dedent(text), encoding="utf-8")

    def package(self, directory: str, name: str, extra: str = "") -> None:
        self.write(
            f"{directory}/Cargo.toml",
            f'[package]\nname = "{name}"\nversion = "0.1.0"\nedition = "2021"\n{extra}',
        )

    def violations(self) -> list[str]:
        return check.find_violations(self.root)

    def test_a_direct_fmt_init_is_named_with_its_line(self) -> None:
        self.package("crates/direct", "direct")
        self.write(
            "crates/direct/src/main.rs",
            """\
            fn main() {
                tracing_subscriber::fmt::init();
            }
            """,
        )
        violations = self.violations()
        self.assertEqual(len(violations), 1, violations)
        self.assertIn("crates/direct/src/main.rs:2:", violations[0])
        self.assertIn("binary `direct`", violations[0])
        self.assertIn("tracing_subscriber::fmt::init()", violations[0])

    def test_each_spelling_of_an_installation_is_named(self) -> None:
        spellings = {
            "builder": "tracing_subscriber::fmt().with_target(false).init();",
            "imported_builder": "fmt().with_env_filter(filter).init();",
            "registry": "tracing_subscriber::registry().with(layer).init();",
            "fmt_subscriber": "let s = FmtSubscriber::builder().finish();",
            "global_default": "tracing::subscriber::set_global_default(s).unwrap();",
            "scoped_default": "let _g = tracing::subscriber::set_default(s);",
            "log_backend": "env_logger::init();",
        }
        for name, statement in spellings.items():
            self.package(f"crates/{name}", name)
            self.write(f"crates/{name}/src/main.rs", f"fn main() {{\n    {statement}\n}}\n")
        violations = "\n".join(self.violations())
        for name in spellings:
            self.assertIn(f"crates/{name}/src/main.rs:2:", violations, name)

    def test_a_binary_logging_through_ah_logging_passes(self) -> None:
        self.package("crates/compliant", "compliant")
        self.write("crates/compliant/src/main.rs", _COMPLIANT_MAIN)
        self.assertEqual(self.violations(), [])

    def test_installations_the_binary_does_not_build_are_ignored(self) -> None:
        self.package("crates/quiet", "quiet")
        self.write(
            "crates/quiet/src/main.rs",
            """\
            // tracing_subscriber::fmt::init() used to be here.
            /* and here: tracing_subscriber::fmt().init(); */
            fn main() {
                let advice = "do not call tracing_subscriber::fmt::init()";
                let raw = r#"FmtSubscriber::builder()"#;
                let _ = (advice, raw, '"');
            }

            #[cfg(test)]
            #[allow(clippy::unwrap_used)]
            mod tests {
                #[test]
                fn logs() {
                    tracing_subscriber::fmt().with_test_writer().try_init().ok();
                }
            }

            #[cfg(all(test, unix))]
            fn helper() {
                tracing_subscriber::fmt::init();
            }
            """,
        )
        self.assertEqual(self.violations(), [])

    def test_a_module_of_the_binary_is_read(self) -> None:
        self.package("crates/tool", "tool")
        self.write(
            "crates/tool/src/bin/tool/main.rs",
            """\
            mod logging;
            #[cfg(test)]
            mod tests;
            fn main() {
                logging::init();
            }
            """,
        )
        self.write(
            "crates/tool/src/bin/tool/logging.rs",
            """\
            pub fn init() {
                tracing_subscriber::fmt().init();
            }
            """,
        )
        self.write(
            "crates/tool/src/bin/tool/tests.rs",
            "fn t() { tracing_subscriber::fmt::init(); }\n",
        )
        violations = self.violations()
        self.assertEqual(len(violations), 1, violations)
        self.assertIn("crates/tool/src/bin/tool/logging.rs:2:", violations[0])
        self.assertIn("binary `tool`", violations[0])

    def test_a_path_attribute_module_is_read(self) -> None:
        self.package("crates/pathmod", "pathmod")
        self.write(
            "crates/pathmod/src/main.rs",
            """\
            #[cfg(unix)]
            #[path = "platform/unix_logging.rs"]
            mod logging;
            fn main() {}
            """,
        )
        self.write(
            "crates/pathmod/src/platform/unix_logging.rs",
            "pub fn init() { tracing_subscriber::fmt::init(); }\n",
        )
        violations = self.violations()
        self.assertEqual(len(violations), 1, violations)
        self.assertIn("crates/pathmod/src/platform/unix_logging.rs:1:", violations[0])

    def test_a_declared_bin_outside_src_is_read(self) -> None:
        self.package(
            "crates/recorder",
            "recorder",
            '\n[[bin]]\nname = "inspect"\npath = "../../tools/inspect.rs"\n',
        )
        self.write("tools/inspect.rs", "fn main() {\n    tracing_subscriber::fmt::init();\n}\n")
        violations = self.violations()
        self.assertEqual(len(violations), 1, violations)
        self.assertIn("tools/inspect.rs:2:", violations[0])
        self.assertIn("binary `inspect` (package `recorder`)", violations[0])

    def test_test_crates_and_excluded_members_are_not_read(self) -> None:
        for directory, name in (("tests/fixture", "fixture"), ("crates/excluded", "excluded")):
            self.package(directory, name)
            self.write(f"{directory}/src/main.rs", "fn main() { tracing_subscriber::fmt::init(); }\n")
        self.assertEqual(self.violations(), [])

    def test_an_exempt_binary_passes_and_a_stale_exemption_fails(self) -> None:
        self.package("crates/direct", "direct")
        self.write("crates/direct/src/main.rs", "fn main() { tracing_subscriber::fmt::init(); }\n")
        self.package("crates/compliant", "compliant")
        self.write("crates/compliant/src/main.rs", _COMPLIANT_MAIN)
        exempt = {
            "crates/direct/src/main.rs": "its writer is wrapped elsewhere",
            "crates/compliant/src/main.rs": "no longer needed",
        }
        with mock.patch.object(check, "EXEMPT", exempt):
            violations = self.violations()
        self.assertEqual(len(violations), 1, violations)
        self.assertIn("crates/compliant/src/main.rs: listed in EXEMPT", violations[0])

    def test_main_exits_one_and_names_the_binary(self) -> None:
        self.package("crates/direct", "direct")
        self.write("crates/direct/src/main.rs", "fn main() { tracing_subscriber::fmt::init(); }\n")
        with mock.patch("sys.stderr") as stderr:
            status = check.main(["--root", str(self.root)])
        self.assertEqual(status, 1)
        printed = "".join(call.args[0] for call in stderr.write.call_args_list)
        self.assertIn("crates/direct/src/main.rs:1:", printed)


class RepositoryTest(unittest.TestCase):
    """The checker over this repository, with its real exemptions."""

    def test_the_repository_passes(self) -> None:
        self.maxDiff = None
        self.assertEqual(check.find_violations(_ROOT), [])

    def test_the_repository_scan_reads_binaries(self) -> None:
        # Guards the check above against passing vacuously: the real tree has
        # binaries in non-test crates, and their sources are read.
        members = [
            member
            for member in check.workspace_members(_ROOT)
            if not check.is_test_crate(_ROOT.resolve(), member)
        ]
        found = [binary for member in members for binary in check.binaries(member)]
        self.assertGreater(len(found), 50, found)
        self.assertIn("ah", {binary.name for binary in found})


if __name__ == "__main__":
    unittest.main()
