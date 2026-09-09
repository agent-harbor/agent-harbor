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


def _scrubbed_git_env() -> dict[str, str]:
    """The ambient environment with every `GIT_*` variable removed.

    Load-bearing, and the reason is a defect this file caused rather than
    caught. Git exports `GIT_DIR`, `GIT_INDEX_FILE`, `GIT_PREFIX` and friends
    to the processes it runs, so when these tests execute as the
    `verify-crlf-guard` hook they inherit a pointer to the HOST repository.
    `subprocess.run(..., cwd=<scratch repo>)` does not undo that: `cwd` moves
    the working directory, while `GIT_DIR`/`GIT_INDEX_FILE` still name the real
    repository, and git believes the explicit variables.

    The scratch fixture's own `git add -A` then reads the empty scratch tree
    and writes the result into the HOST index — recording every tracked file in
    this repository as deleted. Observed exactly once, staging 9655 phantom
    deletions during an unrelated commit; the working tree was untouched and
    `git reset` restored it, but the commit was blocked and the cause looked
    nothing like its origin.

    Scrubbing the whole `GIT_*` namespace rather than the two known names is
    deliberate: `GIT_WORK_TREE`, `GIT_OBJECT_DIRECTORY` and
    `GIT_ALTERNATE_OBJECT_DIRECTORIES` reach the same repository by other
    routes, and a future git may add more.
    """

    return {k: v for k, v in os.environ.items() if not k.startswith("GIT_")}


def _git(cwd: Path, *args: str) -> subprocess.CompletedProcess[bytes]:
    # `env=_scrubbed_git_env()` is load-bearing, not hygiene — see
    # `_scrubbed_git_env`. Without it this call writes into the HOST index
    # whenever the suite runs as the `verify-crlf-guard` hook.
    return subprocess.run(
        ["git", *args],
        cwd=cwd,
        check=True,
        capture_output=True,
        env=_scrubbed_git_env(),
    )


def _tracked_eol(cwd: Path) -> dict[str, tuple[str, str, str]]:
    """Return tracked paths mapped to git's index/worktree EOL state."""

    listed = _git(cwd, "ls-files", "--eol", "-z")
    entries: dict[str, tuple[str, str, str]] = {}
    for record in listed.stdout.decode("utf-8", "surrogateescape").split("\0"):
        if not record:
            continue
        metadata, path = record.split("\t", 1)
        parts = metadata.split(None, 2)
        assert len(parts) >= 2, f"unexpected git ls-files --eol record: {record!r}"
        index_state = parts[0].removeprefix("i/")
        worktree_state = parts[1].removeprefix("w/")
        attr_state = ""
        if len(parts) == 3:
            attr_state = parts[2].removeprefix("attr/").strip()
        entries[path] = (index_state, worktree_state, attr_state)
    return entries


def _noncanonical_text_blobs(
    entries: dict[str, tuple[str, str, str]],
) -> dict[str, tuple[str, str]]:
    """Return tracked text paths whose git index state is not canonical LF."""

    return {
        path: (index_state, attr_state)
        for path, (index_state, _, attr_state) in entries.items()
        if attr_state != "-text" and index_state in {"crlf", "mixed"}
    }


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
        # Strip `GIT_*` from the ambient environment for the body of the test,
        # not only from the `_git` subprocesses above. The cases call
        # `check_crlf.main()` IN-PROCESS, and the hook module runs its own
        # `git show HEAD:<path>` / `git check-attr` through `subprocess`; those
        # inherit `os.environ` directly, so an unscrubbed `GIT_DIR` would send
        # them at the host repository while `cwd` pointed at the scratch one.
        # That does not merely risk corruption — it silently answers every
        # assertion from the WRONG repository, which is a green suite that
        # tested nothing. See `_scrubbed_git_env`.
        inherited_git_vars = {k: v for k, v in os.environ.items() if k.startswith("GIT_")}
        for name in inherited_git_vars:
            del os.environ[name]
        try:
            yield repo
        finally:
            os.chdir(previous)
            os.environ.update(inherited_git_vars)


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

    def test_tracked_text_blobs_are_canonical_lf(self) -> None:
        entries = _tracked_eol(ROOT)
        offenders = _noncanonical_text_blobs(entries)
        self.assertEqual(
            offenders,
            {},
            "tracked text blobs are not canonical LF in git; run "
            "`git add --renormalize -- <paths>`",
        )

    def test_eol_listing_flags_crlf_index_blobs_even_for_crlf_checkouts(self) -> None:
        with scratch_repo(attributes="") as repo:
            wrapper = repo / "wrapper.cmd"
            wrapper.write_bytes(b"@echo off\r\nexit /b 0\r\n")
            _git(repo, "add", "wrapper.cmd")
            _git(repo, "commit", "-q", "-m", "add wrapper")
            (repo / ".gitattributes").write_bytes(b"*.cmd text eol=crlf\n")
            _git(repo, "add", ".gitattributes")
            _git(repo, "commit", "-q", "-m", "declare cmd checkout crlf")

            malformed = _tracked_eol(repo)["wrapper.cmd"]
            self.assertEqual(malformed, ("crlf", "crlf", "text eol=crlf"))
            self.assertEqual(
                _noncanonical_text_blobs(_tracked_eol(repo)),
                {"wrapper.cmd": ("crlf", "text eol=crlf")},
            )

            _git(repo, "add", "--renormalize", "wrapper.cmd")
            _git(repo, "checkout", "--", "wrapper.cmd")
            canonical = _tracked_eol(repo)["wrapper.cmd"]
            self.assertEqual(canonical, ("lf", "crlf", "text eol=crlf"))
            self.assertEqual(_noncanonical_text_blobs(_tracked_eol(repo)), {})

    def test_cmd_checkout_remains_crlf(self) -> None:
        index_state, worktree_state, attr_state = _tracked_eol(ROOT)["dev-bin/cargo.cmd"]
        self.assertEqual(attr_state, "text eol=crlf")
        self.assertEqual(index_state, "lf")
        self.assertEqual(worktree_state, "crlf")


