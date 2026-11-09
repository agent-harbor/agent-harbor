#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

"""Regression tests for the per-file rustfmt hook."""

from __future__ import annotations

import importlib.util
import shutil
import tempfile
import unittest
import uuid
from pathlib import Path
from unittest import mock


ROOT = Path(__file__).resolve().parents[1]
MODULE_PATH = ROOT / "scripts" / "hooks" / "run-rustfmt.py"
SPEC = importlib.util.spec_from_file_location("run_rustfmt", MODULE_PATH)
assert SPEC is not None and SPEC.loader is not None
run_rustfmt = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(run_rustfmt)


class RustfmtHookTests(unittest.TestCase):
    def setUp(self) -> None:
        log_dir = ROOT / "target" / "test-logs" / "rustfmt-hook"
        log_dir.mkdir(parents=True, exist_ok=True)
        self.log_path = log_dir / f"{self._testMethodName}-{uuid.uuid4().hex}.log"
        self.log_path.write_text(f"test={self._testMethodName}\n", encoding="utf-8")

    def record(self, message: str) -> None:
        with self.log_path.open("a", encoding="utf-8") as handle:
            handle.write(message + "\n")

    def context(self) -> str:
        return f"details: {self.log_path} ({self.log_path.stat().st_size} bytes)"

    def test_formats_only_the_explicit_file(self) -> None:
        rustfmt = shutil.which("rustfmt")
        self.assertIsNotNone(rustfmt, "rustfmt is required by the formatting hook")

        with tempfile.TemporaryDirectory() as temporary:
            workspace = Path(temporary)
            (workspace / "Cargo.toml").write_text(
                '[package]\nname = "format-probe"\nversion = "0.0.0"\nedition = "2021"\n',
                encoding="utf-8",
            )
            (workspace / "rustfmt.toml").write_text("max_width = 100\n", encoding="utf-8")
            source_dir = workspace / "src"
            source_dir.mkdir()
            selected = source_dir / "lib.rs"
            sibling = source_dir / "sibling.rs"
            selected.write_text("mod sibling;\npub fn selected( ){ }\n", encoding="utf-8")
            sibling_before = "pub fn sibling( ){ }\n"
            sibling.write_text(sibling_before, encoding="utf-8")

            result = run_rustfmt.main(
                ["src/lib.rs"], workspace_root=workspace, rustfmt=rustfmt
            )
            self.record(f"result={result}")
            self.record(f"selected={selected.read_text(encoding='utf-8')!r}")
            self.record(f"sibling={sibling.read_text(encoding='utf-8')!r}")

            self.assertEqual(result, 0, self.context())
            self.assertEqual(
                selected.read_text(encoding="utf-8"),
                "mod sibling;\npub fn selected() {}\n",
                self.context(),
            )
            self.assertEqual(sibling.read_text(encoding="utf-8"), sibling_before, self.context())

    def test_resolves_workspace_inherited_edition(self) -> None:
        with tempfile.TemporaryDirectory() as temporary:
            workspace = Path(temporary)
            (workspace / "Cargo.toml").write_text(
                '[workspace]\nmembers = ["member"]\n[workspace.package]\nedition = "2024"\n',
                encoding="utf-8",
            )
            member = workspace / "member"
            (member / "src").mkdir(parents=True)
            (member / "Cargo.toml").write_text(
                '[package]\nname = "member"\nversion = "0.0.0"\nedition.workspace = true\n',
                encoding="utf-8",
            )
            source = member / "src" / "lib.rs"
            source.write_text("pub fn probe() {}\n", encoding="utf-8")

            edition = run_rustfmt.cargo_edition(source, workspace)
            self.record(f"edition={edition}")
            self.assertEqual(edition, "2024", self.context())

    def test_invocation_disables_child_traversal(self) -> None:
        with tempfile.TemporaryDirectory() as temporary:
            workspace = Path(temporary)
            (workspace / "Cargo.toml").write_text(
                '[package]\nname = "probe"\nversion = "0.0.0"\nedition = "2021"\n',
                encoding="utf-8",
            )
            source = workspace / "lib.rs"
            source.write_text("pub fn probe() {}\n", encoding="utf-8")

            completed = mock.Mock(returncode=0)
            with (
                mock.patch.object(run_rustfmt, "drop_symlinks", side_effect=lambda paths: paths),
                mock.patch.object(run_rustfmt.subprocess, "run", return_value=completed) as invoke,
            ):
                result = run_rustfmt.main(
                    [str(source)], workspace_root=workspace, rustfmt="rustfmt-probe"
                )

            command = invoke.call_args.args[0]
            self.record(f"result={result}")
            self.record(f"command={command!r}")
            self.assertEqual(result, 0, self.context())
            self.assertIn("skip_children=true", command, self.context())
            self.assertNotIn("cargo", command, self.context())
            # Compare against the RESOLVED path: `run_rustfmt` passes
            # `source.resolve()` (run-rustfmt.py), and on macOS the temp dir
            # `/var/folders/...` is a symlink to `/private/var/folders/...`, so
            # an unresolved comparison fails here and only here. The product is
            # right — resolving is what keeps rustfmt off a symlinked duplicate
            # of a file it has already formatted — so the fixture matches it
            # rather than the reverse.
            self.assertEqual(command[-1], str(source.resolve()), self.context())

    def test_one_unformattable_file_does_not_hide_the_rest(self) -> None:
        """A failure is reported, and every later file is still formatted.

        The loop used to return on the first non-zero rustfmt, so a single
        unparsable file silently left every file selected after it
        unformatted -- and the commit that followed, once the bad file was
        fixed, was rejected by the same hook for the files it had skipped.
        """
        rustfmt = shutil.which("rustfmt")
        self.assertIsNotNone(rustfmt, "rustfmt is required by the formatting hook")

        with tempfile.TemporaryDirectory() as temporary:
            workspace = Path(temporary)
            (workspace / "Cargo.toml").write_text(
                '[package]\nname = "batch-probe"\nversion = "0.0.0"\nedition = "2021"\n',
                encoding="utf-8",
            )
            (workspace / "rustfmt.toml").write_text("max_width = 100\n", encoding="utf-8")
            source_dir = workspace / "src"
            source_dir.mkdir()
            broken = source_dir / "broken.rs"
            later = source_dir / "later.rs"
            broken.write_text("pub fn broken( {\n", encoding="utf-8")
            later.write_text("pub fn later( ){ }\n", encoding="utf-8")

            result = run_rustfmt.main(
                ["src/broken.rs", "src/later.rs"], workspace_root=workspace, rustfmt=rustfmt
            )
            self.record(f"result={result}")
            self.record(f"later={later.read_text(encoding='utf-8')!r}")

            self.assertNotEqual(result, 0, self.context())
            self.assertEqual(
                later.read_text(encoding="utf-8"), "pub fn later() {}\n", self.context()
            )

    def test_hook_configuration_uses_the_isolated_wrapper(self) -> None:
        config = (ROOT / ".pre-commit-config.yaml").read_text(encoding="utf-8")
        self.record("loaded .pre-commit-config.yaml")
        self.assertIn("entry: python3 scripts/hooks/run-rustfmt.py", config, self.context())
        self.assertNotIn("out=$(cargo fmt", config, self.context())
        self.assertNotIn("Skipping cargo fmt", config, self.context())


if __name__ == "__main__":
    unittest.main()
