#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

"""The repair side of `scripts/hooks/check-repro-lockfiles.py`.

Every case here is a way the lockfile guard could be satisfied by something
that is not a committed pin. They run against throwaway repositories and never
touch the real one -- see `scripts/hook_test_env.py` for why that needs more
than `cwd=`.
"""

from __future__ import annotations

import importlib.util
import json
import os
import subprocess
import sys
import tempfile
import unittest
from contextlib import contextmanager
from pathlib import Path
from unittest import mock

ROOT = Path(__file__).resolve().parents[1]
if str(ROOT) not in sys.path:
    # Appended, not inserted, so the repository can never shadow a stdlib
    # module -- see the same note in scripts/test_check_crlf.py.
    sys.path.append(str(ROOT))

from scripts.hook_test_env import scrubbed_git_env  # noqa: E402

MODULE_PATH = ROOT / "scripts" / "hooks" / "check-repro-lockfiles.py"
SPEC = importlib.util.spec_from_file_location("check_repro_lockfiles", MODULE_PATH)
assert SPEC is not None and SPEC.loader is not None
check_repro_lockfiles = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(check_repro_lockfiles)

LOCK_PATH = "scripts/agent-tools/package-lock.json"

# A minimal lockfile that is a genuine pin: one dependency, carrying an
# integrity hash.
GOOD_LOCK = {
    "name": "fixture",
    "lockfileVersion": 3,
    "packages": {
        "": {"name": "fixture", "dependencies": {"left-pad": "1.3.0"}},
        "node_modules/left-pad": {
            "version": "1.3.0",
            "resolved": "https://registry.npmjs.org/left-pad/-/left-pad-1.3.0.tgz",
            "integrity": "sha512-XI5MPzVNApjAyhQzphX8BkmKsKUxD4LdyK24iZeQGinBN9yTQT3bFlCBy/aVx2HrNcqQGsdot8ghrjyrvMCoEA==",
        },
    },
}

# The task text the guard scrapes. The bare `package-lock.json` is the copy
# DESTINATION under `.repro/`, which is generated: a fixture that did not
# contain it would not exercise the regex's one subtlety.
REPRO_NIM = f"""
    task("setup-agent-tools",
      "mkdir -p .repro/agent-tools && " &
      "cp scripts/agent-tools/package.json " &
      "{LOCK_PATH} .repro/agent-tools/ && " &
      "cd .repro/agent-tools && " &
      "npm ci --ignore-scripts --no-audit --no-fund",
      description = "Install the npm-distributed coding agents")
"""


def _git(cwd: Path, *args: str) -> subprocess.CompletedProcess[bytes]:
    # `env=scrubbed_git_env()` is load-bearing, not hygiene: when this suite
    # runs as the `verify-repro-lockfile-guard` hook it inherits GIT_DIR and
    # GIT_INDEX_FILE pointing at the HOST repository, and `cwd=` does not undo
    # that.
    return subprocess.run(
        ("git", *args),
        cwd=cwd,
        check=True,
        capture_output=True,
        env=scrubbed_git_env(),
    )


@contextmanager
def scratch_repo(gitignore: str = "package-lock.json\n"):
    """A repository whose `repro.nim` installs from `LOCK_PATH`."""

    with tempfile.TemporaryDirectory() as raw:
        repo = Path(raw).resolve()
        _git(repo, "init", "-q", ".")
        _git(repo, "config", "user.email", "fixture@example.invalid")
        _git(repo, "config", "user.name", "Fixture")
        (repo / ".gitignore").write_text(gitignore, encoding="utf-8")
        (repo / "repro.nim").write_text(REPRO_NIM, encoding="utf-8")
        (repo / "scripts" / "agent-tools").mkdir(parents=True)
        _git(repo, "add", ".gitignore", "repro.nim")
        _git(repo, "commit", "-q", "-m", "fixture")
        yield repo


def run_guard(repo: Path) -> int:
    """`main()` as the hook would call it, pointed at `repo`."""

    env = scrubbed_git_env()
    with mock.patch.dict(os.environ, env, clear=True), mock.patch.multiple(
        check_repro_lockfiles,
        ROOT=repo,
        REPRO_NIM=repo / "repro.nim",
    ):
        return check_repro_lockfiles.main([])


def write_lock(repo: Path, payload: object) -> Path:
    path = repo / LOCK_PATH
    text = payload if isinstance(payload, str) else json.dumps(payload, indent=2)
    path.write_text(text, encoding="utf-8")
    return path


