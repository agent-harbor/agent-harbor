#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

"""Regression tests for the CRLF-churn guard.

Every case runs the hook against a real throwaway git repository rather than
a mocked one, because the interesting behaviour is entirely a function of
what `git check-attr` and `git show HEAD:<path>` report — mocking those
would test the mock.
"""

from __future__ import annotations

import importlib.util
import os
import subprocess
import tempfile
import unittest
from contextlib import contextmanager
from pathlib import Path


ROOT = Path(__file__).resolve().parents[1]
MODULE_PATH = ROOT / "scripts" / "hooks" / "check-crlf.py"
SPEC = importlib.util.spec_from_file_location("check_crlf", MODULE_PATH)
assert SPEC is not None and SPEC.loader is not None
check_crlf = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(check_crlf)


def _git(cwd: Path, *args: str) -> None:
    subprocess.run(["git", *args], cwd=cwd, check=True, capture_output=True)


@contextmanager
def scratch_repo(attributes: str = "* text=auto eol=lf\n"):
    """Yield a git repo with one LF-committed file and given .gitattributes."""

    with tempfile.TemporaryDirectory() as raw:
        repo = Path(raw)
        _git(repo, "init", "-q", "-b", "main")
        _git(repo, "config", "user.email", "test@example.invalid")
        _git(repo, "config", "user.name", "Test")
        # Disable git's own normalisation so the fixture controls the bytes.
        _git(repo, "config", "core.autocrlf", "false")
        (repo / ".gitattributes").write_bytes(attributes.encode())
        (repo / "source.rs").write_bytes(b"fn main() {}\nfn other() {}\n")
        _git(repo, "add", "-A")
        _git(repo, "commit", "-q", "-m", "initial")
        previous = Path.cwd()
        os.chdir(repo)
        try:
            yield repo
        finally:
            os.chdir(previous)


class CrlfGuardTests(unittest.TestCase):
    def test_crlf_rewrite_of_an_lf_file_is_refused(self) -> None:
        """The exact failure this guard exists for."""

        with scratch_repo() as repo:
            (repo / "source.rs").write_bytes(b"fn main() {}\r\nfn other() {}\r\n")
            self.assertEqual(
                check_crlf.main(["source.rs"]),
                1,
                "a whole-file LF->CRLF rewrite must be refused",
            )
            message = check_crlf.check("source.rs")
            assert message is not None
            self.assertIn("2 of 2 lines end CRLF", message)
            self.assertIn("an LF file in HEAD", message)

    def test_unchanged_lf_file_passes(self) -> None:
        with scratch_repo():
            self.assertEqual(check_crlf.main(["source.rs"]), 0)

    def test_new_crlf_file_is_refused(self) -> None:
        with scratch_repo() as repo:
            (repo / "fresh.rs").write_bytes(b"a\r\nb\r\n")
            self.assertEqual(check_crlf.main(["fresh.rs"]), 1)
            message = check_crlf.check("fresh.rs")
            assert message is not None
            self.assertIn("a new file", message)

    def test_file_declared_eol_crlf_is_exempt(self) -> None:
        """`dev-bin/cargo.cmd` is the live case: cmd.exe requires CRLF."""

        with scratch_repo(attributes="* text=auto eol=lf\n*.cmd text eol=crlf\n") as repo:
            (repo / "wrapper.cmd").write_bytes(b"@echo off\r\nexit /b 0\r\n")
            self.assertEqual(check_crlf.main(["wrapper.cmd"]), 0)

    def test_file_declared_binary_is_exempt(self) -> None:
        with scratch_repo(attributes="* text=auto eol=lf\n*.pack -text\n") as repo:
            (repo / "blob.pack").write_bytes(b"x\r\ny\r\n")
            self.assertEqual(check_crlf.main(["blob.pack"]), 0)

    def test_file_that_was_already_crlf_in_head_is_exempt(self) -> None:
        """The guard blocks the transition; it does not relitigate history."""

        with scratch_repo(attributes="* -text\n") as repo:
            (repo / "legacy.txt").write_bytes(b"a\r\nb\r\n")
            _git(repo, "add", "-A")
            _git(repo, "commit", "-q", "-m", "legacy crlf")
            (repo / "legacy.txt").write_bytes(b"a\r\nb\r\nc\r\n")
            # Re-declare as text so the -text exemption is not what passes it.
            (repo / ".gitattributes").write_bytes(b"* text=auto eol=lf\n")
            self.assertEqual(check_crlf.main(["legacy.txt"]), 0)

    def test_binary_content_is_exempt_without_an_attribute(self) -> None:
        with scratch_repo() as repo:
            (repo / "image.dat").write_bytes(b"\x00\x01\r\n\x02")
            self.assertEqual(check_crlf.main(["image.dat"]), 0)

    def test_missing_file_is_not_an_error(self) -> None:
        with scratch_repo():
            self.assertEqual(check_crlf.main(["does-not-exist.rs"]), 0)

    def test_fix_restores_lf(self) -> None:
        with scratch_repo() as repo:
            target = repo / "source.rs"
            target.write_bytes(b"fn main() {}\r\nfn other() {}\r\n")
            self.assertEqual(check_crlf.main(["--fix", "source.rs"]), 0)
            self.assertEqual(target.read_bytes(), b"fn main() {}\nfn other() {}\n")
            self.assertEqual(check_crlf.main(["source.rs"]), 0)


class RepositoryIsLfTests(unittest.TestCase):
    """The tree itself must satisfy the guard, or the guard is decorative."""

    # cmd.exe reads .cmd files with CRLF; that is declared in .gitattributes.
    EXPECTED_CRLF = {"dev-bin/cargo.cmd"}

    def test_no_tracked_text_file_carries_crlf(self) -> None:
        listed = subprocess.run(
            ["git", "grep", "-Il", "\r", "--", "."],
            cwd=ROOT,
            capture_output=True,
            text=True,
            check=False,
        )
        offenders = {
            line.strip()
            for line in listed.stdout.splitlines()
            if line.strip()
        } - self.EXPECTED_CRLF
        self.assertEqual(
            offenders,
            set(),
            "tracked text files carry CRLF; run "
            "`python3 scripts/hooks/check-crlf.py --fix <paths>`",
        )


if __name__ == "__main__":
    unittest.main()
