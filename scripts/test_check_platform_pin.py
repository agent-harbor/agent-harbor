#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

"""Regression tests for the platform gitlink / flake.lock pin guard.

The hook reads the `platform` gitlink and `flake.lock` from the git index, so
every case stages real entries in a throwaway repository and runs the hook's
own subprocess path against it; mocking `git ls-files`/`git show` would test
the mock. Gitlinks are written with `git update-index --cacheinfo`, which is
exactly what `git add platform` records, without needing a platform clone.
"""

from __future__ import annotations

import json
import re
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
if str(ROOT) not in sys.path:
    sys.path.append(str(ROOT))

from scripts.hook_test_env import scrubbed_git_env  # noqa: E402

MODULE_PATH = ROOT / "scripts" / "hooks" / "check-platform-pin.py"
HOOK_ID = "platform-pin-matches-flake-lock"
GUARD_ID = "verify-platform-pin-guard"

PIN = "7f7431afd23b51b8ebb02e425faaafc652e04109"
STALE = "6aa6ab94d0cdd1da6a8b03490691753296a84ab4"


def _git(cwd: Path, *args: str) -> subprocess.CompletedProcess[str]:
    # `env=scrubbed_git_env()` is load-bearing: see scripts/hook_test_env.py.
    return subprocess.run(
        ["git", *args],
        cwd=cwd,
        check=True,
        capture_output=True,
        text=True,
        env=scrubbed_git_env(),
    )


def _lock(rev: str | None = PIN, *, node: str = "platform", extra_nodes: dict | None = None) -> dict:
    """A flake.lock shaped like the real one: root -> inputs.platform -> node."""
    locked = {
        "lastModified": 1790290706,
        "narHash": "sha256-Acu7JKdkff0/VhTEaX88m6BERNuFtdWYG8Xtng0Ve/U=",
        "owner": "agent-harbor",
        "repo": "platform",
        "type": "github",
    }
    if rev is not None:
        locked["rev"] = rev
    nodes = {
        "root": {"inputs": {"nixpkgs": "nixpkgs", "platform": node}},
        "nixpkgs": {"locked": {"rev": STALE, "type": "github"}},
        node: {
            "flake": False,
            "locked": locked,
            "original": {"owner": "agent-harbor", "ref": "dev", "repo": "platform", "type": "github"},
        },
    }
    nodes.update(extra_nodes or {})
    return {"nodes": nodes, "root": "root", "version": 7}