class LockfileGuardTests(unittest.TestCase):
    def test_committed_pin_passes(self) -> None:
        with scratch_repo() as repo:
            write_lock(repo, GOOD_LOCK)
            _git(repo, "add", "-f", LOCK_PATH)
            self.assertEqual(run_guard(repo), 0)

    def test_ignored_and_untracked_is_refused(self) -> None:
        # The original defect: the file exists for its author and nowhere else.
        with scratch_repo() as repo:
            write_lock(repo, GOOD_LOCK)
            self.assertEqual(run_guard(repo), 1)

    def test_absent_entirely_is_refused(self) -> None:
        with scratch_repo() as repo:
            self.assertEqual(run_guard(repo), 1)

    def test_intent_to_add_empty_blob_is_refused(self) -> None:
        # `git add -N` stages the path with the empty blob. The path shows up
        # in `git status` and every file-reading check still passes.
        with scratch_repo() as repo:
            write_lock(repo, GOOD_LOCK)
            _git(repo, "add", "-fN", LOCK_PATH)
            staged = subprocess.run(
                ("git", "ls-files", "-s", "--", LOCK_PATH),
                cwd=repo,
                capture_output=True,
                text=True,
                check=True,
                env=scrubbed_git_env(),
            ).stdout
            self.assertTrue(staged.strip(), "fixture did not stage the path")
            self.assertIn("e69de29", staged, "fixture did not stage an EMPTY blob")
            self.assertEqual(run_guard(repo), 1)

    def test_unparseable_lockfile_is_refused(self) -> None:
        with scratch_repo() as repo:
            write_lock(repo, "{ not json")
            _git(repo, "add", "-f", LOCK_PATH)
            self.assertEqual(run_guard(repo), 1)

    def test_lockfile_without_dependency_entries_is_refused(self) -> None:
        with scratch_repo() as repo:
            write_lock(repo, {"lockfileVersion": 3, "packages": {"": {}}})
            _git(repo, "add", "-f", LOCK_PATH)
            self.assertEqual(run_guard(repo), 1)

    def test_entry_without_integrity_is_refused(self) -> None:
        # Tracked, non-empty, valid JSON -- and still not a pin.
        unpinned = json.loads(json.dumps(GOOD_LOCK))
        del unpinned["packages"]["node_modules/left-pad"]["integrity"]
        with scratch_repo() as repo:
            write_lock(repo, unpinned)
            _git(repo, "add", "-f", LOCK_PATH)
            self.assertEqual(run_guard(repo), 1)

    def test_bundled_and_linked_entries_are_accepted(self) -> None:
        # `inBundle` entries ship inside their parent tarball and `link`
        # entries are workspace symlinks; neither carries its own integrity.
        payload = json.loads(json.dumps(GOOD_LOCK))
        payload["packages"]["node_modules/bundled"] = {
            "version": "1.0.0",
            "inBundle": True,
        }
        payload["packages"]["node_modules/linked"] = {
            "resolved": "packages/linked",
            "link": True,
        }
        with scratch_repo() as repo:
            write_lock(repo, payload)
            _git(repo, "add", "-f", LOCK_PATH)
            self.assertEqual(run_guard(repo), 0)

    def test_generated_destination_path_is_not_required(self) -> None:
        # `.repro/agent-tools/package-lock.json` is written BY the task. If the
        # regex matched the bare filename the guard would demand a generated
        # file be committed, and no checkout could ever satisfy it.
        found = check_repro_lockfiles.referenced_lockfiles(REPRO_NIM)
        self.assertEqual(found, [LOCK_PATH])


class DiscoveryTests(unittest.TestCase):
    def test_a_repro_nim_with_no_lockfiles_is_refused(self) -> None:
        # A silent pass here would mean the guard quietly stops guarding the
        # day the task is reworded.
        with scratch_repo() as repo:
            (repo / "repro.nim").write_text('task("noop", "true")\n', encoding="utf-8")
            self.assertEqual(run_guard(repo), 1)

    def test_the_real_repro_nim_is_still_matched(self) -> None:
        # Couples the regex to the live file: a rewording that stops matching
        # fails here rather than turning the hook into a no-op.
        source = (ROOT / "repro.nim").read_text(encoding="utf-8")
        self.assertIn(LOCK_PATH, check_repro_lockfiles.referenced_lockfiles(source))


class GitEnvironmentIsolationTests(unittest.TestCase):
    def test_fixture_does_not_write_through_an_inherited_git_dir(self) -> None:
        host_head = subprocess.run(
            ("git", "rev-parse", "HEAD"),
            cwd=ROOT,
            capture_output=True,
            text=True,
            check=True,
        ).stdout.strip()
        with mock.patch.dict(
            os.environ,
            {"GIT_DIR": str(ROOT / ".git"), "GIT_INDEX_FILE": str(ROOT / ".git/index")},
        ):
            with scratch_repo() as repo:
                write_lock(repo, GOOD_LOCK)
                _git(repo, "add", "-f", LOCK_PATH)
                self.assertEqual(run_guard(repo), 0)
        self.assertEqual(
            subprocess.run(
                ("git", "rev-parse", "HEAD"),
                cwd=ROOT,
                capture_output=True,
                text=True,
                check=True,
            ).stdout.strip(),
            host_head,
        )


if __name__ == "__main__":
    unittest.main()
