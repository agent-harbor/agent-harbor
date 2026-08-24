#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

"""Regression tests for the `cargo metadata --locked` gate.

The unit cases build a real (tiny) cargo workspace and run a real cargo, so
they exercise the actual failure mode rather than a mock of it. They are
skipped when no cargo is on PATH.

The last case is the one that matters most: it asserts THIS repository's lock
satisfies `--locked`, which is the condition that has silently broken five
times.
"""

from __future__ import annotations

import importlib.util
import os
import shutil
import subprocess
import tempfile
import unittest
from pathlib import Path


ROOT = Path(__file__).resolve().parents[1]
MODULE_PATH = ROOT / "scripts" / "hooks" / "check-cargo-lock.py"
SPEC = importlib.util.spec_from_file_location("check_cargo_lock", MODULE_PATH)
assert SPEC is not None and SPEC.loader is not None
check_cargo_lock = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(check_cargo_lock)


CARGO = shutil.which("cargo")

ROOT_MANIFEST = """\
[package]
name = "lock-gate-fixture"
version = "0.1.0"
edition = "2021"

[dependencies]
lock-gate-helper = { path = "helper" }
"""

HELPER_MANIFEST = """\
[package]
name = "lock-gate-helper"
version = "0.1.0"
edition = "2021"
"""


def _make_workspace(directory: Path) -> Path:
    """Build a two-crate, network-free workspace with a real lock file."""

    (directory / "src").mkdir(parents=True, exist_ok=True)
    (directory / "src" / "lib.rs").write_text("", encoding="utf-8", newline="\n")
    (directory / "helper" / "src").mkdir(parents=True, exist_ok=True)
    (directory / "helper" / "src" / "lib.rs").write_text("", encoding="utf-8", newline="\n")
    (directory / "helper" / "Cargo.toml").write_text(
        HELPER_MANIFEST, encoding="utf-8", newline="\n"
    )
    manifest = directory / "Cargo.toml"
    manifest.write_text(ROOT_MANIFEST, encoding="utf-8", newline="\n")
    subprocess.run(
        [CARGO, "generate-lockfile", "--offline", "--manifest-path", str(manifest)],
        cwd=directory,
        capture_output=True,
        check=True,
    )
    return manifest


@unittest.skipIf(CARGO is None, "cargo is not on PATH")
class CargoLockGateTests(unittest.TestCase):
    def test_a_consistent_lock_passes(self) -> None:
        with tempfile.TemporaryDirectory() as raw:
            manifest = _make_workspace(Path(raw))
            self.assertEqual(
                check_cargo_lock.check_locked(manifest, cargo=CARGO).returncode,
                0,
                "a freshly generated lock must satisfy --locked",
            )
            self.assertEqual(check_cargo_lock.main([str(manifest), "--cargo", CARGO]), 0)

    def test_a_spurious_dependency_edge_is_refused(self) -> None:
        """The exact shape of the recurring detours-rs -> cc defect."""

        with tempfile.TemporaryDirectory() as raw:
            manifest = _make_workspace(Path(raw))
            lock = manifest.parent / "Cargo.lock"
            text = lock.read_text(encoding="utf-8")
            # Give the leaf package a dependency edge its manifest does not
            # declare — precisely what the stray `"cc",` line in the
            # `detours-rs` block is.
            needle = 'name = "lock-gate-helper"\nversion = "0.1.0"\n'
            self.assertIn(needle, text, f"unexpected lock layout:\n{text}")
            text = text.replace(
                needle,
                needle + 'dependencies = [\n "lock-gate-fixture",\n]\n',
            )
            lock.write_text(text, encoding="utf-8", newline="\n")

            result = check_cargo_lock.check_locked(manifest, cargo=CARGO)
            self.assertNotEqual(
                result.returncode,
                0,
                f"a lock with an undeclared edge must fail --locked; lock was:\n{text}",
            )
            self.assertEqual(check_cargo_lock.main([str(manifest), "--cargo", CARGO]), 1)

    def test_a_missing_dependency_edge_is_refused(self) -> None:
        with tempfile.TemporaryDirectory() as raw:
            manifest = _make_workspace(Path(raw))
            lock = manifest.parent / "Cargo.lock"
            text = lock.read_text(encoding="utf-8")
            needle = 'dependencies = [\n "lock-gate-helper",\n]\n'
            self.assertIn(needle, text, f"unexpected lock layout:\n{text}")
            lock.write_text(text.replace(needle, ""), encoding="utf-8", newline="\n")
            self.assertNotEqual(
                check_cargo_lock.check_locked(manifest, cargo=CARGO).returncode, 0
            )

    def test_a_missing_manifest_is_skipped_not_failed(self) -> None:
        """An un-initialised `platform/` submodule is not a lock defect."""

        with tempfile.TemporaryDirectory() as raw:
            absent = Path(raw) / "nowhere" / "Cargo.toml"
            self.assertEqual(check_cargo_lock.main([str(absent), "--cargo", CARGO or "cargo"]), 0)


@unittest.skipIf(CARGO is None, "cargo is not on PATH")
class ThisRepositoryTests(unittest.TestCase):
    def test_the_workspace_lock_satisfies_locked(self) -> None:
        manifest = ROOT / "Cargo.toml"
        result = check_cargo_lock.check_locked(manifest, cargo=CARGO)
        self.assertEqual(
            result.returncode,
            0,
            "Cargo.lock does not satisfy --locked:\n"
            + (result.stderr or "")
            + "\n"
            + check_cargo_lock.explain(manifest, cargo=CARGO),
        )


if __name__ == "__main__":
    unittest.main()