class GitEnvironmentIsolationTests(unittest.TestCase):
    """The fixture must not reach the repository git points it at.

    These tests run as the `verify-crlf-guard` pre-commit hook, and git exports
    `GIT_DIR`/`GIT_INDEX_FILE` to its hooks. Before `_scrubbed_git_env`, the
    scratch fixture's `git add -A` wrote through those variables into the HOST
    index and staged every tracked file in this repository as deleted.
    """

    def test_scratch_fixture_does_not_write_through_an_inherited_git_dir(self) -> None:
        """A hook-shaped environment must leave the pointed-at repo untouched.

        Builds a decoy repository, points `GIT_DIR`/`GIT_INDEX_FILE` at it
        exactly as git would for a hook, then drives the fixture. The decoy's
        index must be byte-identical afterwards. Without the scrub this fails
        with the decoy's files staged as deleted.
        """

        with tempfile.TemporaryDirectory() as raw:
            decoy = Path(raw)
            _git(decoy, "init", "-q", "-b", "main")
            _git(decoy, "config", "user.email", "decoy@example.invalid")
            _git(decoy, "config", "user.name", "Decoy")
            (decoy / "tracked.txt").write_bytes(b"keep me\n")
            _git(decoy, "add", "-A")
            _git(decoy, "commit", "-q", "-m", "initial")

            index_before = (decoy / ".git" / "index").read_bytes()

            preserved = {k: v for k, v in os.environ.items() if k.startswith("GIT_")}
            os.environ["GIT_DIR"] = str(decoy / ".git")
            os.environ["GIT_INDEX_FILE"] = str(decoy / ".git" / "index")
            try:
                # The body is irrelevant; building and entering the fixture is
                # what used to corrupt the decoy.
                with scratch_repo():
                    self.assertEqual(check_crlf.main(["source.rs"]), 0)
            finally:
                for name in ("GIT_DIR", "GIT_INDEX_FILE"):
                    os.environ.pop(name, None)
                os.environ.update(preserved)

            self.assertEqual(
                (decoy / ".git" / "index").read_bytes(),
                index_before,
                "the fixture wrote through an inherited GIT_DIR into another "
                "repository's index",
            )
            status = subprocess.run(
                ["git", "status", "--porcelain"],
                cwd=decoy,
                capture_output=True,
                text=True,
                check=True,
                env=_scrubbed_git_env(),
            )
            self.assertEqual(
                status.stdout,
                "",
                "the pointed-at repository was modified by the fixture",
            )

    def test_scrubbed_env_drops_every_git_variable(self) -> None:
        """The scrub covers the namespace, not a hand-list of two names."""

        preserved = {k: v for k, v in os.environ.items() if k.startswith("GIT_")}
        os.environ["GIT_DIR"] = "/nonexistent/decoy.git"
        os.environ["GIT_WORK_TREE"] = "/nonexistent/worktree"
        os.environ["GIT_OBJECT_DIRECTORY"] = "/nonexistent/objects"
        try:
            scrubbed = _scrubbed_git_env()
            leaked = sorted(k for k in scrubbed if k.startswith("GIT_"))
            self.assertEqual(leaked, [], f"GIT_* variables survived the scrub: {leaked}")
            self.assertIn("PATH", scrubbed, "the scrub must preserve the rest of the env")
        finally:
            for name in ("GIT_DIR", "GIT_WORK_TREE", "GIT_OBJECT_DIRECTORY"):
                os.environ.pop(name, None)
            os.environ.update(preserved)


if __name__ == "__main__":
    unittest.main()
