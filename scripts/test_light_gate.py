#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

"""The `sandbox-crates-musl` pre-push hook judges a push by its own change.

specs/Agents-Branch-Gates.md: AGG-AREQ1 (the gates on `agents` are light)
and AGG-AREQ2 (a push is judged by its own change). On 2026-12-09 a
documentation-only push ran the hook's Nix build because the branch had
merged `origin/agents` (landing-queue rule R2), and the pushed range carried
the `Cargo.lock` and crate changes that had landed since its last push.

These tests push through the real prek pre-push hook, with the repository's
own `sandbox-crates-musl` hook entry, pattern and script, into a fixture
repository. The one stand-in is `nix`: a script on PATH that records that it
was asked to build, since the real build is the multi-gigabyte one the
requirement exists to keep off a push it does not concern.
"""

from __future__ import annotations

import os
import shutil
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

import yaml

ROOT = Path(__file__).resolve().parents[1]
if str(ROOT) not in sys.path:
    sys.path.append(str(ROOT))

from scripts.hook_test_env import scrubbed_git_env  # noqa: E402

HOOK_ID = "sandbox-crates-musl"
#: The scripts the hook entry runs, copied into the fixture from this checkout.
HOOK_FILES = (
    "scripts/hooks/check-sandbox-musl.sh",
    "scripts/hooks/push_scope.py",
    "scripts/land_queue.py",
)
FAKE_NIX = '#!/bin/sh\necho "fake nix: $*" >&2\necho "$*" >> "$LIGHT_GATE_NIX_LOG"\n'


def musl_hook() -> dict:
    config = yaml.safe_load((ROOT / ".pre-commit-config.yaml").read_text(encoding="utf-8"))
    hooks = [h for repo in config["repos"] for h in repo.get("hooks", []) if h.get("id") == HOOK_ID]
    if len(hooks) != 1:
        raise AssertionError(f"exactly one `{HOOK_ID}` hook is expected")
    return {**hooks[0], "verbose": True}