class PlatformPinGuardTests(unittest.TestCase):
    def setUp(self) -> None:
        self._tempdir = tempfile.TemporaryDirectory()
        self.repo = Path(self._tempdir.name)
        _git(self.repo, "init", "-q", "-b", "main")
        _git(self.repo, "config", "user.name", "Test")
        _git(self.repo, "config", "user.email", "test@example.invalid")
        _git(self.repo, "config", "commit.gpgsign", "false")
        _git(self.repo, "config", "core.autocrlf", "false")
        # The hook resolves ROOT from its own location, so run a copy of it
        # from inside the fixture repository.
        hook_copy = self.repo / "scripts" / "hooks" / "check-platform-pin.py"
        hook_copy.parent.mkdir(parents=True)
        hook_copy.write_bytes(MODULE_PATH.read_bytes())
        self.hook = hook_copy
        self.write_lock(_lock(PIN))
        _git(self.repo, "add", "-A")
        # After `add -A`: the gitlink has no checkout, which `add -A` would
        # record as a deletion.
        self.stage_gitlink(PIN)
        _git(self.repo, "commit", "-q", "-m", "in sync")

    def tearDown(self) -> None:
        self._tempdir.cleanup()

    # -- fixture helpers ----------------------------------------------------

    def write_lock(self, lock: dict | str, *, stage: bool = True) -> None:
        text = lock if isinstance(lock, str) else json.dumps(lock, indent=2) + "\n"
        (self.repo / "flake.lock").write_bytes(text.encode("utf-8"))
        if stage:
            _git(self.repo, "add", "flake.lock")

    def stage_gitlink(self, rev: str) -> None:
        _git(self.repo, "update-index", "--add", "--cacheinfo", f"160000,{rev},platform")

    def run_hook(
        self, *extra: str, ci: str | None = None, index_file: Path | None = None
    ) -> subprocess.CompletedProcess[str]:
        env = scrubbed_git_env()
        if index_file is not None:
            # What `git commit -a` / `git commit <paths>` hand the hook.
            env["GIT_INDEX_FILE"] = str(index_file)
        # The suite itself runs in CI (CI=true); every case pins the variable
        # so that a local run and a CI run test the same thing.
        env.pop("CI", None)
        if ci is not None:
            env["CI"] = ci
        return subprocess.run(
            [sys.executable, str(self.hook), *extra],
            cwd=self.repo,
            capture_output=True,
            text=True,
            env=env,
        )

    def commit_drifted_base(self) -> None:
        """HEAD records a gitlink-only bump, as dev did from 6916b6d91."""
        self.stage_gitlink(STALE)
        _git(self.repo, "commit", "-q", "-m", "gitlink-only bump")

    def assert_inherited_warning(self, result: subprocess.CompletedProcess[str]) -> None:
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(result.stdout, "")
        self.assertTrue(result.stderr.startswith(f"{HOOK_ID}: warning: HEAD already records"), result.stderr)
        self.assertIn(f"gitlink {STALE}, flake.lock {PIN}", result.stderr)

    def assert_refused(self, result: subprocess.CompletedProcess[str], *fragments: str) -> None:
        self.assertEqual(result.returncode, 1, result.stderr)
        self.assertEqual(result.stdout, "")
        self.assertTrue(result.stderr.startswith(f"{HOOK_ID}: "), result.stderr)
        for fragment in fragments:
            self.assertIn(fragment, result.stderr)

    def assert_mismatch(self, result: subprocess.CompletedProcess[str], gitlink: str, locked: str) -> None:
        self.assert_refused(result, "input name different commits")
        self.assertRegex(result.stderr, rf"gitlink \(platform, mode 160000\)\s+{gitlink}\n")
        self.assertRegex(result.stderr, rf"flake\.lock nodes\.platform\.locked\.rev\s+{locked}\n")
        # The message must say exactly what to do.
        for instruction in (
            "dc1c852de and 11be553f3",
            "git -C platform ls-remote origin refs/heads/dev",
            "nix flake update platform",
            "tests/ah_migrate_reproducibility_contract.py",
            "tests/nix_flake_output_contract.py",
            "tests/devops_modules_ci_contract.py",
            "milestones/Org-Team.milestones.org",
            "nix/webui-csr.nix",
            "git add flake.lock platform",
            "git restore --staged platform",
        ):
            self.assertIn(instruction, result.stderr)

    # -- positive -----------------------------------------------------------

    def test_gitlink_and_lock_in_sync_passes(self) -> None:
        result = self.run_hook()
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual((result.stdout, result.stderr), ("", ""))

    def test_moving_both_together_passes(self) -> None:
        other = "90fa859d82d5f6a0d37091cb44e186e07102380f"
        self.stage_gitlink(other)
        self.write_lock(_lock(other))
        result = self.run_hook()
        self.assertEqual(result.returncode, 0, result.stderr)

    # -- mismatch -----------------------------------------------------------

    def test_gitlink_bumped_without_lock_is_refused(self) -> None:
        # The recurring drift: 6916b6d91 / 848d9bdb11 moved only the gitlink.
        other = "90fa859d82d5f6a0d37091cb44e186e07102380f"
        self.stage_gitlink(other)
        self.assert_mismatch(self.run_hook(), gitlink=other, locked=PIN)

    def test_lock_moved_without_gitlink_is_refused(self) -> None:
        self.write_lock(_lock(STALE))
        self.assert_mismatch(self.run_hook(), gitlink=PIN, locked=STALE)

    def test_revisions_differing_only_in_the_last_digit_are_refused(self) -> None:
        near = PIN[:-1] + ("0" if PIN[-1] != "0" else "1")
        self.write_lock(_lock(near))
        self.assert_mismatch(self.run_hook(), gitlink=PIN, locked=near)

    def test_rev_mode_checks_a_commit_not_the_index(self) -> None:
        self.stage_gitlink(STALE)
        _git(self.repo, "commit", "-q", "-m", "gitlink-only bump")
        drifted = _git(self.repo, "rev-parse", "HEAD").stdout.strip()
        # Repair the index only: the index passes, the drifted commit does not.
        self.stage_gitlink(PIN)
        self.assertEqual(self.run_hook().returncode, 0)
        result = self.run_hook("--rev", drifted)
        self.assert_mismatch(result, gitlink=STALE, locked=PIN)
        self.assertIn(f"in commit {drifted}", result.stderr)
        self.assertEqual(self.run_hook("--rev", "HEAD~1").returncode, 0)

    # -- drift inherited from HEAD ------------------------------------------

    def test_unrelated_commit_on_a_drifted_base_is_not_refused(self) -> None:
        # The guard runs on every commit; one that touches neither the gitlink
        # nor flake.lock must not be blocked by a mismatch its base carries.
        self.commit_drifted_base()
        (self.repo / "README").write_bytes(b"unrelated\n")
        _git(self.repo, "add", "README")
        self.assert_inherited_warning(self.run_hook())
        # A lock edit that leaves the platform node alone is unrelated too.
        lock = _lock(PIN)
        lock["nodes"]["nixpkgs"]["locked"]["rev"] = "0" * 40
        self.write_lock(lock)
        self.assert_inherited_warning(self.run_hook())
        # Nothing staged at all (e.g. a message-only amend).
        _git(self.repo, "reset", "-q", "HEAD")
        self.assert_inherited_warning(self.run_hook())

    def test_inherited_drift_is_refused_in_ci_and_in_rev_mode(self) -> None:
        self.commit_drifted_base()
        for value in ("true", "1", "yes", "TRUE", " true\n"):
            with self.subTest(CI=value):
                self.assert_mismatch(self.run_hook(ci=value), gitlink=STALE, locked=PIN)
        for value in ("", "0", "false", "False", "no", " 0 "):
            with self.subTest(CI=value):
                self.assert_inherited_warning(self.run_hook(ci=value))
        result = self.run_hook("--rev", "HEAD")
        self.assert_mismatch(result, gitlink=STALE, locked=PIN)
        self.assertIn("in commit HEAD", result.stderr)

    def test_touching_the_pin_on_a_drifted_base_is_refused(self) -> None:
        other = "90fa859d82d5f6a0d37091cb44e186e07102380f"
        self.commit_drifted_base()
        # Moving the gitlink again without the lock.
        self.stage_gitlink(other)
        self.assert_mismatch(self.run_hook(), gitlink=other, locked=PIN)
        # Moving the lock to a third commit without the gitlink.
        self.stage_gitlink(STALE)
        self.write_lock(_lock(other))
        self.assert_mismatch(self.run_hook(), gitlink=STALE, locked=other)
        # Swapping them is still a mismatch HEAD does not record.
        self.stage_gitlink(PIN)
        self.write_lock(_lock(STALE))
        self.assert_mismatch(self.run_hook(), gitlink=PIN, locked=STALE)
        # Resyncing either way passes without a warning.
        self.write_lock(_lock(PIN))
        result = self.run_hook()
        self.assertEqual((result.returncode, result.stdout, result.stderr), (0, "", ""))

    def test_merge_that_discards_the_other_sides_resync_is_refused(self) -> None:
        # HEAD carries the drift; the branch being merged resynced it. Resolving
        # the conflict back to HEAD's pair leaves HEAD untouched but undoes the
        # resync for everyone downstream of the merge.
        self.commit_drifted_base()
        drifted = _git(self.repo, "rev-parse", "HEAD").stdout.strip()
        self.write_lock(_lock(STALE))
        _git(self.repo, "commit", "-q", "-m", "resync")
        resynced = _git(self.repo, "rev-parse", "HEAD").stdout.strip()
        _git(self.repo, "reset", "-q", "--hard", drifted)
        merge_head = Path(_git(self.repo, "rev-parse", "--absolute-git-dir").stdout.strip()) / "MERGE_HEAD"
        merge_head.write_text(resynced + "\n")
        self.assert_mismatch(self.run_hook(), gitlink=STALE, locked=PIN)
        # Taking the resync passes; merging another drifted branch is excused.
        self.write_lock(_lock(STALE))
        self.assertEqual(self.run_hook().returncode, 0)
        self.write_lock(_lock(PIN))
        merge_head.write_text(drifted + "\n")
        self.assert_inherited_warning(self.run_hook())

    def test_unreadable_head_lock_is_not_an_inherited_pair(self) -> None:
        self.stage_gitlink(STALE)
        self.write_lock("{not json")
        _git(self.repo, "commit", "-q", "-m", "broken lock")
        self.write_lock(_lock(PIN))
        self.assert_mismatch(self.run_hook(), gitlink=STALE, locked=PIN)

    def test_git_index_file_is_honoured(self) -> None:
        # `git commit -a` and `git commit <paths>` run the hook against a
        # temporary index named by GIT_INDEX_FILE; the default index is stale.
        alternate = self.repo / ".git" / "alt-index"
        env = dict(scrubbed_git_env(), GIT_INDEX_FILE=str(alternate))
        subprocess.run(["git", "read-tree", "HEAD"], cwd=self.repo, env=env, check=True)
        subprocess.run(
            ["git", "update-index", "--cacheinfo", f"160000,{STALE},platform"], cwd=self.repo, env=env, check=True
        )
        self.assertEqual(self.run_hook().returncode, 0)
        self.assert_mismatch(self.run_hook(index_file=alternate), gitlink=STALE, locked=PIN)

    def test_mismatch_without_a_head_commit_is_refused(self) -> None:
        # An unborn branch has no base to inherit from.
        _git(self.repo, "checkout", "-q", "--orphan", "fresh")
        self.stage_gitlink(STALE)
        self.assert_mismatch(self.run_hook(), gitlink=STALE, locked=PIN)

    # -- missing / malformed flake.lock node --------------------------------

    def test_missing_platform_input_is_refused(self) -> None:
        lock = _lock(PIN)
        del lock["nodes"]["root"]["inputs"]["platform"]
        self.write_lock(lock)
        self.assert_refused(self.run_hook(), "root node's `inputs.platform` is missing")

    def test_input_pointing_at_a_missing_node_is_refused(self) -> None:
        lock = _lock(PIN)
        del lock["nodes"]["platform"]
        self.write_lock(lock)
        self.assert_refused(self.run_hook(), "names node `platform`, which does not exist")

    def test_follows_input_is_refused(self) -> None:
        lock = _lock(PIN)
        lock["nodes"]["root"]["inputs"]["platform"] = ["nixpkgs"]
        self.write_lock(lock)
        self.assert_refused(self.run_hook(), 'is ["nixpkgs"], not a node name')

    def test_missing_locked_rev_is_refused(self) -> None:
        self.write_lock(_lock(None))
        self.assert_refused(self.run_hook(), "has no full lowercase `locked.rev` (found null)")

    def test_rev_only_in_original_is_refused(self) -> None:
        lock = _lock(None)
        lock["nodes"]["platform"]["original"]["rev"] = PIN
        self.write_lock(lock)
        self.assert_refused(self.run_hook(), "has no full lowercase `locked.rev`")

    def test_abbreviated_or_uppercase_rev_is_refused(self) -> None:
        # A prefix of the gitlink must not pass as a match.
        for rev in (PIN[:12], PIN.upper(), f" {PIN}", 42):
            with self.subTest(rev=rev):
                lock = _lock(PIN)
                lock["nodes"]["platform"]["locked"]["rev"] = rev
                self.write_lock(lock)
                self.assert_refused(self.run_hook(), "has no full lowercase `locked.rev`")

    def test_invalid_json_is_refused(self) -> None:
        self.write_lock('{"nodes": {"platform": {"locked": {"rev": "' + PIN + '"}}')
        self.assert_refused(self.run_hook(), "`flake.lock` in the index is not valid JSON")

    def test_non_object_json_is_refused(self) -> None:
        self.write_lock("[]\n")
        self.assert_refused(self.run_hook(), "root node's `inputs.platform` is missing")

    def test_lock_removed_from_the_index_is_refused(self) -> None:
        _git(self.repo, "rm", "-q", "--cached", "flake.lock")
        self.assert_refused(self.run_hook(), "the index has no `flake.lock`")

    def test_decoy_node_named_platform_is_not_consulted(self) -> None:
        # Nix resolves the input through root.inputs.platform; a node that is
        # merely NAMED `platform` must not satisfy the guard.
        decoy = {"platform": {"flake": False, "locked": {"rev": PIN, "type": "github"}}}
        stale = _lock(STALE, node="platform_2", extra_nodes=decoy)
        self.write_lock(stale)
        self.assert_mismatch(self.run_hook(), gitlink=PIN, locked=STALE)
        # ...and the converse: the real node is followed even when the node
        # named `platform` is stale.
        decoy = {"platform": {"flake": False, "locked": {"rev": STALE, "type": "github"}}}
        self.write_lock(_lock(PIN, node="platform_2", extra_nodes=decoy))
        self.assertEqual(self.run_hook().returncode, 0)

    def test_nested_platform_input_of_another_node_is_ignored(self) -> None:
        # A transitive `platform` input of some other flake is not the pin.
        lock = _lock(PIN)
        lock["nodes"]["nixpkgs"]["inputs"] = {"platform": "platform_x"}
        lock["nodes"]["platform_x"] = {"locked": {"rev": STALE, "type": "github"}}
        self.write_lock(lock)
        self.assertEqual(self.run_hook().returncode, 0)

    # -- gitlink not staged -------------------------------------------------

    def test_unstaged_worktree_lock_is_ignored_in_favour_of_the_index(self) -> None:
        # The commit records the index, not the worktree.
        self.write_lock(_lock(STALE), stage=False)
        self.assertEqual(self.run_hook().returncode, 0)
        self.write_lock(_lock(PIN), stage=True)
        self.write_lock(_lock(PIN.replace("7f", "00", 1)), stage=False)
        self.assertEqual(self.run_hook().returncode, 0)

    def test_moved_checkout_without_a_staged_gitlink_is_judged_by_the_index(self) -> None:
        # A real nested platform checkout whose HEAD is NOT the gitlink.
        checkout = self.repo / "platform"
        checkout.mkdir()
        _git(checkout, "init", "-q", "-b", "dev")
        _git(checkout, "config", "user.name", "Test")
        _git(checkout, "config", "user.email", "test@example.invalid")
        _git(checkout, "config", "commit.gpgsign", "false")
        (checkout / "package.json").write_bytes(b"{}\n")
        _git(checkout, "add", "-A")
        _git(checkout, "commit", "-q", "-m", "checkout")
        head = _git(checkout, "rev-parse", "HEAD").stdout.strip()
        self.assertNotIn(head, (PIN, STALE))
        # Lock and index agree (PIN); the moved checkout alone is not drift.
        self.assertEqual(self.run_hook().returncode, 0)
        # Lock resynced to the checkout and staged, gitlink NOT staged: the
        # commit would record PIN against a lock naming the checkout's HEAD.
        self.write_lock(_lock(head))
        self.assert_mismatch(self.run_hook(), gitlink=PIN, locked=head)
        # Staging the gitlink (what `git add platform` does) makes it pass.
        _git(self.repo, "add", "platform")
        self.assertEqual(_git(self.repo, "rev-parse", ":platform").stdout.strip(), head)
        self.assertEqual(self.run_hook().returncode, 0)

    def test_gitlink_removed_from_the_index_is_refused(self) -> None:
        _git(self.repo, "rm", "-q", "--cached", "platform")
        self.assert_refused(self.run_hook(), "the index has no `platform` gitlink at all")

    def test_platform_as_an_ordinary_directory_is_refused(self) -> None:
        _git(self.repo, "rm", "-q", "--cached", "platform")
        (self.repo / "platform").mkdir()
        (self.repo / "platform" / "package.json").write_bytes(b"{}\n")
        _git(self.repo, "add", "platform/package.json")
        self.assert_refused(self.run_hook(), "is not exactly one submodule gitlink")

    def test_platform_as_a_regular_file_is_refused(self) -> None:
        _git(self.repo, "rm", "-q", "--cached", "platform")
        (self.repo / "platform").write_bytes(f"{PIN}\n".encode())
        _git(self.repo, "add", "platform")
        self.assert_refused(self.run_hook(), "is not exactly one submodule gitlink", "100644 platform")

    def test_conflicted_gitlink_is_refused(self) -> None:
        # Three index stages for `platform`, as an unresolved merge leaves.
        other = "90fa859d82d5f6a0d37091cb44e186e07102380f"
        entries = "".join(
            f"160000 {rev} {stage}\tplatform\n" for stage, rev in ((1, STALE), (2, PIN), (3, other))
        )
        _git(self.repo, "rm", "-q", "--cached", "platform")
        subprocess.run(
            ["git", "update-index", "--index-info"],
            cwd=self.repo,
            # Bytes, not text: text-mode stdin would write CRLF on Windows and
            # stage a path named "platform<CR>" instead.
            input=entries.encode(),
            check=True,
            capture_output=True,
            env=scrubbed_git_env(),
        )
        staged = _git(self.repo, "ls-files", "--stage", "--", "platform").stdout
        self.assertEqual(len(staged.splitlines()), 3, staged)
        self.assert_refused(self.run_hook(), "is not exactly one submodule gitlink", "several stages")


