#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

"""Regression tests for the tracked-file drift watcher.

The watcher is a diagnostic that runs *alongside* a live prek run, so its first
obligation is to be passive. These tests pin down the two ways it was not:

* it polled `git diff` at 5 Hz trusting `--no-optional-locks` to keep git from
  rewriting the index. The flag is honoured by `git status` and is **not
  implemented for `git diff`** (git 2.53.0), so the observer was writing to the
  repository it was observing. The fix routes every git read through a private
  copy of the index via `GIT_INDEX_FILE`.
* it passed `Popen.returncode` straight through, so a SIGTERM'd child made the
  script exit 241 instead of the conventional 143.
"""

from __future__ import annotations

import hashlib
import importlib.util
import os
import shutil
import subprocess
import tempfile
import unittest
import unittest.mock
import uuid
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
MODULE_PATH = ROOT / "scripts" / "watch-tracked-file-drift.py"
SPEC = importlib.util.spec_from_file_location("watch_tracked_file_drift", MODULE_PATH)
assert SPEC is not None and SPEC.loader is not None
watcher_module = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(watcher_module)

#: The diff prek itself runs, minus the leading `git`, for the control readings.
DIFF_ARGUMENTS = list(watcher_module.DIFF_COMMAND[1:])


def git(*arguments: str, cwd: Path) -> subprocess.CompletedProcess[bytes]:
    """Run git with a scrubbed environment, the way the watcher does."""

    environment = watcher_module.git_env()
    environment.pop("GIT_INDEX_FILE", None)
    return subprocess.run(
        ["git", *arguments], cwd=cwd, capture_output=True, env=environment, check=False
    )


class _CapturingLog:
    """A `DriftLog` stand-in that keeps the lines in memory."""

    def __init__(self, path: Path) -> None:
        self.path = path
        self.lines: list[str] = []

    def write(self, kind: str, message: str) -> None:
        self.lines.append(f"{kind} {message}")