class SandboxMuslPushTests(unittest.TestCase):
    """`git push` of a fixture whose only pre-push hook is `sandbox-crates-musl`."""

    def setUp(self) -> None:
        if sys.platform != "linux":
            self.skipTest("the musl check runs on Linux only")
        prek = shutil.which("prek")
        if prek is None:
            raise RuntimeError("prek is required; run the test in the dev shell")
        self.tmp = Path(tempfile.mkdtemp(prefix="light-gate-"))
        self.addCleanup(shutil.rmtree, self.tmp, ignore_errors=True)
        bin_dir = self.tmp / "bin"
        bin_dir.mkdir()
        (bin_dir / "nix").write_text(FAKE_NIX)
        (bin_dir / "nix").chmod(0o755)
        self.nix_log = self.tmp / "nix.log"
        env = scrubbed_git_env()
        for name in ("AH_LANDING_STORE", "GITHUB_ACTIONS", "TMUX", "TMUX_PANE"):
            env.pop(name, None)
        env.update(
            {
                "PATH": f"{bin_dir}{os.pathsep}{env.get('PATH', '')}",
                "HOME": str(self.tmp / "home"),
                "NO_COLOR": "1",
                "GIT_CONFIG_NOSYSTEM": "1",
                "GIT_AUTHOR_NAME": "Fixture",
                "GIT_AUTHOR_EMAIL": "fixture@example.invalid",
                "GIT_COMMITTER_NAME": "Fixture",
                "GIT_COMMITTER_EMAIL": "fixture@example.invalid",
                "LIGHT_GATE_NIX_LOG": str(self.nix_log),
            }
        )
        (self.tmp / "home").mkdir()
        self.env = env

        self.remote = self.tmp / "remote.git"
        self.git(self.tmp, "init", "-q", "--bare", "-b", "agents", str(self.remote))
        seed = self.tmp / "seed"
        files = {
            "crates/sandbox-core/src/lib.rs": "pub fn a() {}\n",
            "crates/unrelated/src/lib.rs": "pub fn b() {}\n",
            "Cargo.lock": "# lock v1\n",
            "docs/notes.md": "notes\n",
            ".pre-commit-config.yaml": yaml.safe_dump(
                {"repos": [{"repo": "local", "hooks": [musl_hook()]}]}, sort_keys=False
            ),
        }
        for relative, text in files.items():
            self.write(seed, relative, text)
        for relative in HOOK_FILES:
            (seed / relative).parent.mkdir(parents=True, exist_ok=True)
            shutil.copy2(ROOT / relative, seed / relative)
        self.git(seed, "init", "-q", "-b", "agents")
        self.git(seed, "add", "-A")
        self.git(seed, "commit", "-q", "-m", "fixture")
        self.git(seed, "push", "-q", "--no-verify", str(self.remote), "agents")
        self.us = self.clone("us")
        self.sh(self.us, prek, "install", "--hook-type", "pre-push")
        self.other = self.clone("other")

    # -- helpers -------------------------------------------------------------

    def sh(self, cwd: Path, *argv: str, check: bool = True, env: dict[str, str] | None = None):
        result = subprocess.run(list(argv), cwd=cwd, env=env or self.env, capture_output=True, text=True, timeout=300)
        if check and result.returncode != 0:
            self.fail(f"{argv} failed ({result.returncode}):\n{result.stdout}\n{result.stderr}")
        return result

    def git(self, cwd: Path, *args: str, check: bool = True):
        return self.sh(cwd, "git", *args, check=check)

    @staticmethod
    def write(repo: Path, relative: str, text: str) -> None:
        path = repo / relative
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text(text)

    def clone(self, name: str) -> Path:
        path = self.tmp / name
        self.git(self.tmp, "clone", "-q", "-b", "agents", str(self.remote), str(path))
        return path

    def commit(self, repo: Path, files: dict[str, str], message: str) -> None:
        for relative, text in files.items():
            self.write(repo, relative, text)
        self.git(repo, "add", "-A")
        self.git(repo, "commit", "-q", "-m", message)

    def lands_on_agents(self, files: dict[str, str]) -> None:
        """Another session's change lands on `agents` (its own gate is not under test)."""

        self.git(self.other, "pull", "-q", "--rebase")
        self.commit(self.other, files, "landed elsewhere")
        self.git(self.other, "push", "-q", "--no-verify", "origin", "agents")

    def register(self, branch: str) -> None:
        """An active landing-queue registration of ``branch`` in a record store above our clone."""

        store = self.tmp / ".repro" / "records"
        entry = store / "landing" / "agent-harbor" / "branches" / f"{branch}.toml"
        entry.parent.mkdir(parents=True, exist_ok=True)
        if not (store / ".git").exists():
            self.git(store, "init", "-q", "-b", "latest")
        entry.write_text(
            f'schema = "agent-harbor.landing.branch.v1"\nrepo = "agent-harbor"\nbranch = "{branch}"\n'
            'session = "host:window@manager"\ntarget = "agents"\nstate = "active"\n'
        )

    def push(self, ref: str = "HEAD:refs/heads/topic", store: str | None = "none") -> tuple[int, str, bool]:
        """`git push origin <ref>`; returns its status, its output and whether nix was asked to build."""

        if self.nix_log.exists():
            self.nix_log.unlink()
        env = dict(self.env)
        if store is not None:
            env["AH_LANDING_STORE"] = store
        result = self.sh(self.us, "git", "push", "origin", ref, check=False, env=env)
        return result.returncode, result.stdout + result.stderr, self.nix_log.exists()

    def topic_after_merging_a_sandbox_change(self) -> None:
        """The R2 shape: `topic` is on the remote, a sandbox change lands on
        `agents`, and we merge `origin/agents` and add a docs-only commit."""

        self.git(self.us, "checkout", "-q", "-b", "topic")
        self.commit(self.us, {"docs/notes.md": "first\n"}, "docs")
        status, output, built = self.push(store="none")
        self.assertEqual(status, 0, output)
        self.assertFalse(built, output)
        self.lands_on_agents({"crates/sandbox-core/src/lib.rs": "pub fn a2() {}\n", "Cargo.lock": "# lock v2\n"})
        self.git(self.us, "fetch", "-q", "origin")
        self.git(self.us, "merge", "-q", "--no-edit", "origin/agents")
        self.commit(self.us, {"docs/notes.md": "second\n"}, "more docs")

    # -- tests ---------------------------------------------------------------

    def test_a_push_changing_a_sandbox_crate_builds_the_check(self) -> None:
        self.commit(self.us, {"crates/sandbox-core/src/lib.rs": "pub fn a3() {}\n"}, "sandbox change")
        status, output, built = self.push()
        self.assertEqual(status, 0, output)
        self.assertTrue(built, output)

    def test_a_docs_only_push_builds_nothing(self) -> None:
        self.commit(self.us, {"docs/notes.md": "docs only\n"}, "docs")
        status, output, built = self.push()
        self.assertEqual(status, 0, output)
        self.assertFalse(built, output)

    def test_an_unregistered_push_carrying_only_merged_agents_changes_builds_nothing(self) -> None:
        # The 2026-12-09 incident, unregistered: the sandbox change in the
        # pushed range came from `agents`, which gated it when it landed.
        self.topic_after_merging_a_sandbox_change()
        status, output, built = self.push(store="none")
        self.assertEqual(status, 0, output)
        self.assertFalse(built, output)
        self.assertIn("merged from agents", output)

    def test_a_registered_push_carrying_only_merged_agents_changes_builds_nothing(self) -> None:
        # The 2026-12-09 incident as it happened: a registered branch.
        self.topic_after_merging_a_sandbox_change()
        self.register("topic")
        status, output, built = self.push(store=None)
        self.assertEqual(status, 0, output)
        self.assertFalse(built, output)

    def test_a_registered_push_leaves_the_check_to_the_landing_queue(self) -> None:
        self.git(self.us, "checkout", "-q", "-b", "topic")
        self.commit(self.us, {"crates/sandbox-core/src/lib.rs": "pub fn a4() {}\n"}, "sandbox change")
        self.register("topic")
        status, output, built = self.push(store=None)
        self.assertEqual(status, 0, output)
        self.assertFalse(built, output)
        self.assertIn("landing queue", output)

    def test_a_merge_that_also_changes_a_sandbox_crate_builds_the_check(self) -> None:
        # Negative control for the narrowing: our own change to a matching
        # path, on top of the merge, is still built.
        self.topic_after_merging_a_sandbox_change()
        self.commit(self.us, {"Cargo.lock": "# lock v3\n"}, "our lock change")
        status, output, built = self.push(store="none")
        self.assertEqual(status, 0, output)
        self.assertTrue(built, output)

    def test_a_direct_push_to_agents_changing_a_sandbox_crate_builds_the_check(self) -> None:
        # A direct push has no other gate before `agents`, registered or not.
        self.commit(self.us, {"crates/sandbox-core/src/lib.rs": "pub fn a5() {}\n"}, "sandbox change")
        self.register("agents")
        status, output, built = self.push("HEAD:refs/heads/agents", store=None)
        self.assertEqual(status, 0, output)
        self.assertTrue(built, output)

    def test_a_run_outside_a_push_builds_the_check(self) -> None:
        result = self.sh(
            self.us, "prek", "run", "--hook-stage", "manual", HOOK_ID, "--files", "Cargo.lock", check=False
        )
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
        self.assertTrue(self.nix_log.exists(), result.stdout + result.stderr)


if __name__ == "__main__":
    unittest.main()