class PlatformPinHookRegistrationTests(unittest.TestCase):
    """The guard is only useful if prek actually runs it on a gitlink bump."""

    def hooks(self) -> dict[str, dict]:
        # A deliberately small reader for the flat `key: scalar` hook entries
        # used here, so this suite needs nothing beyond the standard library
        # (the hook runs under whatever `python3` the platform provides).
        hooks: dict[str, dict] = {}
        current: dict | None = None
        indent = -1
        for line in (ROOT / ".pre-commit-config.yaml").read_text(encoding="utf-8").splitlines():
            stripped = line.lstrip(" ")
            if stripped.startswith("- id: "):
                indent = len(line) - len(stripped) + 2
                current = {"id": stripped[len("- id: "):].strip()}
                self.assertNotIn(current["id"], hooks, "duplicate hook id")
                hooks[current["id"]] = current
            elif current is not None and stripped and not stripped.startswith("#"):
                if len(line) - len(stripped) < indent:
                    current = None
                elif len(line) - len(stripped) == indent and ":" in stripped:
                    key, _, value = stripped.partition(":")
                    value = value.strip()
                    current[key] = {"true": True, "false": False}.get(value, value)
        return hooks

    def test_hook_runs_on_every_commit(self) -> None:
        hook = self.hooks()[HOOK_ID]
        self.assertEqual(hook["entry"], "python3 scripts/hooks/check-platform-pin.py")
        self.assertEqual(hook["language"], "system")
        # prek never lists a gitlink as a changed file (it is not a file), so a
        # `files:` filter would skip exactly the gitlink-only bump this guards.
        self.assertIs(hook.get("always_run"), True)
        self.assertIs(hook.get("pass_filenames"), False)
        # prek hides a passing hook's output; the inherited-drift warning needs this.
        self.assertIs(hook.get("verbose"), True)
        self.assertNotIn("files", hook)
        self.assertNotIn("exclude", hook)
        # Must run at commit time, where the drift originates.
        self.assertIn(hook.get("stages", "[pre-commit]"), ("[pre-commit]", "[pre-commit, pre-push, manual]"))

    def test_guard_suite_reruns_when_its_inputs_change(self) -> None:
        hook = self.hooks()[GUARD_ID]
        self.assertEqual(hook["entry"], "python3 -m unittest scripts.test_check_platform_pin")
        self.assertIs(hook.get("pass_filenames"), False)
        pattern = re.compile(hook["files"])
        for path in (
            ".pre-commit-config.yaml",
            "scripts/hook_test_env.py",
            "scripts/hooks/check-platform-pin.py",
            "scripts/test_check_platform_pin.py",
        ):
            self.assertIsNotNone(pattern.search(path), path)
        self.assertIsNone(pattern.search("scripts/hooks/check-platform-pin.py.bak"))


if __name__ == "__main__":
    unittest.main()