class WatcherPassivityTests(unittest.TestCase):
    def setUp(self) -> None:
        log_dir = ROOT / "target" / "test-logs" / "watch-tracked-file-drift"
        log_dir.mkdir(parents=True, exist_ok=True)
        self.log_path = log_dir / f"{self._testMethodName}-{uuid.uuid4().hex}.log"
        self.log_path.write_text(f"test={self._testMethodName}\n", encoding="utf-8")

        self._temporary = tempfile.TemporaryDirectory()
        self.addCleanup(self._temporary.cleanup)
        self.repository = Path(self._temporary.name) / "repo"
        self.repository.mkdir()
        git("init", "-q", ".", cwd=self.repository)
        git("config", "user.email", "test@example.invalid", cwd=self.repository)
        git("config", "user.name", "Test", cwd=self.repository)
        for index in range(40):
            (self.repository / f"f{index}.txt").write_text(f"line {index}\n" * 20)
        git("add", "-A", cwd=self.repository)
        git("commit", "-qm", "init", cwd=self.repository)
        # A dirty tree, so the diff under test has content to disagree about.
        (self.repository / "f0.txt").write_text("CHANGED\n" * 50)

        self.mirror_directory = Path(self._temporary.name) / "logs"
        self.mirror_directory.mkdir()
        self.log = _CapturingLog(self.mirror_directory / "watch.log")

    def record(self, message: str) -> None:
        with self.log_path.open("a", encoding="utf-8") as handle:
            handle.write(message + "\n")

    def context(self) -> str:
        return f"details: {self.log_path} ({self.log_path.stat().st_size} bytes)"

    # -- helpers -------------------------------------------------------

    def index_path(self, repository: Path | None = None) -> Path:
        repository = repository or self.repository
        completed = git("rev-parse", "--git-path", "index", cwd=repository)
        path = Path(completed.stdout.decode().strip())
        return path if path.is_absolute() else repository / path

    def fingerprint(self, path: Path) -> tuple[int, int, str]:
        status = path.stat()
        return (status.st_size, status.st_mtime_ns, hashlib.sha256(path.read_bytes()).hexdigest())

    def make_mirror(self, repository: Path | None = None) -> object:
        repository = repository or self.repository
        return watcher_module._IndexMirror(
            repository,
            self.mirror_directory / "git-index.mirror",
            self.log,
            watcher_module.git_env(),
        )

    def diff_through(self, environment: dict[str, str], repository: Path | None = None) -> bytes:
        repository = repository or self.repository
        return subprocess.run(
            ["git", *DIFF_ARGUMENTS],
            cwd=repository or self.repository,
            capture_output=True,
            env=environment,
            check=False,
        ).stdout

    # -- the passivity guarantee ---------------------------------------

    def test_polls_read_through_a_copy_of_the_index(self) -> None:
        """`GIT_INDEX_FILE` must point at a mirror, not at the real index.

        This is the whole mechanism. Without it the poll's index writes land on
        the repository prek is running against; `--no-optional-locks`, which the
        script previously relied on, is not implemented for `git diff`.
        """

        mirror = self.make_mirror()
        # Compare the single variable, never the whole environment: an
        # assertion that embeds os.environ buries the failure in 130 KB of noise.
        configured = mirror.environment().get("GIT_INDEX_FILE")
        self.record(f"GIT_INDEX_FILE={configured!r}")
        self.assertFalse(mirror.degraded, self.context())
        self.assertEqual(configured, str(mirror.path), self.context())
        self.assertTrue(mirror.path.is_file(), self.context())
        self.assertNotEqual(mirror.path.resolve(), self.index_path().resolve(), self.context())
        self.assertEqual(
            mirror.path.read_bytes(), self.index_path().read_bytes(), self.context()
        )

    def test_the_mirrored_diff_matches_the_real_one(self) -> None:
        """A passive observer is worthless if it answers a different question."""

        mirror = self.make_mirror()
        control = self.diff_through(watcher_module.git_env())
        mirrored = self.diff_through(mirror.environment())
        self.record(f"control={len(control)} bytes, mirrored={len(mirrored)} bytes")
        self.assertTrue(control, "the fixture repository should have a non-empty diff")
        self.assertEqual(control, mirrored, self.context())

    def test_a_burst_of_polls_leaves_the_real_index_untouched(self) -> None:
        """The property the mechanism exists for, asserted directly."""

        index = self.index_path()
        mirror = self.make_mirror()
        before = self.fingerprint(index)
        for _ in range(10):
            # Stat-stale the worktree the way a build does, which is what makes
            # git want to refresh (and rewrite) the index in the first place.
            for path in self.repository.glob("f*.txt"):
                os.utime(path, None)
            mirror.refresh()
            self.diff_through(mirror.environment())
        after = self.fingerprint(index)
        self.record(f"index before={before}\nindex after ={after}")
        self.assertEqual(before, after, self.context())

    def test_the_mirror_refreshes_when_the_index_changes(self) -> None:
        """Copy freshness: a hook that stages a fix must not desynchronise us.

        Without the re-copy the watcher would keep comparing against the index as
        it was when the run started, and every later poll would answer a question
        prek had stopped asking.
        """

        mirror = self.make_mirror()
        first = mirror.refreshes
        before = self.diff_through(mirror.environment())
        self.assertTrue(before, "the fixture repository should have a non-empty diff")

        # Stage the modification: the index now matches the worktree, so the
        # diff prek would compute becomes empty.
        git("add", "f0.txt", cwd=self.repository)
        mirror.refresh()
        after = self.diff_through(mirror.environment())
        self.record(f"refreshes {first} -> {mirror.refreshes}; diff {len(before)} -> {len(after)}")

        self.assertGreater(mirror.refreshes, first, self.context())
        self.assertEqual(mirror.path.read_bytes(), self.index_path().read_bytes(), self.context())
        self.assertEqual(after, b"", self.context())

    def test_an_unchanged_index_is_not_re_copied(self) -> None:
        """Re-copying 1.2 MB five times a second for nothing is not free."""

        mirror = self.make_mirror()
        first = mirror.refreshes
        for _ in range(5):
            mirror.refresh()
        self.assertEqual(mirror.refreshes, first, self.context())

    def test_the_index_is_located_through_git_not_assumed_at_dot_git(self) -> None:
        """`.git` is a *file* in a linked worktree, as it is in this checkout.

        A mirror that hardcoded `<root>/.git/index` would find nothing here and
        silently fall back to writing the real index.
        """

        linked = Path(self._temporary.name) / "linked"
        completed = git("worktree", "add", "-q", str(linked), "-b", "probe", cwd=self.repository)
        self.assertEqual(completed.returncode, 0, completed.stderr.decode())
        self.assertTrue((linked / ".git").is_file(), "fixture must be a linked worktree")

        mirror = self.make_mirror(linked)
        self.record(f"linked worktree index: {mirror.source}")
        self.assertFalse(mirror.degraded, self.context())
        self.assertIsNotNone(mirror.source, self.context())
        self.assertEqual(
            Path(str(mirror.source)).resolve(), self.index_path(linked).resolve(), self.context()
        )

    def test_a_missing_repository_degrades_loudly_instead_of_crashing(self) -> None:
        """Losing the mirror must be on the record, not silently unsafe."""

        outside = Path(self._temporary.name) / "not-a-repo"
        outside.mkdir()
        mirror = self.make_mirror(outside)
        self.assertTrue(mirror.degraded, self.context())
        self.assertIsNone(mirror.environment().get("GIT_INDEX_FILE"), self.context())
        self.assertTrue(
            any("no longer guaranteed to be passive" in line for line in self.log.lines),
            self.context(),
        )

    def test_inherited_git_variables_are_scrubbed(self) -> None:
        """An inherited `GIT_*` would point the observer at another repository.

        `just prek-watched` runs from a shell that may already export `GIT_DIR`
        or `GIT_WORK_TREE` (git itself sets them for hooks). If those reached the
        watcher's subprocesses it would diff a *different* tree and report a
        reassuringly clean log while the watched worktree drifted. `GIT_INDEX_FILE`
        matters most: the mirror sets it deliberately, so an inherited one would
        both mislead the poll and defeat the passivity guarantee.
        """

        polluted = {
            "GIT_DIR": "/nonexistent/other.git",
            "GIT_WORK_TREE": "/nonexistent/other",
            "GIT_INDEX_FILE": "/nonexistent/other/index",
            "GIT_AUTHOR_NAME": "someone",
            "PATH": os.environ.get("PATH", ""),
        }
        with unittest.mock.patch.dict(os.environ, polluted, clear=True):
            scrubbed = watcher_module.git_env()

        leaked = sorted(key for key in scrubbed if key.startswith("GIT_"))
        self.record(f"scrubbed env retained: {sorted(scrubbed)}")
        self.assertEqual(leaked, [], self.context())
        # Non-git variables must survive, or the subprocesses lose their PATH.
        self.assertIn("PATH", scrubbed, self.context())

    # -- the process listing -------------------------------------------
    #
    # The listing is the DIFF record's "what was running when this happened"
    # field, i.e. the watcher's whole reason for existing. It is best-effort by
    # design, which makes a *silent* best-effort failure the hazard: `ps` exiting
    # non-zero raises nothing, leaves stdout empty, and renders as `<empty>` --
    # indistinguishable from "nothing interesting was running".

    def _canned_ps(self, *results: tuple[int, str, str]):
        """Return a `subprocess.run` stand-in yielding ``results`` in order.

        The last result repeats once the caller runs out, so a test that
        describes an outcome ("every spelling is rejected") stays a statement
        about the OUTCOME rather than a count of the spellings that happened
        to exist when it was written. Adding the Windows entry to
        `PS_COMMANDS` otherwise turned these into `IndexError: pop from empty
        list` — a failure that says nothing about the behaviour under test.
        """

        recorded: list[list[str]] = []
        pending = list(results)

        def fake_run(command, **_kwargs):  # type: ignore[no-untyped-def]
            recorded.append(list(command))
            returncode, stdout, stderr = pending.pop(0) if len(pending) > 1 else pending[0]
            return subprocess.CompletedProcess(command, returncode, stdout, stderr)

        return fake_run, recorded

    def test_a_ps_that_exits_non_zero_is_reported_not_swallowed(self) -> None:
        """procps-ng rejecting a BSD-only option must not read as `<empty>`.

        `ps -axo …` is BSD syntax; procps-ng parses `-axo` in UNIX mode, where
        `x` is not an option letter, and exits non-zero. Nothing is raised, so
        the `except OSError` that used to be the only guard never fired.
        """

        fake_run, recorded = self._canned_ps(
            (1, "", "error: unsupported SysV option\n"),
            (1, "", "error: unsupported SysV option\n"),
        )
        with unittest.mock.patch.object(subprocess, "run", fake_run):
            listing = watcher_module.process_listing()
        self.record(f"listing={listing!r}\ntried={recorded}")

        self.assertNotEqual(listing, "", self.context())
        self.assertIn("unavailable", listing, self.context())
        # The exit code and the tool's own complaint are what make the note
        # actionable; a bare "unavailable" would not say which spelling failed.
        self.assertIn("exit 1", listing, self.context())
        self.assertIn("unsupported SysV option", listing, self.context())
        # Every spelling must be tried before the listing is given up on.
        self.assertEqual(
            len(recorded), len(watcher_module.PS_COMMANDS), self.context()
        )

    def test_a_rejected_first_spelling_falls_back_to_the_second(self) -> None:
        """One `ps` dialect failing must not cost the record its process list."""

        fake_run, recorded = self._canned_ps(
            (1, "", "error: unsupported SysV option\n"),
            (0, "  PID  PPID ELAPSED COMMAND\n 42 1 00:01 cargo build\n 43 1 00:02 sleep 5\n", ""),
        )
        with unittest.mock.patch.object(subprocess, "run", fake_run):
            listing = watcher_module.process_listing()
        self.record(f"listing={listing!r}\ntried={recorded}")

        self.assertEqual(listing, " 42 1 00:01 cargo build", self.context())
        self.assertEqual(recorded[0][:2], ["ps", "-eo"], self.context())
        self.assertEqual(recorded[1][:2], ["ps", "-axo"], self.context())

    def test_a_ps_that_succeeds_with_no_output_is_reported(self) -> None:
        """Exit 0 with an empty listing has not answered the question either."""

        fake_run, _ = self._canned_ps((0, "", ""), (0, "  \n", ""))
        with unittest.mock.patch.object(subprocess, "run", fake_run):
            listing = watcher_module.process_listing()
        self.record(f"listing={listing!r}")
        self.assertIn("unavailable", listing, self.context())
        self.assertIn("no listing", listing, self.context())

    def test_a_missing_ps_is_still_reported_rather_than_raised(self) -> None:
        """The original `OSError` guard, kept and now covered."""

        def exploding_run(command, **_kwargs):  # type: ignore[no-untyped-def]
            raise FileNotFoundError(2, "No such file or directory: 'ps'")

        with unittest.mock.patch.object(subprocess, "run", exploding_run):
            listing = watcher_module.process_listing()
        self.record(f"listing={listing!r}")
        self.assertIn("unavailable", listing, self.context())
        self.assertIn("No such file or directory", listing, self.context())

    def test_some_ps_spelling_works_on_this_host(self) -> None:
        """The portability claim, tested against the real `ps` we are running on.

        Only this host's `ps` is reachable from here, so the assertion is that
        the CHAIN covers this host — not that any particular entry does. It
        used to pin `PS_COMMANDS[0]`, which reads as the stronger claim and is
        simply false on Windows: msys2's `ps`, the one Git for Windows ships,
        implements neither `-o` nor `-x`. Pinning the first entry made the
        gate fail on a host the chain handles correctly, while saying nothing
        about whether the listing was usable.
        """

        attempts: list[str] = []
        working = None
        self.record(f"resolved ps: {shutil.which('ps')}")
        for command in watcher_module.PS_COMMANDS:
            completed = subprocess.run(
                list(command),
                capture_output=True,
                text=True,
                encoding="utf-8",
                errors="replace",
                check=False,
            )
            attempts.append(f"{command} -> exit {completed.returncode}")
            # Preserve the actual native failure, not only an opaque exit code;
            # diagnostic logging must not change the command or its assertions.
            self.record(
                f"{command} -> exit {completed.returncode}\n"
                f"stdout:\n{completed.stdout}\nstderr:\n{completed.stderr}"
            )
            if completed.returncode == 0 and completed.stdout.strip():
                working = completed
                break
        self.record("; ".join(attempts))
        self.assertIsNotNone(
            working,
            f"no PS_COMMANDS spelling works on this host; {self.context()}",
        )
        assert working is not None  # narrows the type for the lines below
        self.assertIn("PID", working.stdout.splitlines()[0], self.context())
        listing = watcher_module.process_listing()
        self.record(f"live listing ({len(listing)} bytes):\n{listing}")
        # `assertFalse`, not `assertNotIn`: the listing is kilobytes of live
        # process text and must stay in the log file, not in the console.
        self.assertFalse(
            listing.startswith("<process listing unavailable"),
            f"the live process listing failed; {self.context()}",
        )

    # -- exit status ---------------------------------------------------

    def test_a_signal_killed_child_reports_128_plus_signal(self) -> None:
        """`Popen.returncode` is negative for a signal; 241 is not a exit code."""

        self.assertEqual(watcher_module.exit_status(-15), 143, self.context())
        self.assertEqual(watcher_module.exit_status(-9), 137, self.context())
        self.assertEqual(watcher_module.exit_status(-2), 130, self.context())

    def test_a_normal_exit_code_is_passed_through(self) -> None:
        self.assertEqual(watcher_module.exit_status(0), 0, self.context())
        self.assertEqual(watcher_module.exit_status(1), 1, self.context())
        self.assertEqual(watcher_module.exit_status(127), 127, self.context())


if __name__ == "__main__":
    unittest.main()
